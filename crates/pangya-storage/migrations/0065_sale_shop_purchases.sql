-- Player sale shop purchases (issue #14, client 0x007D). The shop itself lives in the room actor,
-- in memory, as in SuperSS; a sale moves Pang and the item between two accounts, so it is
-- recorded here, keyed by the operation id derived from the buyer's authenticated transport and
-- the exact encrypted frame, so a replayed frame returns the stored sale instead of buying again.
CREATE TABLE sale_shop_purchases (
    operation_id UUID PRIMARY KEY,
    buyer_account_id BIGINT NOT NULL REFERENCES accounts(id),
    seller_account_id BIGINT NOT NULL REFERENCES accounts(id),
    item_type_id BIGINT NOT NULL,
    quantity INTEGER NOT NULL,
    unit_price BIGINT NOT NULL,
    total BIGINT NOT NULL,
    seller_credit BIGINT NOT NULL,
    seller_inventory_id BIGINT NOT NULL,
    seller_quantity_before BIGINT NOT NULL,
    seller_quantity_after BIGINT NOT NULL,
    buyer_inventory_id BIGINT NOT NULL,
    buyer_quantity_before BIGINT NOT NULL,
    buyer_quantity_after BIGINT NOT NULL,
    buyer_pang_after BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_sale_shop_purchases_parties CHECK (buyer_account_id <> seller_account_id),
    CONSTRAINT ck_sale_shop_purchases_amounts CHECK (quantity > 0 AND unit_price > 0
        AND total > 0 AND seller_credit >= 0 AND seller_credit <= total
        AND buyer_pang_after >= 0),
    CONSTRAINT ck_sale_shop_purchases_rows CHECK (seller_quantity_after >= 0
        AND seller_quantity_before > seller_quantity_after
        AND buyer_quantity_after > buyer_quantity_before AND buyer_quantity_before >= 0)
);
CREATE INDEX ix_sale_shop_purchases_seller ON sale_shop_purchases (seller_account_id, created_at);
CREATE INDEX ix_sale_shop_purchases_buyer ON sale_shop_purchases (buyer_account_id, created_at);

CREATE FUNCTION sale_shop_purchases_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'sale shop purchases are immutable'; END $$;
CREATE TRIGGER tr_sale_shop_purchases_immutable
    BEFORE UPDATE OR DELETE ON sale_shop_purchases
    FOR EACH ROW EXECUTE FUNCTION sale_shop_purchases_are_immutable();
