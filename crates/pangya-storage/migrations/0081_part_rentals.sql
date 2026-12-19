-- Part rentals (issue #26). A rentable part (`Part.iff` `valor_rental`) can be rented from the
-- shop for seven days and the rental extended by another seven from the moment of extending,
-- each for that price, as SuperSS-Dev does (`GAME/item_manager.cpp:259-266`,
-- `GAME/channel.cpp:6678-6773`). The rented row is an ordinary `character_part` inventory row
-- whose `expires_at` ends the rental. One row per rent or extend, keyed by the operation id
-- derived from the authenticated frame, so a replayed frame returns the stored result.
CREATE TABLE rental_operations (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    command TEXT NOT NULL,
    inventory_id BIGINT NOT NULL,
    item_type_id BIGINT NOT NULL,
    pang_cost BIGINT NOT NULL,
    pang_after BIGINT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_rental_operations_command CHECK (command IN ('rent', 'extend')),
    CONSTRAINT ck_rental_operations_ids CHECK (
        inventory_id > 0 AND item_type_id BETWEEN 1 AND 4294967295
    ),
    CONSTRAINT ck_rental_operations_pang CHECK (pang_cost > 0 AND pang_after >= 0)
);
CREATE INDEX ix_rental_operations_account_created
    ON rental_operations (account_id, created_at, operation_id);
CREATE FUNCTION rental_operations_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'rental operation rows are immutable'; END $$;
CREATE TRIGGER tr_rental_operations_immutable
    BEFORE UPDATE OR DELETE ON rental_operations
    FOR EACH ROW EXECUTE FUNCTION rental_operations_are_immutable();
