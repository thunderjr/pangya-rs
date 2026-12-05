-- Rings: `AuxPart.iff` items become ownable, and a character's five aux slots become durable.
--
-- The U.S. 852 character block has carried five aux-part type ids since M3 (SuperSS-Dev
-- `Projeto IOCP/TYPE/pangya_st.h:409`, `int auxparts[5]; // aqui fica anel`), and the server has
-- answered them with zeros. A ring the player puts on is therefore forgotten at once, and the
-- ring effect relays (`0x015D`, `0x0181`) have nothing to validate against.

-- 1. Owned rings land in `inventory_items` as class `aux_part`. Unique, like every non-consumable
--    family: SuperSS refuses to add a second copy unless the row can overlap
--    (`Game Server/GAME/item_manager.cpp:2841-2852`), and none of the U.S. rings are sold that way.
ALTER TABLE inventory_items
    DROP CONSTRAINT ck_inventory_class;

ALTER TABLE inventory_items
    ADD CONSTRAINT ck_inventory_class CHECK (
        inventory_class IN (
            'legacy', 'club_set', 'ball', 'consumable', 'character_part',
            'caddie', 'caddie_item', 'mascot', 'card',
            'furniture', 'skin', 'hair_style', 'set_item', 'aux_part'
        )
    );

ALTER TABLE inventory_items
    DROP CONSTRAINT ck_inventory_m7_shape;

ALTER TABLE inventory_items
    ADD CONSTRAINT ck_inventory_m7_shape CHECK (
        inventory_class = 'legacy'
        OR (inventory_class = 'consumable' AND durability IS NULL)
        OR (inventory_class IN (
                'club_set', 'ball', 'character_part',
                'caddie', 'caddie_item', 'mascot', 'card',
                'furniture', 'skin', 'hair_style', 'set_item', 'aux_part'
            )
            AND quantity = 1
            AND (durability IS NULL OR durability <= 4294967295))
    );

-- 2. The five aux slots, per character. Unlike the 24 part slots the block carries no owned-row
--    id for these, only type ids, so ownership is checked by type at write time
--    (`player::checkCharacterEquipedAuxPart`, `Game Server/SESSION/player.cpp:770-790`, looks
--    the ring up with `findWarehouseItemByTypeid`). An empty slot is an absent row.
CREATE TABLE character_aux_part_slots (
    account_id BIGINT NOT NULL,
    character_id BIGINT NOT NULL,
    slot_index SMALLINT NOT NULL,
    item_type_id BIGINT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),

    CONSTRAINT pk_character_aux_part_slots PRIMARY KEY (account_id, character_id, slot_index),
    CONSTRAINT ck_character_aux_part_slots_index CHECK (slot_index BETWEEN 0 AND 4),
    CONSTRAINT ck_character_aux_part_slots_type
        CHECK (item_type_id BETWEEN 1 AND 4294967295),
    CONSTRAINT fk_character_aux_part_slots_character
        FOREIGN KEY (account_id, character_id)
        REFERENCES characters (account_id, id) ON DELETE CASCADE
);
