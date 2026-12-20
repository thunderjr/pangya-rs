-- Grand Prix trophies (issue #16). SuperSS-Dev gives the field's first three finishers their
-- rank's trophy (`GrandPrix::sendTrofel`, `Game Server/GAME/grand_prix.cpp:1623-1716`, the
-- `GrandPrixRankReward.iff` trophy_typeid) and keeps Grand Prix trophies apart from the
-- inventory, one row per kind with a count (`GAME/item_manager.cpp:2009-2052`). The client lists
-- them at login (`0x025D`) and in a player's profile (`0x0257`).
CREATE TABLE grand_prix_trophies (
    id BIGSERIAL PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    trophy_type_id BIGINT NOT NULL,
    quantity INTEGER NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT uq_grand_prix_trophies_kind UNIQUE (account_id, trophy_type_id),
    CONSTRAINT ck_grand_prix_trophies_type CHECK (trophy_type_id > 0 AND trophy_type_id <= 4294967295),
    CONSTRAINT ck_grand_prix_trophies_quantity CHECK (quantity > 0)
);

-- The trophy a finish won, so an operator can see which finish earned which trophy.
ALTER TABLE grand_prix_finishes ADD COLUMN trophy_type_id BIGINT;
