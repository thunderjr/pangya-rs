-- Tiki shop recycling (issue #20, client 0x018D): items with a Tiki block are recycled for
-- mileage at a pang cost; every thousand mileage becomes one Tiki point. SuperSS-Dev keeps both
-- as items, `0x1A0002A7` mileage and `0x1A0002A6` Tiki points (`Game Server/GAME/channel.cpp:
-- 8527-8760`), and so does this server. One row per recycle, keyed by its retail operation id.
CREATE TABLE tiki_recycles (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    pang_cost BIGINT NOT NULL,
    result_pang_balance BIGINT NOT NULL,
    mileage BIGINT NOT NULL,
    tiki_points BIGINT NOT NULL,
    item_ids BIGINT[] NOT NULL,
    item_type_ids BIGINT[] NOT NULL,
    quantities_before BIGINT[] NOT NULL,
    quantities_after BIGINT[] NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_tiki_recycles CHECK (
        pang_cost >= 0 AND result_pang_balance >= 0 AND mileage >= 0 AND tiki_points >= 0
        AND cardinality(item_ids) > 0
        AND cardinality(item_ids) = cardinality(item_type_ids)
        AND cardinality(item_type_ids) = cardinality(quantities_before)
        AND cardinality(quantities_before) = cardinality(quantities_after)
    )
);
CREATE INDEX ix_tiki_recycles_account ON tiki_recycles (account_id, created_at);
