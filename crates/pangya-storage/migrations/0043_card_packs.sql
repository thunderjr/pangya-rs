-- Card pack opening (issue #5, client 0x00CA). One row per opened pack, keyed by the operation id
-- derived from the authenticated transport and the exact encrypted frame, so a replayed frame
-- returns the stored draw instead of opening a second pack. The pack row may be gone afterwards,
-- so inventory ids are recorded without a foreign key, as `item_ledger` does.
CREATE TABLE card_pack_operations (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    pack_inventory_id BIGINT NOT NULL,
    pack_type_id BIGINT NOT NULL,
    pack_quantity_after BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_card_pack_operation_ids CHECK (
        pack_inventory_id > 0 AND pack_type_id BETWEEN 0 AND 4294967295
    ),
    CONSTRAINT ck_card_pack_operation_quantity CHECK (pack_quantity_after >= 0)
);
CREATE INDEX ix_card_pack_operations_account_created
    ON card_pack_operations (account_id, created_at, operation_id);

-- The cards one opening granted, in draw order.
CREATE TABLE card_pack_operation_cards (
    operation_id UUID NOT NULL REFERENCES card_pack_operations(operation_id),
    ordinal SMALLINT NOT NULL,
    inventory_id BIGINT NOT NULL,
    card_type_id BIGINT NOT NULL,
    quantity_after BIGINT NOT NULL,
    PRIMARY KEY (operation_id, ordinal),
    CONSTRAINT ck_card_pack_card_ordinal CHECK (ordinal BETWEEN 0 AND 9),
    CONSTRAINT ck_card_pack_card_ids CHECK (
        inventory_id > 0 AND card_type_id BETWEEN 0 AND 4294967295
    ),
    CONSTRAINT ck_card_pack_card_quantity CHECK (quantity_after > 0)
);

CREATE FUNCTION card_pack_operations_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'card pack operation rows are immutable'; END $$;
CREATE TRIGGER tr_card_pack_operations_immutable
    BEFORE UPDATE OR DELETE ON card_pack_operations
    FOR EACH ROW EXECUTE FUNCTION card_pack_operations_are_immutable();
CREATE TRIGGER tr_card_pack_operation_cards_immutable
    BEFORE UPDATE OR DELETE ON card_pack_operation_cards
    FOR EACH ROW EXECUTE FUNCTION card_pack_operations_are_immutable();
