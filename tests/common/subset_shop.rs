//! A small shop for the subset and masking tests (included via `#[path]`): customers that
//! refer to customers, orders with items, products and a lookup table that nothing
//! references. The same rows in PostgreSQL, MySQL/MariaDB, SQL Server and SQLite.
#![allow(dead_code)]

pub const CUSTOMERS: u32 = 40;
pub const PRODUCTS: u32 = 12;
/// Customers 1 ..= this many have three orders each.
pub const ORDERED: u32 = 30;

pub const PG_DDL: &str = "
CREATE TABLE country_codes (code varchar(2) PRIMARY KEY, name varchar(60) NOT NULL);
CREATE TABLE customers (
  id integer PRIMARY KEY,
  email varchar(254) NOT NULL UNIQUE,
  full_name varchar(120) NOT NULL,
  phone varchar(30),
  birth_date date,
  country varchar(2) NOT NULL,
  referred_by integer,
  note varchar(200),
  FOREIGN KEY (referred_by) REFERENCES customers (id)
);
CREATE TABLE products (
  id integer PRIMARY KEY,
  sku varchar(20) NOT NULL UNIQUE,
  name varchar(100) NOT NULL,
  price numeric(10,2) NOT NULL
);
CREATE TABLE orders (
  id integer PRIMARY KEY,
  customer_id integer NOT NULL,
  placed_at timestamp NOT NULL,
  total numeric(12,2) NOT NULL,
  FOREIGN KEY (customer_id) REFERENCES customers (id)
);
CREATE TABLE order_items (
  order_id integer NOT NULL,
  line_no integer NOT NULL,
  product_id integer NOT NULL,
  qty integer NOT NULL,
  PRIMARY KEY (order_id, line_no),
  FOREIGN KEY (order_id) REFERENCES orders (id),
  FOREIGN KEY (product_id) REFERENCES products (id)
);
";

pub const MYSQL_DDL: &str = "
CREATE TABLE country_codes (code varchar(2) PRIMARY KEY, name varchar(60) NOT NULL) ENGINE=InnoDB;
CREATE TABLE customers (
  id int PRIMARY KEY,
  email varchar(254) NOT NULL UNIQUE,
  full_name varchar(120) NOT NULL,
  phone varchar(30),
  birth_date date,
  country varchar(2) NOT NULL,
  referred_by int,
  note varchar(200),
  FOREIGN KEY (referred_by) REFERENCES customers (id)
) ENGINE=InnoDB;
CREATE TABLE products (
  id int PRIMARY KEY,
  sku varchar(20) NOT NULL UNIQUE,
  name varchar(100) NOT NULL,
  price decimal(10,2) NOT NULL
) ENGINE=InnoDB;
CREATE TABLE orders (
  id int PRIMARY KEY,
  customer_id int NOT NULL,
  placed_at datetime NOT NULL,
  total decimal(12,2) NOT NULL,
  FOREIGN KEY (customer_id) REFERENCES customers (id)
) ENGINE=InnoDB;
CREATE TABLE order_items (
  order_id int NOT NULL,
  line_no int NOT NULL,
  product_id int NOT NULL,
  qty int NOT NULL,
  PRIMARY KEY (order_id, line_no),
  FOREIGN KEY (order_id) REFERENCES orders (id),
  FOREIGN KEY (product_id) REFERENCES products (id)
) ENGINE=InnoDB;
";

pub const MSSQL_DDL: &str = "
CREATE TABLE country_codes (code varchar(2) PRIMARY KEY, name varchar(60) NOT NULL);
CREATE TABLE customers (
  id int PRIMARY KEY,
  email varchar(254) NOT NULL UNIQUE,
  full_name varchar(120) NOT NULL,
  phone varchar(30),
  birth_date date,
  country varchar(2) NOT NULL,
  referred_by int,
  note varchar(200),
  FOREIGN KEY (referred_by) REFERENCES customers (id)
);
CREATE TABLE products (
  id int PRIMARY KEY,
  sku varchar(20) NOT NULL UNIQUE,
  name varchar(100) NOT NULL,
  price numeric(10,2) NOT NULL
);
CREATE TABLE orders (
  id int PRIMARY KEY,
  customer_id int NOT NULL,
  placed_at datetime2 NOT NULL,
  total numeric(12,2) NOT NULL,
  FOREIGN KEY (customer_id) REFERENCES customers (id)
);
CREATE TABLE order_items (
  order_id int NOT NULL,
  line_no int NOT NULL,
  product_id int NOT NULL,
  qty int NOT NULL,
  PRIMARY KEY (order_id, line_no),
  FOREIGN KEY (order_id) REFERENCES orders (id),
  FOREIGN KEY (product_id) REFERENCES products (id)
);
";

