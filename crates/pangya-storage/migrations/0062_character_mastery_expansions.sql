-- Character mastery slot unlocks (issue #17, client 0x0187). Each unlock raises a character's
-- mastery by one and hands in the `CharacterMastery.iff` step's items (SuperSS-Dev
-- `channel::requestCharacterMasteryExpand`, `Game Server/GAME/channel.cpp:7526-7697`). One row per
-- unlock, keyed by its retail operation id, so a replayed frame returns the stored result.
CREATE TABLE character_mastery_expansions (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    character_id BIGINT NOT NULL,
    mastery_after INTEGER NOT NULL,
    consumed_item_ids BIGINT[] NOT NULL,
    consumed_type_ids BIGINT[] NOT NULL,
    quantities_before BIGINT[] NOT NULL,
    quantities_after BIGINT[] NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_character_mastery_expansions CHECK (
        mastery_after > 0
        AND cardinality(consumed_item_ids) = cardinality(consumed_type_ids)
        AND cardinality(consumed_type_ids) = cardinality(quantities_before)
        AND cardinality(quantities_before) = cardinality(quantities_after)
    )
);
CREATE INDEX ix_character_mastery_expansions_account
    ON character_mastery_expansions (account_id, created_at);
