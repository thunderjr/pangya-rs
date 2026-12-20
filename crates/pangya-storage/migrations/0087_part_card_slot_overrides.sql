-- Per-part card slot overrides for the client's Part.iff.
--
-- A worn part can open character, caddie and NPC card slots (SuperSS-Dev `IFF::Part`
-- `character_slot`, `flag_caddie_card_slot`, `npc_slot`, `Projeto IOCP/TYPE/data_iff.h:364-366`).
-- The counts live in the client's own table, so an override here only reaches players once the
-- shop document is published: `scripts/author-client-iff.py` writes them from the document's
-- `card_slots` array, and the server reads the authored table back. Parts the table omits keep
-- their retail counts; deleting a row is how an override is cleared.
CREATE TABLE part_card_slot_overrides (
    item_type_id BIGINT PRIMARY KEY,
    character_slots SMALLINT NOT NULL,
    caddie_slots SMALLINT NOT NULL,
    npc_slots SMALLINT NOT NULL,
    updated_by BIGINT REFERENCES accounts(id),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- A Part.iff type id: group 2 in the top six bits.
    CONSTRAINT ck_part_card_slot_type CHECK (
        item_type_id BETWEEN 0 AND 4294967295 AND item_type_id / 67108864 = 2
    ),
    -- The authoring script refuses anything outside 0-4.
    CONSTRAINT ck_part_card_slot_counts CHECK (
        character_slots BETWEEN 0 AND 4
        AND caddie_slots BETWEEN 0 AND 4
        AND npc_slots BETWEEN 0 AND 4
    )
);

-- The publish history records the overlay revision a document was rendered at, so a slot edit
-- moves it like any other shop overlay edit.
CREATE TRIGGER tr_part_card_slot_overlay_revision
    AFTER INSERT OR UPDATE OR DELETE ON part_card_slot_overrides
    FOR EACH STATEMENT EXECUTE FUNCTION bump_shop_overlay_revision();
