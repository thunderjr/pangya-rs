-- Durable inventory removals requested by the client (issue #26): discarding consumables
-- (client 0x0064) and deleting rental parts (client 0x00E7).
--
-- The operation key is derived from the authenticated transport and the exact encrypted frame;
-- it is not a wire field. A replay returns the stored result instead of removing twice. The
-- row removed may be gone afterwards, so the ledger records the inventory id without a foreign
-- key, as `item_ledger` does.
CREATE TABLE inventory_removal_operations (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    command TEXT NOT NULL,
    inventory_item_id BIGINT NOT NULL,
    item_type_id BIGINT NOT NULL,
    quantity BIGINT NOT NULL,
    quantity_after BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_inventory_removal_command CHECK (command IN ('discard', 'delete_rental')),
    CONSTRAINT ck_inventory_removal_ids CHECK (
        inventory_item_id > 0 AND item_type_id BETWEEN 0 AND 4294967295
    ),
    CONSTRAINT ck_inventory_removal_quantities CHECK (
        quantity > 0 AND quantity_after >= 0
        AND (command = 'discard' OR (quantity = 1 AND quantity_after = 0))
    )
);
CREATE INDEX ix_inventory_removal_operations_account_created
    ON inventory_removal_operations (account_id, created_at, operation_id);
CREATE FUNCTION inventory_removal_operations_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'inventory removal operation rows are immutable'; END $$;
CREATE TRIGGER tr_inventory_removal_operations_immutable
    BEFORE UPDATE OR DELETE ON inventory_removal_operations
    FOR EACH ROW EXECUTE FUNCTION inventory_removal_operations_are_immutable();

-- A login-bonus claim records the stack its reward landed in, but the claim is history, not
-- ownership: the player may use up or discard that stack afterwards. The original foreign key
-- made the last unit of any login-bonus consumable impossible to remove. The id is kept as a
-- historical reference; the claim's own unique key remains the idempotency fence.
ALTER TABLE login_bonus_claims DROP CONSTRAINT fk_login_bonus_inventory;
