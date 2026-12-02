-- Rows of the `shop` fixture, including zero dates and values that need escaping.
SET SESSION sql_mode = 'NO_ENGINE_SUBSTITUTION';
SET SESSION time_zone = '+00:00';
INSERT INTO category (id, parent_id, name) VALUES (1, NULL, 'Books'), (2, 1, 'Comics');
INSERT INTO customer (id, email, name, country, is_active, balance, rating, ratio, flags, bio, birthday,
                      last_login, created_at, updated_at, status, tags)
VALUES
  (1, 'ann@example.com', 'Ann ''Anna'' Lee', 'DE', 1, 12.50, 1.5, 0.1, b'00000101', 'Tab\there\nnew line \\ backslash', '1990-02-03',
   '2024-03-10 07:00:45.123456', '2024-01-02 03:04:05', '2024-01-02 03:04:05', 'active', 'vip,beta'),
  (2, 'bob@example.com', 'Bob', 'AT', 0, 0.00, NULL, NULL, NULL, NULL, NULL,
   NULL, '2024-02-02 00:00:00', '2024-02-02 00:00:00', 'new', NULL),
  (3, 'cy@example.com', 'Cy éü', 'CH', 1, 99999999.99, 2.5, 1e-7, b'11111111', '', '0000-00-00',
   NULL, '2024-03-03 12:00:00', '2024-03-03 12:00:00', 'blocked', '');
INSERT INTO product (id, category_id, sku, title, price, weight_g, stock, rank_no, attrs, location)
VALUES
  (1, 2, 'SKU-001', 'Widget', 10.00, 500, 5, -3, '{"color": "red", "n": [1, 2]}', ST_GeomFromText('POINT(1 2)')),
  (2, NULL, 'SKU-002', 'Gadget', 20.50, NULL, 0, NULL, NULL, ST_GeomFromText('POINT(3 4)'));
INSERT INTO orders (id, customer_id, placed_at, note) VALUES
  (1, 1, '2024-03-10 08:00:00', 'first'), (2, 1, '2024-03-11 09:30:00', NULL);
INSERT INTO order_item (order_id, line_no, product_id, qty) VALUES (1, 1, 1, 2), (1, 2, 2, 1), (2, 1, 1, 3);
INSERT INTO legacy_event (id, happened, due, label) VALUES
  (1, '0000-00-00 00:00:00', '0000-00-00', 'zero'), (2, '2020-05-06 07:08:09', NULL, 'normal');
INSERT INTO all_types (id, c_tinyint, c_smallint, c_mediumint, c_int, c_bigint, c_decimal, c_float, c_double,
  c_bit, c_char, c_varchar, c_tinytext, c_text, c_mediumtext, c_longtext, c_binary, c_varbinary, c_tinyblob,
  c_blob, c_mediumblob, c_longblob, c_date, c_time, c_datetime, c_timestamp, c_year, c_enum, c_set, c_json, c_geometry)
VALUES
  (1, -128, -32768, -8388608, -2147483648, -9223372036854775808, 12345678901234.123456, 3.5, 2.25,
   b'1', 'char', 'varchar', 'tiny', 'text', 'medium', 'long', UNHEX('00112233445566778899AABBCCDDEEFF'),
   UNHEX('CAFE'), UNHEX('00'), UNHEX('FF00FF'), UNHEX('01'), UNHEX('02'), '2024-12-31', '-12:34:56.789',
   '2024-12-31 23:59:59', '2024-12-31 23:59:59', 2024, 'y z', 'a,c', '{"k": "v"}', ST_GeomFromText('POINT(5 6)')),
  (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
   NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
