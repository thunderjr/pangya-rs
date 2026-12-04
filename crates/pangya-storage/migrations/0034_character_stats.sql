-- Durable character stat levels (issue #17, DPS-003).
--
-- The five columns are the per-character upgrade levels the retail character block carries as
-- `pcl[5]` (SuperSS-Dev `Projeto IOCP/TYPE/pangya_st.h:411`, power, control, accuracy, spin,
-- curve). The wire field is one byte, so 255 is the representable ceiling; the gameplay ceiling
-- is enforced by the server from the client's own Enchant.iff and Part.iff rows, which the
-- database cannot see.
ALTER TABLE characters
    ADD COLUMN stat_power SMALLINT NOT NULL DEFAULT 0,
    ADD COLUMN stat_control SMALLINT NOT NULL DEFAULT 0,
    ADD COLUMN stat_accuracy SMALLINT NOT NULL DEFAULT 0,
    ADD COLUMN stat_spin SMALLINT NOT NULL DEFAULT 0,
    ADD COLUMN stat_curve SMALLINT NOT NULL DEFAULT 0,
    ADD CONSTRAINT ck_characters_stats_wire_range CHECK (
        stat_power BETWEEN 0 AND 255
        AND stat_control BETWEEN 0 AND 255
        AND stat_accuracy BETWEEN 0 AND 255
        AND stat_spin BETWEEN 0 AND 255
        AND stat_curve BETWEEN 0 AND 255
    );

-- Durable idempotency ledger for client 0x0188 (upgrade) and 0x0189 (downgrade). The operation
-- key is derived from the authenticated transport and the exact encrypted frame; it is not a
-- wire field. A replay returns the stored result instead of charging or moving a level twice.
CREATE TABLE character_stat_operations (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    character_id BIGINT NOT NULL,
    direction TEXT NOT NULL,
    stat SMALLINT NOT NULL,
    expected_level SMALLINT NOT NULL,
    pang_cost BIGINT NOT NULL,
    result_pang_balance BIGINT NOT NULL,
    result_power SMALLINT NOT NULL,
    result_control SMALLINT NOT NULL,
    result_accuracy SMALLINT NOT NULL,
    result_spin SMALLINT NOT NULL,
    result_curve SMALLINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT fk_character_stat_operation_character FOREIGN KEY (account_id, character_id)
        REFERENCES characters(account_id, id),
    CONSTRAINT ck_character_stat_operation_direction CHECK (direction IN ('upgrade', 'downgrade')),
    CONSTRAINT ck_character_stat_operation_stat CHECK (stat BETWEEN 0 AND 4),
    CONSTRAINT ck_character_stat_operation_levels CHECK (
        expected_level BETWEEN 0 AND 255
        AND result_power BETWEEN 0 AND 255
        AND result_control BETWEEN 0 AND 255
        AND result_accuracy BETWEEN 0 AND 255
        AND result_spin BETWEEN 0 AND 255
        AND result_curve BETWEEN 0 AND 255
    ),
    CONSTRAINT ck_character_stat_operation_cost CHECK (
        pang_cost >= 0
        AND result_pang_balance >= 0
        AND (direction = 'upgrade' OR pang_cost = 0)
    )
);
CREATE INDEX ix_character_stat_operations_account_created
    ON character_stat_operations (account_id, created_at, operation_id);
CREATE FUNCTION character_stat_operations_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'character stat operation rows are immutable'; END $$;
CREATE TRIGGER tr_character_stat_operations_immutable
    BEFORE UPDATE OR DELETE ON character_stat_operations
    FOR EACH ROW EXECUTE FUNCTION character_stat_operations_are_immutable();
