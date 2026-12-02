-- Fixture `shop` for SQLite: affinities, WITHOUT ROWID, STRICT, AUTOINCREMENT and the rest.
CREATE TABLE customer (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  email TEXT NOT NULL COLLATE NOCASE,
  name VARCHAR(100) NOT NULL,
  is_active BOOLEAN NOT NULL DEFAULT 1,
  balance DECIMAL(12,2) NOT NULL DEFAULT 0,
  rating REAL,
  bio TEXT,
  avatar BLOB,
  born DATE,
  last_login DATETIME,
  created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
  prefs JSON,
  UNIQUE (email)
);

CREATE TABLE product (
  id INTEGER PRIMARY KEY,
  sku TEXT NOT NULL,
  title TEXT NOT NULL DEFAULT (lower('Untitled')),
  price NUMERIC NOT NULL,
  gross REAL GENERATED ALWAYS AS (price * 1.19) STORED,
  cents INTEGER AS (price * 100) VIRTUAL,
  CONSTRAINT uq_product_sku UNIQUE (sku),
  CONSTRAINT chk_price CHECK (price >= 0),
  CHECK (length(sku) > 2)
);

CREATE TABLE orders (
  id INTEGER PRIMARY KEY,
  customer_id INTEGER NOT NULL REFERENCES customer (id) ON DELETE CASCADE ON UPDATE RESTRICT,
  placed_at TEXT NOT NULL,
  note TEXT
);

CREATE TABLE order_item (
  order_id INTEGER NOT NULL,
  line_no INTEGER NOT NULL,
  product_id INTEGER NOT NULL,
  qty INT NOT NULL DEFAULT 1,
  PRIMARY KEY (order_id, line_no),
  CONSTRAINT fk_item_order FOREIGN KEY (order_id) REFERENCES orders (id) ON DELETE CASCADE,
  FOREIGN KEY (product_id) REFERENCES product (id),
  UNIQUE (order_id, product_id)
) WITHOUT ROWID;

CREATE TABLE tag (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  weight REAL,
  data BLOB,
  any_value ANY
) STRICT;

CREATE TABLE loose (a, b NUMERIC, c "weird type", d UNSIGNED BIG INT, e VARCHAR(5), f TINYINT);

CREATE INDEX idx_customer_name ON customer (name COLLATE NOCASE DESC);
CREATE INDEX idx_customer_lower ON customer (lower(email));
CREATE INDEX idx_orders_open ON orders (customer_id, placed_at) WHERE note IS NULL;
CREATE UNIQUE INDEX uq_loose_a ON loose (a);
