-- Rows of the `shop` fixture for SQL Server, including values that need escaping.
INSERT INTO ref.country (code, name) VALUES ('DE', N'Germany'), ('AT', N'Austria'), ('CH', N'Switzerland');
GO
INSERT INTO shop.category (parent_id, name, node) VALUES (NULL, N'Books', hierarchyid::Parse('/1/'));
INSERT INTO shop.category (parent_id, name, node) VALUES (1, N'Comics', hierarchyid::Parse('/1/1/'));
GO
INSERT INTO shop.customer (email, display_name, country, is_active, balance, rating, ratio, bio, birthday, created_at)
VALUES
  (N'ann@example.com', 'Ann ''Anna'' Lee', 'DE', 1, 12.50, 1.5, 0.1, N'Tab	here
new line \ backslash', '1990-02-03', '2024-01-02 03:04:05.123'),
  (N'bob@example.com', NULL, 'AT', 0, 0, NULL, NULL, NULL, NULL, '2024-02-02 00:00:00'),
  (N'cy@example.com', 'Cy', 'CH', 1, 922337203685477.5807, 2.5, 1e-7, N'', '1900-01-01', '2024-03-03 12:00:00');
GO
INSERT INTO shop.product (category_id, sku, title, price, weight_g, stock, rank_no, attrs) VALUES
  (2, 'SKU-001', N'Widget', 10.00, 500, 5, 3, N'{"color": "red", "n": [1, 2]}'),
  (NULL, 'SKU-002', N'Gadget ü € 日本', 20.50, NULL, 0, NULL, NULL);
GO
INSERT INTO shop.[order] (customer_id, placed_at, shipped_on, status, note) VALUES
  (1000, '2024-03-10 08:00:00.000 +01:00', NULL, 'new', N'first'),
  (1000, '2024-03-11 09:30:00.500 -05:00', '2024-03-12', 'shipped', NULL),
  (1005, '2024-03-12 10:00:00.000 +00:00', NULL, 'paid', N'it''s here');
GO
INSERT INTO shop.order_item (order_id, line_no, product_id, qty) VALUES (1, 1, 1, 2), (1, 2, 2, 1), (2, 1, 1, 3);
GO
INSERT INTO shop.setting (name, value, contact) VALUES (N'retries', CAST(3 AS sql_variant), N'ops@example.com');
INSERT INTO shop.setting (name, value, contact) VALUES (N'greeting', CAST(N'hello' AS sql_variant), N'a@b.c');
GO
INSERT INTO shop.sync_state (id, payload) VALUES (1, 0x00FF10), (2, NULL);
GO
INSERT INTO shop.all_types VALUES
  (1, 1, 255, -32768, -2147483648, -9223372036854775808, 12345678901234.1234, 1234567.89,
   922337203685477.5807, -214748.3648, 3.5, 2.25,
   'abc', 'varchar', N'nchar', N'nvarchar ü', N'max ''text''', 'varchar max', 'legacy text', N'legacy ntext',
   0x00112233, 0xCAFE, 0xFF00FF, 0x01,
   '2024-12-31', '23:59:59.123', '2024-12-31 23:59:59.997', '2024-12-31 23:59:59.12345',
   '2024-12-31 23:59:00', '2024-12-31 23:59:59.12 +05:30',
   '6F9619FF-8B86-D011-B42D-00C04FC964FF', N'<a x="1">t</a>', CAST(42 AS int),
   hierarchyid::Parse('/1/2/'), geometry::STGeomFromText('POINT (5 6)', 0),
   geography::STGeomFromText('POINT (7 8)', 4326));
INSERT INTO shop.all_types (id) VALUES (2);
INSERT INTO shop.all_types VALUES
  (3, 0, 0, 0, 0, 0, -0.5, -0.01, 0, 0, 0, 1e300,
   '', '', N'', N'', N'', '', '', N'', 0x00000000, 0x, 0x, 0x,
   '0001-01-01', '00:00:00', '1753-01-01', '0001-01-01', '1900-01-01', '0001-01-01 00:00:00 -14:00',
   '00000000-0000-0000-0000-000000000000', N'<r/>', CAST(N'v' AS nvarchar(10)), NULL, NULL, NULL);
GO
INSERT INTO shop.log_line (at, line) VALUES
  ('2024-01-01 00:00:02', N'second'), ('2024-01-01 00:00:01', N'first'), ('2024-01-01 00:00:01', N'also first');
GO
