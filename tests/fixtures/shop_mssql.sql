-- Fixture `shop` for SQL Server 2022: every column type and the special cases of the adapter,
-- plus objects the model does not capture (reported as gaps) and two native columns without
-- an equivalent in other databases (hierarchyid, sql_variant). Batches are separated by `GO`
-- lines; runs in a database chosen by the caller.
CREATE SCHEMA shop;
GO
CREATE SCHEMA ref;
GO
EXEC sp_addextendedproperty @name = N'MS_Description', @value = N'Tables of the shop',
     @level0type = N'SCHEMA', @level0name = N'shop';
GO
CREATE TYPE shop.email_address FROM nvarchar(200) NOT NULL;
GO
CREATE TABLE ref.country (
  code char(2) COLLATE Latin1_General_100_BIN2 NOT NULL,
  name nvarchar(100) NOT NULL,
  CONSTRAINT pk_country PRIMARY KEY CLUSTERED (code)
);
GO
CREATE TABLE shop.category (
  id int IDENTITY(1,1) NOT NULL,
  parent_id int NULL,
  name nvarchar(80) NOT NULL,
  node hierarchyid NULL,
  CONSTRAINT pk_category PRIMARY KEY (id),
  CONSTRAINT fk_category_parent FOREIGN KEY (parent_id) REFERENCES shop.category (id)
);
GO
EXEC sp_addextendedproperty @name = N'MS_Description', @value = N'Product categories',
     @level0type = N'SCHEMA', @level0name = N'shop', @level1type = N'TABLE', @level1name = N'category';
GO
CREATE TABLE shop.customer (
  id bigint IDENTITY(1000,5) NOT NULL,
  email nvarchar(200) COLLATE SQL_Latin1_General_CP1_CS_AS NOT NULL,
  display_name varchar(80) NULL,
  country char(2) COLLATE Latin1_General_100_BIN2 NOT NULL CONSTRAINT df_customer_country DEFAULT ('DE'),
  is_active bit NOT NULL DEFAULT 1,
  balance money NOT NULL DEFAULT 0,
  rating real NULL,
  ratio float NULL,
  bio nvarchar(max) NULL,
  birthday date NULL,
  created_at datetime2(3) NOT NULL CONSTRAINT df_customer_created DEFAULT (sysutcdatetime()),
  CONSTRAINT pk_customer PRIMARY KEY NONCLUSTERED (id),
  CONSTRAINT uq_customer_email UNIQUE (email),
  CONSTRAINT fk_customer_country FOREIGN KEY (country) REFERENCES ref.country (code) ON UPDATE CASCADE
);
GO
CREATE CLUSTERED INDEX ix_customer_created ON shop.customer (created_at DESC);
GO
CREATE UNIQUE NONCLUSTERED INDEX ux_customer_display ON shop.customer (display_name)
  WHERE display_name IS NOT NULL;
GO
EXEC sp_addextendedproperty @name = N'MS_Description', @value = N'Login, unique with case',
     @level0type = N'SCHEMA', @level0name = N'shop', @level1type = N'TABLE', @level1name = N'customer',
     @level2type = N'COLUMN', @level2name = N'email';
GO
CREATE TABLE shop.product (
  id int IDENTITY(1,1) NOT NULL,
  category_id int NULL,
  sku varchar(40) NOT NULL,
  title nvarchar(200) NOT NULL,
  price decimal(10,2) NOT NULL,
  gross AS (CONVERT(decimal(10,2), price * 1.19)) PERSISTED,
  price_cents AS (CONVERT(int, price * 100)),
  weight_g smallint NULL,
  stock smallint NOT NULL CONSTRAINT df_product_stock DEFAULT (0),
  rank_no tinyint NULL,
  attrs nvarchar(max) NULL,
  CONSTRAINT pk_product PRIMARY KEY (id),
  CONSTRAINT uq_product_sku UNIQUE (sku),
  CONSTRAINT fk_product_category FOREIGN KEY (category_id) REFERENCES shop.category (id) ON DELETE SET NULL,
  CONSTRAINT chk_product_price CHECK (price >= 0),
  CONSTRAINT chk_product_sku CHECK (LEN(sku) > 2)
);
GO
CREATE NONCLUSTERED INDEX ix_product_category ON shop.product (category_id, price DESC)
  INCLUDE (title, stock);
GO
CREATE TABLE shop.[order] (
  id int IDENTITY(1,1) NOT NULL,
  customer_id bigint NOT NULL,
  placed_at datetimeoffset(3) NOT NULL,
  shipped_on date NULL,
  status varchar(20) NOT NULL CONSTRAINT df_order_status DEFAULT ('new'),
  note nvarchar(500) NULL,
  CONSTRAINT pk_order PRIMARY KEY (id),
  CONSTRAINT ck_order_status CHECK (status IN ('new', 'paid', 'shipped')),
  CONSTRAINT fk_order_customer FOREIGN KEY (customer_id) REFERENCES shop.customer (id) ON DELETE CASCADE
);
GO
CREATE NONCLUSTERED INDEX ix_order_open ON shop.[order] (customer_id, placed_at DESC)
  WHERE status <> 'shipped';
