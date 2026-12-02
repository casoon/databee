INSERT INTO customer (id, email, name, is_active, balance, rating, bio, avatar, born, last_login, created_at, prefs)
VALUES
  (1, 'ann@example.com', 'Ann ''Anna'' Lee', 1, 12.5, 1.5, 'Tab' || char(9) || 'here' || char(10) || 'new \ line', x'00ff10', '1990-02-03', '2024-03-10 07:00:45', '2024-01-02 03:04:05', '{"a": [1, 2]}'),
  (2, 'bob@example.com', 'Bob', 0, 0, NULL, NULL, NULL, NULL, NULL, '2024-02-02 00:00:00', NULL),
  (3, 'cy@example.com', 'Cy é', 1, 99999999.99, 2.0, '', x'', '0000-00-00', NULL, '2024-03-03 12:00:00', NULL);
INSERT INTO product (id, sku, title, price) VALUES (1, 'SKU-001', 'Widget', 10), (2, 'SKU-002', 'Gadget', 20.5);
INSERT INTO orders (id, customer_id, placed_at, note) VALUES (1, 1, '2024-03-10 08:00:00', 'first'), (2, 1, '2024-03-11 09:30:00', NULL);
INSERT INTO order_item (order_id, line_no, product_id, qty) VALUES (1, 1, 1, 2), (1, 2, 2, 1), (2, 1, 1, 3);
INSERT INTO tag (id, name, weight, data, any_value) VALUES (1, 'a', 0.1, x'01', 5), (2, 'b', NULL, NULL, 'text');
INSERT INTO loose VALUES (1, '7', 'x', 9223372036854775807, 'abc', -3), (NULL, NULL, NULL, NULL, NULL, NULL), (2.5, 1e100, x'ab', 1, 'x', 1);
