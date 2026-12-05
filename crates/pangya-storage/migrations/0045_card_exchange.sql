-- Lolo card exchange (issue #5, client 0x0155): three owned cards and a Pang fee become one new
-- card, as SuperSS-Dev's `channel::requestLoloCardCompose` does (`GAME/channel.cpp:12847-13050`).
-- One row per exchange, keyed by the operation id derived from the authenticated frame, so a
-- replayed frame returns the stored result instead of exchanging twice. Inventory ids are kept
-- without foreign keys: the input rows are gone afterwards.
CREATE TABLE card_exchange_operations (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    input_type_ids BIGINT[] NOT NULL,
    input_inventory_ids BIGINT[] NOT NULL,
    pang_cost BIGINT NOT NULL,
    result_pang_balance BIGINT NOT NULL,
    result_type_id BIGINT NOT NULL,
    result_inventory_id BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_card_exchange_inputs CHECK (
        cardinality(input_type_ids) = 3 AND cardinality(input_inventory_ids) = 3
    ),
    CONSTRAINT ck_card_exchange_pang CHECK (pang_cost > 0 AND result_pang_balance >= 0),
    CONSTRAINT ck_card_exchange_result CHECK (
        result_type_id BETWEEN 0 AND 4294967295 AND result_inventory_id > 0
    )
);
CREATE INDEX ix_card_exchange_operations_account_created
    ON card_exchange_operations (account_id, created_at, operation_id);
CREATE TRIGGER tr_card_exchange_operations_immutable
    BEFORE UPDATE OR DELETE ON card_exchange_operations
    FOR EACH ROW EXECUTE FUNCTION card_pack_operations_are_immutable();
