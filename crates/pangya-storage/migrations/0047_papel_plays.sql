-- Papel Shuffle and Big Papel plays (issue #13, client 0x014B/0x0186). One row per play, keyed
-- by the operation id derived from the authenticated transport and the exact encrypted frame, so
-- a replayed frame returns the stored draw instead of paying and drawing again. Inventory ids
-- are kept without foreign keys: a coupon row may be gone afterwards.
CREATE TABLE papel_plays (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    pang_cost BIGINT NOT NULL,
    coupon_inventory_id BIGINT,
    coupon_type_id BIGINT,
    coupon_quantity_after BIGINT,
    pang_balance BIGINT NOT NULL,
    points_balance BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_papel_play_payment CHECK (
        (coupon_inventory_id IS NULL AND coupon_type_id IS NULL AND coupon_quantity_after IS NULL
            AND pang_cost > 0)
        OR (coupon_inventory_id IS NOT NULL AND coupon_type_id IS NOT NULL
            AND coupon_quantity_after >= 0 AND pang_cost = 0)
    ),
    CONSTRAINT ck_papel_play_balances CHECK (pang_balance >= 0 AND points_balance >= 0)
);
CREATE INDEX ix_papel_plays_account_created ON papel_plays (account_id, created_at, operation_id);

-- The prizes one play granted, in draw order.
CREATE TABLE papel_play_prizes (
    operation_id UUID NOT NULL REFERENCES papel_plays(operation_id),
    ordinal SMALLINT NOT NULL,
    inventory_id BIGINT NOT NULL,
    item_type_id BIGINT NOT NULL,
    quantity_before BIGINT NOT NULL,
    quantity_after BIGINT NOT NULL,
    color SMALLINT NOT NULL,
    rarity SMALLINT NOT NULL,
    PRIMARY KEY (operation_id, ordinal),
    CONSTRAINT ck_papel_prize_display CHECK (color BETWEEN 0 AND 2 AND rarity BETWEEN 0 AND 2),
    CONSTRAINT ck_papel_prize_ordinal CHECK (ordinal BETWEEN 0 AND 15),
    CONSTRAINT ck_papel_prize_quantities CHECK (quantity_after > quantity_before
        AND quantity_before >= 0)
);

CREATE FUNCTION papel_plays_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'papel play rows are immutable'; END $$;
CREATE TRIGGER tr_papel_plays_immutable
    BEFORE UPDATE OR DELETE ON papel_plays
    FOR EACH ROW EXECUTE FUNCTION papel_plays_are_immutable();
CREATE TRIGGER tr_papel_play_prizes_immutable
    BEFORE UPDATE OR DELETE ON papel_play_prizes
    FOR EACH ROW EXECUTE FUNCTION papel_plays_are_immutable();
