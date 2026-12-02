-- Fixture `shop` for MySQL and MariaDB: every column type and the special cases of the adapter.
-- Runs in a database chosen by the caller. Zero dates need a relaxed sql_mode.
SET SESSION sql_mode = 'NO_ENGINE_SUBSTITUTION';

CREATE TABLE category (
  id INT NOT NULL AUTO_INCREMENT,
  parent_id INT NULL,
  name VARCHAR(80) NOT NULL,
  PRIMARY KEY (id),
  CONSTRAINT fk_category_parent FOREIGN KEY (parent_id) REFERENCES category (id) ON DELETE SET NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci COMMENT='Product categories';

CREATE TABLE customer (
  id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
  email VARCHAR(190) NOT NULL COMMENT 'Login, unique ignoring case',
  name VARCHAR(100) NOT NULL,
  country CHAR(2) CHARACTER SET ascii COLLATE ascii_bin NOT NULL DEFAULT 'DE',
  is_active TINYINT(1) NOT NULL DEFAULT 1,
  balance DECIMAL(12,2) NOT NULL DEFAULT 0.00,
  rating FLOAT NULL,
  ratio DOUBLE NULL,
  flags BIT(8) NULL,
  bio TEXT NULL,
  birthday DATE NULL,
  last_login DATETIME(6) NULL,
  created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,
  status ENUM('new','active','blocked') NOT NULL DEFAULT 'new',
  tags SET('vip','newsletter','beta') NULL,
  PRIMARY KEY (id),
  UNIQUE KEY uq_customer_email (email),
  KEY idx_customer_name (name(20)),
  FULLTEXT KEY ft_customer_bio (bio)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci COMMENT='Customers of the shop';

CREATE TABLE product (
  id INT NOT NULL AUTO_INCREMENT,
  category_id INT NULL,
  sku VARCHAR(40) NOT NULL,
  title VARCHAR(200) NOT NULL,
  price DECIMAL(10,2) NOT NULL,
  gross DECIMAL(10,2) AS (price * 1.19) STORED,
  price_cents INT AS (price * 100) VIRTUAL,
  weight_g MEDIUMINT UNSIGNED NULL,
  stock SMALLINT NOT NULL DEFAULT 0,
  rank_no TINYINT NULL,
  attrs JSON NULL,
  location POINT NOT NULL,
  PRIMARY KEY (id),
  UNIQUE KEY uq_product_sku (sku),
  KEY idx_product_category (category_id),
  SPATIAL KEY sp_product_location (location),
  CONSTRAINT fk_product_category FOREIGN KEY (category_id) REFERENCES category (id),
  CONSTRAINT chk_product_price CHECK (price >= 0),
  CONSTRAINT chk_product_sku CHECK (CHAR_LENGTH(sku) > 2)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci;

CREATE TABLE orders (
  id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
  customer_id BIGINT UNSIGNED NOT NULL,
  placed_at DATETIME NOT NULL,
  note TEXT NULL,
  PRIMARY KEY (id),
  KEY idx_orders_customer_placed (customer_id, placed_at DESC),
  CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES customer (id)
    ON DELETE CASCADE ON UPDATE RESTRICT
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci;

CREATE TABLE order_item (
  order_id BIGINT UNSIGNED NOT NULL,
  line_no SMALLINT UNSIGNED NOT NULL,
  product_id INT NOT NULL,
  qty INT UNSIGNED ZEROFILL NOT NULL DEFAULT 1,
  PRIMARY KEY (order_id, line_no),
  UNIQUE KEY uq_order_item_product (order_id, product_id),
  KEY idx_order_item_product (product_id),
  CONSTRAINT fk_order_item_order FOREIGN KEY (order_id) REFERENCES orders (id) ON DELETE CASCADE,
  CONSTRAINT fk_order_item_product FOREIGN KEY (product_id) REFERENCES product (id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci;

CREATE TABLE legacy_event (
  id INT NOT NULL AUTO_INCREMENT,
  happened DATETIME NOT NULL DEFAULT '0000-00-00 00:00:00',
  due DATE NULL,
  label VARCHAR(40) NOT NULL DEFAULT 'none',
  PRIMARY KEY (id)
) ENGINE=MyISAM DEFAULT CHARSET=latin1;

CREATE TABLE all_types (
  id INT NOT NULL,
  c_tinyint TINYINT NULL,
  c_smallint SMALLINT NULL,
  c_mediumint MEDIUMINT NULL,
  c_int INT NULL,
  c_bigint BIGINT NULL,
  c_decimal DECIMAL(20,6) NULL,
  c_float FLOAT NULL,
  c_double DOUBLE NULL,
  c_bit BIT(1) NULL,
  c_char CHAR(10) NULL,
  c_varchar VARCHAR(255) NULL,
  c_tinytext TINYTEXT NULL,
  c_text TEXT NULL,
  c_mediumtext MEDIUMTEXT NULL,
  c_longtext LONGTEXT NULL,
  c_binary BINARY(16) NULL,
  c_varbinary VARBINARY(64) NULL,
  c_tinyblob TINYBLOB NULL,
  c_blob BLOB NULL,
  c_mediumblob MEDIUMBLOB NULL,
  c_longblob LONGBLOB NULL,
  c_date DATE NULL,
  c_time TIME(3) NULL,
  c_datetime DATETIME NULL,
  c_timestamp TIMESTAMP NULL,
  c_year YEAR NULL,
  c_enum ENUM('x','y z','it''s') NULL,
  c_set SET('a','b','c') NULL,
  c_json JSON NULL,
  c_geometry GEOMETRY NULL,
  PRIMARY KEY (id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci;
