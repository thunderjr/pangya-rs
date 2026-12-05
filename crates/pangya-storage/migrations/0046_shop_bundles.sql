-- Shop purchases of characters and set items (real-client session, 2026-12). A character is a
-- `characters` row and a set expands into its contents, so neither fits the single-row
-- inventory purchase ledger; each committed purchase is one row here, keyed by the same
-- operation id the retail purchase path derives, so a replayed frame returns this result.
CREATE TABLE shop_bundle_purchases (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    sold_item_type_id BIGINT NOT NULL,
    pang_cost BIGINT NOT NULL,
    result_pang_balance BIGINT NOT NULL,
    granted_item_type_ids BIGINT[] NOT NULL,
    granted_ids BIGINT[] NOT NULL,
    granted_quantities BIGINT[] NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_shop_bundle_purchases_amounts CHECK (pang_cost >= 0 AND result_pang_balance >= 0),
    CONSTRAINT ck_shop_bundle_purchases_granted CHECK (
        cardinality(granted_item_type_ids) > 0
        AND cardinality(granted_item_type_ids) = cardinality(granted_ids)
        AND cardinality(granted_ids) = cardinality(granted_quantities)
    )
);
CREATE INDEX ix_shop_bundle_purchases_account ON shop_bundle_purchases (account_id, created_at);
