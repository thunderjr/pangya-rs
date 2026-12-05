-- Cadie's Magic Box exchanges (issue #19, client 0x0158). Each row records one committed
-- exchange: the recipe, how many times it ran, what it consumed and what it granted. Kept after
-- the rows it names are gone.
CREATE TABLE magic_box_exchanges (
    id BIGSERIAL PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    recipe INTEGER NOT NULL,
    exchanges INTEGER NOT NULL,
    consumed_inventory_item_ids BIGINT[] NOT NULL,
    consumed_item_type_ids BIGINT[] NOT NULL,
    consumed_quantities BIGINT[] NOT NULL,
    granted_inventory_item_id BIGINT NOT NULL,
    granted_item_type_id BIGINT NOT NULL,
    granted_quantity BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_magic_box_exchanges_counts CHECK (
        recipe > 0 AND exchanges > 0 AND granted_quantity > 0
    )
);
CREATE INDEX ix_magic_box_exchanges_account ON magic_box_exchanges (account_id, created_at);
