-- Legacy Tiki shop (issue #20, clients 0x0126-0x0129): items handed in for Tiki points and points
-- spent on `PointShop.iff` offers. SuperSS-Dev keeps the balance as `m_legacy_tiki_pts`
-- (`Game Server/GAME/channel.cpp:14941-15340`); here it is a profile column, and every trade is
-- one row keyed by its retail operation id so a replayed frame returns the stored result.
ALTER TABLE profiles
    ADD COLUMN legacy_tiki_points BIGINT NOT NULL DEFAULT 0,
    ADD CONSTRAINT ck_profiles_legacy_tiki_points CHECK (legacy_tiki_points >= 0);

CREATE TABLE legacy_tiki_trades (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    direction TEXT NOT NULL,
    points_delta BIGINT NOT NULL,
    points_after BIGINT NOT NULL,
    item_ids BIGINT[] NOT NULL,
    item_type_ids BIGINT[] NOT NULL,
    quantities_before BIGINT[] NOT NULL,
    quantities_after BIGINT[] NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_legacy_tiki_trades CHECK (
        direction IN ('hand_in', 'buy')
        AND points_after >= 0
        AND cardinality(item_ids) > 0
        AND cardinality(item_ids) = cardinality(item_type_ids)
        AND cardinality(item_type_ids) = cardinality(quantities_before)
        AND cardinality(quantities_before) = cardinality(quantities_after)
    )
);
CREATE INDEX ix_legacy_tiki_trades_account ON legacy_tiki_trades (account_id, created_at);
