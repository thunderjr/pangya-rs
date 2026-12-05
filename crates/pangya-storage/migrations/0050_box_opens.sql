-- Box openings (issue #13, client 0x00EF). The prize goes to the mailbox, as SuperSS and K4T
-- deliver it, so mails gain a 'box' kind. One row per opening, keyed by the operation id derived
-- from the authenticated transport and the exact encrypted frame, so a replayed frame returns the
-- stored opening instead of spending the box again. Inventory and mail ids are kept without
-- foreign keys: those rows may be gone afterwards.
ALTER TABLE mails DROP CONSTRAINT ck_mails_kind;
ALTER TABLE mails ADD CONSTRAINT ck_mails_kind CHECK (kind IN ('letter', 'gift', 'box'));

CREATE TABLE box_opens (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    box_type_id BIGINT NOT NULL,
    box_inventory_id BIGINT NOT NULL,
    box_quantity_after BIGINT NOT NULL,
    key_type_id BIGINT,
    key_inventory_id BIGINT,
    key_quantity_after BIGINT,
    mail_id BIGINT NOT NULL,
    prize_type_id BIGINT NOT NULL,
    prize_quantity INTEGER NOT NULL,
    pang_balance BIGINT NOT NULL,
    points_balance BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_box_open_box CHECK (box_quantity_after >= 0),
    CONSTRAINT ck_box_open_key CHECK (
        (key_type_id IS NULL AND key_inventory_id IS NULL AND key_quantity_after IS NULL)
        OR (key_type_id IS NOT NULL AND key_inventory_id IS NOT NULL AND key_quantity_after >= 0)
    ),
    CONSTRAINT ck_box_open_prize CHECK (prize_quantity > 0
        AND prize_type_id BETWEEN 0 AND 4294967295),
    CONSTRAINT ck_box_open_balances CHECK (pang_balance >= 0 AND points_balance >= 0)
);
CREATE INDEX ix_box_opens_account_created ON box_opens (account_id, created_at, operation_id);

-- Items an opening filed straight into the inventory (the opened Spinning Cube, the Papel Box's
-- keys), in order.
CREATE TABLE box_open_grants (
    operation_id UUID NOT NULL REFERENCES box_opens(operation_id),
    ordinal SMALLINT NOT NULL,
    inventory_id BIGINT NOT NULL,
    item_type_id BIGINT NOT NULL,
    quantity_before BIGINT NOT NULL,
    quantity_after BIGINT NOT NULL,
    PRIMARY KEY (operation_id, ordinal),
    CONSTRAINT ck_box_open_grant_ordinal CHECK (ordinal BETWEEN 0 AND 3),
    CONSTRAINT ck_box_open_grant_quantities CHECK (quantity_after > quantity_before
        AND quantity_before >= 0)
);

CREATE FUNCTION box_opens_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'box open rows are immutable'; END $$;
CREATE TRIGGER tr_box_opens_immutable
    BEFORE UPDATE OR DELETE ON box_opens
    FOR EACH ROW EXECUTE FUNCTION box_opens_are_immutable();
CREATE TRIGGER tr_box_open_grants_immutable
    BEFORE UPDATE OR DELETE ON box_open_grants
    FOR EACH ROW EXECUTE FUNCTION box_opens_are_immutable();
