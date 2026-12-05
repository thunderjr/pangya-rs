-- Items stored in the locker (issue #6, client 0x00CE/0x00CF). A deposit moves the inventory row
-- here, keeping its id, and deletes it from inventory_items, so nothing that reads the inventory
-- sees it; a withdrawal puts it back under the same id. SuperSS does the same with a `valid`
-- flag on the warehouse row (`ProcAddItemDolfiniLocker`, `ProcMoveItemDolfiniLocker`).
CREATE TABLE locker_items (
    id BIGSERIAL PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    inventory_id BIGINT NOT NULL,
    item_type_id BIGINT NOT NULL,
    starter_key TEXT NOT NULL,
    quantity BIGINT NOT NULL,
    durability BIGINT,
    expires_at TIMESTAMPTZ,
    inventory_class TEXT NOT NULL,
    item_created_at TIMESTAMPTZ NOT NULL,
    deposited_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT uq_locker_items_inventory UNIQUE (inventory_id),
    CONSTRAINT ck_locker_items_quantity CHECK (quantity > 0)
);
CREATE INDEX ix_locker_items_account ON locker_items (account_id, id DESC);

-- Deposits and withdrawals, keyed by the operation id derived from the authenticated transport
-- and the exact encrypted frame, so a replayed frame returns the stored result instead of
-- moving anything again.
CREATE TABLE locker_item_moves (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    deposit BOOLEAN NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE locker_item_move_rows (
    operation_id UUID NOT NULL REFERENCES locker_item_moves(operation_id),
    ordinal SMALLINT NOT NULL,
    locker_index BIGINT NOT NULL,
    inventory_id BIGINT NOT NULL,
    item_type_id BIGINT NOT NULL,
    quantity BIGINT NOT NULL,
    PRIMARY KEY (operation_id, ordinal),
    CONSTRAINT ck_locker_item_move_rows_ordinal CHECK (ordinal BETWEEN 0 AND 63)
);

CREATE FUNCTION locker_item_moves_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'locker item moves are immutable'; END $$;
CREATE TRIGGER tr_locker_item_moves_immutable
    BEFORE UPDATE OR DELETE ON locker_item_moves
    FOR EACH ROW EXECUTE FUNCTION locker_item_moves_are_immutable();
CREATE TRIGGER tr_locker_item_move_rows_immutable
    BEFORE UPDATE OR DELETE ON locker_item_move_rows
    FOR EACH ROW EXECUTE FUNCTION locker_item_moves_are_immutable();