GO
CREATE TABLE shop.order_item (
  order_id int NOT NULL,
  line_no smallint NOT NULL,
  product_id int NOT NULL,
  qty int NOT NULL CONSTRAINT df_item_qty DEFAULT (1),
  CONSTRAINT pk_order_item PRIMARY KEY (order_id, line_no),
  CONSTRAINT fk_item_order FOREIGN KEY (order_id) REFERENCES shop.[order] (id) ON DELETE CASCADE,
  CONSTRAINT fk_item_product FOREIGN KEY (product_id) REFERENCES shop.product (id),
  CONSTRAINT ck_item_qty CHECK (qty > 0)
);
GO
CREATE TABLE shop.setting (
  name nvarchar(60) NOT NULL,
  value sql_variant NULL,
  contact shop.email_address,
  CONSTRAINT pk_setting PRIMARY KEY (name)
);
GO
CREATE TABLE shop.sync_state (
  id int NOT NULL,
  token rowversion NOT NULL,
  payload varbinary(max) NULL,
  CONSTRAINT pk_sync_state PRIMARY KEY (id)
);
GO
CREATE TABLE shop.all_types (
  id int NOT NULL,
  c_bit bit NULL,
  c_tinyint tinyint NULL,
  c_smallint smallint NULL,
  c_int int NULL,
  c_bigint bigint NULL,
  c_decimal decimal(18,4) NULL,
  c_numeric numeric(9,2) NULL,
  c_money money NULL,
  c_smallmoney smallmoney NULL,
  c_real real NULL,
  c_float float NULL,
  c_char char(3) NULL,
  c_varchar varchar(50) NULL,
  c_nchar nchar(5) NULL,
  c_nvarchar nvarchar(50) NULL,
  c_nvarchar_max nvarchar(max) NULL,
  c_varchar_max varchar(max) NULL,
  c_text text NULL,
  c_ntext ntext NULL,
  c_binary binary(4) NULL,
  c_varbinary varbinary(16) NULL,
  c_varbinary_max varbinary(max) NULL,
  c_image image NULL,
  c_date date NULL,
  c_time time(3) NULL,
  c_datetime datetime NULL,
  c_datetime2 datetime2(5) NULL,
  c_smalldatetime smalldatetime NULL,
  c_datetimeoffset datetimeoffset(2) NULL,
  c_uniqueidentifier uniqueidentifier NULL,
  c_xml xml NULL,
  c_variant sql_variant NULL,
  c_hierarchyid hierarchyid NULL,
  c_geometry geometry NULL,
  c_geography geography NULL,
  CONSTRAINT pk_all_types PRIMARY KEY (id)
);
GO
-- No primary key: the reader sorts by all columns.
CREATE TABLE shop.log_line (
  at datetime2(0) NOT NULL,
  line nvarchar(200) NOT NULL
);
GO
-- Not captured: views, routines, triggers, sequences, synonyms, partitioning, columnstore,
-- system-versioned tables, users, roles and grants.
CREATE VIEW shop.v_open_orders AS SELECT id, customer_id FROM shop.[order] WHERE status <> 'shipped';
GO
CREATE PROCEDURE shop.usp_recent_orders @days int AS
  SELECT id, placed_at FROM shop.[order] WHERE placed_at > DATEADD(day, -@days, SYSDATETIMEOFFSET());
GO
CREATE FUNCTION shop.fn_line_total(@price decimal(10,2), @qty int) RETURNS decimal(12,2) AS
BEGIN
  RETURN @price * @qty;
END;
GO
CREATE TRIGGER shop.tr_order_touch ON shop.[order] AFTER UPDATE AS
BEGIN
  SET NOCOUNT ON;
END;
GO
CREATE SEQUENCE shop.seq_invoice AS int START WITH 100 INCREMENT BY 1;
GO
CREATE SYNONYM shop.syn_customer FOR shop.customer;
GO
CREATE PARTITION FUNCTION pf_year (int) AS RANGE LEFT FOR VALUES (2020, 2021);
GO
CREATE PARTITION SCHEME ps_year AS PARTITION pf_year ALL TO ([PRIMARY]);
GO
CREATE TABLE shop.event_log (
  id int NOT NULL,
  year int NOT NULL,
  what nvarchar(100) NULL
) ON ps_year (year);
GO
CREATE TABLE shop.fact (
  id int NOT NULL,
  amount decimal(12,2) NOT NULL,
  CONSTRAINT pk_fact PRIMARY KEY (id)
);
GO
CREATE NONCLUSTERED COLUMNSTORE INDEX ncci_fact ON shop.fact (amount);
GO
CREATE TABLE shop.price (
  id int NOT NULL,
  amount money NOT NULL,
  valid_from datetime2(0) GENERATED ALWAYS AS ROW START HIDDEN NOT NULL,
  valid_to datetime2(0) GENERATED ALWAYS AS ROW END HIDDEN NOT NULL,
  PERIOD FOR SYSTEM_TIME (valid_from, valid_to),
  CONSTRAINT pk_price PRIMARY KEY (id)
) WITH (SYSTEM_VERSIONING = ON (HISTORY_TABLE = shop.price_history));
GO
CREATE ROLE shop_reader;
GO
CREATE USER shop_app WITHOUT LOGIN;
GO
GRANT SELECT ON SCHEMA::shop TO shop_reader;
GO