pub const SQLITE_DDL: &str = "
CREATE TABLE country_codes (code varchar(2) PRIMARY KEY, name varchar(60) NOT NULL);
CREATE TABLE customers (
  id integer PRIMARY KEY,
  email varchar(254) NOT NULL UNIQUE,
  full_name varchar(120) NOT NULL,
  phone varchar(30),
  birth_date date,
  country varchar(2) NOT NULL,
  referred_by integer,
  note varchar(200),
  FOREIGN KEY (referred_by) REFERENCES customers (id)
);
CREATE TABLE products (
  id integer PRIMARY KEY,
  sku varchar(20) NOT NULL UNIQUE,
  name varchar(100) NOT NULL,
  price numeric(10,2) NOT NULL
);
CREATE TABLE orders (
  id integer PRIMARY KEY,
  customer_id integer NOT NULL,
  placed_at timestamp NOT NULL,
  total numeric(12,2) NOT NULL,
  FOREIGN KEY (customer_id) REFERENCES customers (id)
);
CREATE TABLE order_items (
  order_id integer NOT NULL,
  line_no integer NOT NULL,
  product_id integer NOT NULL,
  qty integer NOT NULL,
  PRIMARY KEY (order_id, line_no),
  FOREIGN KEY (order_id) REFERENCES orders (id),
  FOREIGN KEY (product_id) REFERENCES products (id)
);
";

pub fn email(i: u32) -> String {
    format!("orig.person{i}@origin-mail.test")
}

pub fn full_name(i: u32) -> String {
    format!("Original Person {i}")
}

pub fn phone(i: u32) -> String {
    format!("+49 170 5550{i:03}")
}

pub fn birth_date(i: u32) -> String {
    format!("19{}-{:02}-{:02}", 70 + i % 30, 1 + i % 12, 1 + i % 28)
}

pub fn referred_by(i: u32) -> Option<u32> {
    (i > 3 && i.is_multiple_of(3)).then(|| i - 2)
}

pub fn note(i: u32) -> Option<String> {
    (!i.is_multiple_of(4)).then(|| format!("secret note {i}"))
}

pub fn country(i: u32) -> &'static str {
    if i.is_multiple_of(2) { "DE" } else { "AT" }
}

/// `(id, customer_id)` of every order.
pub fn orders() -> Vec<(u32, u32)> {
    (1..=ORDERED)
        .flat_map(|c| (1..=3).map(move |k| (c * 10 + k, c)))
        .collect()
}

/// `(order_id, line_no, product_id)` of every item.
pub fn items() -> Vec<(u32, u32, u32)> {
    orders()
        .into_iter()
        .flat_map(|(o, _)| (1..=(1 + (o + 1) % 3)).map(move |l| (o, l, 1 + (o * 7 + l) % PRODUCTS)))
        .collect()
}

fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// The rows as `INSERT` statements every dialect reads.
pub fn data_sql() -> String {
    let mut sql = String::new();
    sql.push_str("INSERT INTO country_codes (code, name) VALUES ('DE', 'Germany'), ('AT', 'Austria'), ('CH', 'Switzerland');\n");
    for i in 1..=CUSTOMERS {
        sql.push_str(&format!(
            "INSERT INTO customers (id, email, full_name, phone, birth_date, country, referred_by, note) VALUES ({i}, {}, {}, {}, {}, {}, {}, {});\n",
            q(&email(i)),
            q(&full_name(i)),
            q(&phone(i)),
            q(&birth_date(i)),
            q(country(i)),
            referred_by(i).map_or("NULL".to_owned(), |r| r.to_string()),
            note(i).map_or("NULL".to_owned(), |n| q(&n)),
        ));
    }
    for p in 1..=PRODUCTS {
        sql.push_str(&format!(
            "INSERT INTO products (id, sku, name, price) VALUES ({p}, 'SKU-{p:04}', 'Product {p}', {}.99);\n",
            p * 3
        ));
    }
    for (o, c) in orders() {
        sql.push_str(&format!(
            "INSERT INTO orders (id, customer_id, placed_at, total) VALUES ({o}, {c}, '2024-0{}-{:02} 07:00:45', {}.50);\n",
            1 + o % 3,
            1 + c % 27,
            c + o % 3
        ));
    }
    for (o, l, p) in items() {
        sql.push_str(&format!(
            "INSERT INTO order_items (order_id, line_no, product_id, qty) VALUES ({o}, {l}, {p}, {});\n",
            1 + l
        ));
    }
    sql
}
