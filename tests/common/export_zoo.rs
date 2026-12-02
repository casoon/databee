//! A database with every value kind an export has to format (included via `#[path]`).
#![allow(dead_code)]

/// `a_parent` is read before `b_child` (the foreign key), and `c_loose` has no primary key.
pub const ZOO_SQL: &str = r#"
CREATE SCHEMA ops;
CREATE TYPE mood AS ENUM ('sad', 'it''s ok', 'happy');
CREATE TABLE a_parent (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    b boolean, i2 smallint, i4 integer, i8 bigint,
    n numeric(12,2), nn numeric, r real, d double precision,
    t text, v varchar(20), c char(3),
    by bytea, u uuid, dt date, tm time, tmtz timetz,
    ts timestamp, tstz timestamptz, iv interval,
    j json, jb jsonb,
    ia int[], ta text[], tza timestamptz[], ba bytea[], na numeric[], ja jsonb[],
    e mood, ea mood[], ip inet,
    len int GENERATED ALWAYS AS (length(coalesce(t, ''))) STORED
);
CREATE TABLE b_child (
    id int PRIMARY KEY,
    parent bigint NOT NULL REFERENCES a_parent (id),
    note text
);
CREATE TABLE c_loose (x int, y text);
CREATE TABLE ops."Odd Name" ("select" int PRIMARY KEY, "Mixed Case" text);

INSERT INTO a_parent (id, b, i2, i4, i8, n, nn, r, d, t, v, c, by, u, dt, tm, tmtz, ts, tstz, iv,
                      j, jb, ia, ta, tza, ba, na, ja, e, ea, ip)
OVERRIDING SYSTEM VALUE
VALUES
 (1, true, -32768, 2147483647, 9223372036854775807, 12345.60, 0.000000000000000000001, 0.1, 0.1,
  E'line one\nline "two", with comma\ttab and back\\slash', 'it''s', 'ab',
  '\xdeadbeef', '123e4567-e89b-12d3-a456-426614174000', '2024-02-29', '23:59:59.999999',
  '12:30:00+05:30', '2024-03-10 12:30:45.123456', '2024-03-10 12:30:45.123456+05:30',
  '1 year 2 mons 3 days 04:05:06.789',
  E'{ "a" : [1,  2.50, null],\n "b": "x  y" }', '{"z": 1, "a": {"k": [true, false]}}',
  '{1,NULL,3}', '{"a b","c,d","q\"uote",NULL,"NULL",""}',
  '{"2024-01-01 00:00:00+00","2024-06-30 23:59:59.5+02"}', '{"\\xff","\\x"}',
  '{1.50,NULL,3}', ARRAY['{"k": 1}'::jsonb, NULL],
  'it''s ok', '{sad,happy}', '192.168.0.1/24'),
 (2, false, 0, 0, 0, -0.01, 12345678901234567890.123456789, 'NaN', 'Infinity',
  '', '', '', '\x', NULL, '0044-03-15', '00:00:00', '00:00:00+00', '1999-12-31 23:59:59',
  '-infinity', '-1 days', 'null', '[]', '{{1,2},{3,4}}', '{"€ ü 日本"}', NULL, '{}', NULL, '{}',
  'happy', NULL, NULL),
 (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, '-Infinity', NULL, NULL, NULL, NULL, NULL, NULL,
  NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);

SELECT setval(pg_get_serial_sequence('a_parent', 'id'), 10);

INSERT INTO b_child (id, parent, note)
SELECT g, 1 + g % 3, CASE WHEN g % 7 = 0 THEN NULL ELSE 'note ' || g || E'\t' || repeat('x', g % 5) END
FROM generate_series(1, 1203) g;

INSERT INTO c_loose VALUES (2, 'b'), (1, 'z'), (1, 'a'), (NULL, 'n'), (1, 'a'), (10, NULL), (NULL, NULL);
INSERT INTO ops."Odd Name" VALUES (2, 'two'), (1, E'o''ne \\ x');
"#;

/// Row count and a checksum of the rows (as text, sorted) of every table of the zoo.
pub const CHECKSUM_SQL: &str = r#"
SELECT 'ops.Odd Name', count(*)::text, md5(coalesce(string_agg(t::text, E'\n' ORDER BY t::text), '')) FROM ops."Odd Name" t
UNION ALL SELECT 'public.a_parent', count(*)::text, md5(coalesce(string_agg(t::text, E'\n' ORDER BY t::text), '')) FROM a_parent t
UNION ALL SELECT 'public.b_child', count(*)::text, md5(coalesce(string_agg(t::text, E'\n' ORDER BY t::text), '')) FROM b_child t
UNION ALL SELECT 'public.c_loose', count(*)::text, md5(coalesce(string_agg(t::text, E'\n' ORDER BY t::text), '')) FROM c_loose t
ORDER BY 1
"#;
