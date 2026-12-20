-- Caddie progression (issues #19/#90).
--
-- A caddie wears one timed part (`CaddieItem.iff`): buying one for a caddie the player owns puts
-- it on that caddie for the days bought, or adds them when it already wears the same part, as
-- SuperSS `item_manager::addItem` does for `CAD_ITEM` (`GAME/item_manager.cpp:1044-1098`,
-- `:2312-2380`).
ALTER TABLE caddie_employment
    ADD COLUMN parts_type_id BIGINT,
    ADD COLUMN parts_until TIMESTAMPTZ,
    ADD CONSTRAINT ck_caddie_employment_parts CHECK (
        (parts_type_id IS NULL) = (parts_until IS NULL)
        AND (parts_type_id IS NULL OR parts_type_id BETWEEN 1 AND 4294967295)
    );

-- One row per caddie part purchase, keyed by the operation id derived from the authenticated
-- frame, so a replayed frame returns the stored result.
CREATE TABLE caddie_part_purchases (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    caddie_inventory_id BIGINT NOT NULL,
    parts_type_id BIGINT NOT NULL,
    days INTEGER NOT NULL,
    currency TEXT NOT NULL,
    cost BIGINT NOT NULL,
    parts_until TIMESTAMPTZ NOT NULL,
    pang_after BIGINT NOT NULL,
    points_after BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_caddie_part_purchases_values CHECK (
        caddie_inventory_id > 0 AND parts_type_id BETWEEN 1 AND 4294967295 AND days > 0
        AND currency IN ('pang', 'cookie') AND cost > 0
        AND pang_after >= 0 AND points_after >= 0
    )
);
CREATE INDEX ix_caddie_part_purchases_account
    ON caddie_part_purchases (account_id, created_at, operation_id);

-- Caddie experience: the equipped caddie earns the experience its player's match paid, once per
-- match (`SESSION/player.cpp:210-251`, called from every mode but practice).
CREATE TABLE caddie_experience_grants (
    match_id UUID NOT NULL,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    caddie_inventory_id BIGINT NOT NULL,
    experience BIGINT NOT NULL,
    level_after SMALLINT NOT NULL,
    experience_after BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (match_id, account_id),
    CONSTRAINT ck_caddie_experience_grants_values CHECK (
        experience >= 0 AND level_after BETWEEN 0 AND 255 AND experience_after >= 0
    )
);

CREATE FUNCTION caddie_progression_rows_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'caddie progression rows are immutable'; END $$;
CREATE TRIGGER tr_caddie_part_purchases_immutable
    BEFORE UPDATE OR DELETE ON caddie_part_purchases
    FOR EACH ROW EXECUTE FUNCTION caddie_progression_rows_are_immutable();
CREATE TRIGGER tr_caddie_experience_grants_immutable
    BEFORE UPDATE OR DELETE ON caddie_experience_grants
    FOR EACH ROW EXECUTE FUNCTION caddie_progression_rows_are_immutable();
