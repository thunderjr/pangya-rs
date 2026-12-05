-- Character card slots (issue #5, client 0x018A/0x018B/0x018C). Slots 1-4 hold character cards,
-- 5-8 caddie cards, 9-12 NPC cards, as SuperSS-Dev's `pangya_card_equip` pivots them into
-- `CharacterInfo` (`USP_CHAR_EQUIP_LOAD_S4`; `Projeto IOCP/TYPE/pangya_st.h:390-416`). An
-- equipped card leaves the card inventory; removing it returns a new card row.
CREATE TABLE character_card_slots (
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    character_id BIGINT NOT NULL,
    slot SMALLINT NOT NULL,
    card_type_id BIGINT NOT NULL,
    equipped_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (character_id, slot),
    CONSTRAINT fk_character_card_slots_owner FOREIGN KEY (account_id, character_id)
        REFERENCES characters(account_id, id) ON DELETE CASCADE,
    CONSTRAINT ck_character_card_slots_slot CHECK (slot BETWEEN 1 AND 12),
    CONSTRAINT ck_character_card_slots_type CHECK (card_type_id BETWEEN 0 AND 4294967295)
);
CREATE INDEX ix_character_card_slots_account ON character_card_slots (account_id);

-- One row per slot change, keyed by the operation id derived from the authenticated frame, so a
-- replayed frame returns the stored result instead of changing the slot twice.
CREATE TABLE card_slot_operations (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    command TEXT NOT NULL,
    character_id BIGINT NOT NULL,
    slot SMALLINT NOT NULL,
    card_type_id BIGINT NOT NULL,
    card_inventory_id BIGINT NOT NULL,
    card_quantity_after BIGINT NOT NULL,
    tool_inventory_id BIGINT,
    tool_type_id BIGINT,
    tool_quantity_after BIGINT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_card_slot_operation_command CHECK (command IN ('equip', 'remove')),
    CONSTRAINT ck_card_slot_operation_slot CHECK (slot BETWEEN 1 AND 12),
    CONSTRAINT ck_card_slot_operation_shape CHECK (
        (command = 'equip' AND card_quantity_after = 0)
        OR (command = 'remove' AND card_quantity_after = 1 AND tool_inventory_id IS NOT NULL)
    ),
    CONSTRAINT ck_card_slot_operation_tool CHECK (
        (tool_inventory_id IS NULL AND tool_type_id IS NULL AND tool_quantity_after IS NULL)
        OR (tool_inventory_id IS NOT NULL AND tool_type_id IS NOT NULL
            AND tool_quantity_after >= 0)
    )
);
CREATE TRIGGER tr_card_slot_operations_immutable
    BEFORE UPDATE OR DELETE ON card_slot_operations
    FOR EACH ROW EXECUTE FUNCTION card_pack_operations_are_immutable();
