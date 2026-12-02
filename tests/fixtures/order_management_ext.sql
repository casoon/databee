-- Roundtrip additions, applied after order_management.sql.
-- Arrays, precision, referential actions, DEFERRABLE, composite unique keys,
-- expressions PostgreSQL rewrites, a second schema and identifiers that need quoting.

ALTER TABLE "order"
    ADD COLUMN qty         integer NOT NULL DEFAULT 1,
    ADD COLUMN tags        text[],
    ADD COLUMN history     order_status[],
    ADD COLUMN shipped_at  timestamptz(3),
    ADD COLUMN note        text NOT NULL DEFAULT 'x'::text,
    ADD CONSTRAINT order_qty_check CHECK (qty > 0 AND qty < 1000);

CREATE TABLE order_item (
    id         bigint GENERATED ALWAYS AS IDENTITY,
    order_id   bigint NOT NULL,
    position   integer NOT NULL,
    sku        citext NOT NULL,
    labels     varchar(20)[],
    amount     numeric,
    ratio      real,
    dbl        double precision,
    small      smallint,
    flag       boolean NOT NULL DEFAULT false,
    ip         inet,
    payload    jsonb,
    raw        json,
    uid        uuid,
    blob       bytea,
    day        date,
    at         time(3) without time zone,
    period     interval,
    CONSTRAINT order_item_pkey PRIMARY KEY (id),
    CONSTRAINT order_item_order_fkey FOREIGN KEY (order_id)
        REFERENCES "order" (id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    CONSTRAINT order_item_order_position_key UNIQUE (order_id, position)
);
COMMENT ON TABLE order_item IS 'Line items; it''s a "quoted" comment';
COMMENT ON COLUMN order_item.position IS 'Position within the order';
CREATE INDEX order_item_sku_idx ON order_item (sku) INCLUDE (position);
CREATE UNIQUE INDEX order_item_lower_sku_idx ON order_item (lower(sku::text)) WHERE position > 0;

CREATE SCHEMA ops;
COMMENT ON SCHEMA ops IS 'Operations';
CREATE TABLE ops.event (
    id           integer PRIMARY KEY,
    customer_id  bigint,
    kind         public.order_status NOT NULL DEFAULT 'paid',
    CONSTRAINT event_customer_fkey FOREIGN KEY (customer_id)
        REFERENCES public.customer (id) ON DELETE SET NULL ON UPDATE CASCADE
);
CREATE TABLE ops."Odd Name" (
    "Order"  integer PRIMARY KEY,
    "x y"    text
);
CREATE INDEX odd_lower_idx ON ops."Odd Name" (lower("x y"));
