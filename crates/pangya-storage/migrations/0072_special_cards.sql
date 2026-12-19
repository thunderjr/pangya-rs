-- Special cards (issues #5/#90, client 0x00BD). Using one takes a card out of the Card Holic
-- inventory. Experience and Pang cards pay out at once; the rest start a timed effect. As in
-- SuperSS `channel::requestUseCardSpecial` (`GAME/channel.cpp:13181-13283`), one card per effect
-- type runs at a time: the same card again extends it, and another card with the same effect
-- replaces it.
CREATE TABLE special_card_effects (
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    effect INTEGER NOT NULL,
    card_type_id BIGINT NOT NULL,
    amount INTEGER NOT NULL,
    started_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (account_id, effect),
    CONSTRAINT ck_special_card_effects_effect CHECK (effect BETWEEN 0 AND 65535),
    CONSTRAINT ck_special_card_effects_amount CHECK (amount BETWEEN 0 AND 65535),
    CONSTRAINT ck_special_card_effects_type CHECK (card_type_id BETWEEN 0 AND 4294967295),
    CONSTRAINT ck_special_card_effects_window CHECK (expires_at > started_at)
);

-- One row per use, keyed by the operation id derived from the authenticated frame, so a replayed
-- frame returns the stored result instead of using a second card. The card row may be gone
-- afterwards, so its id is recorded without a foreign key, as `item_ledger` does.
CREATE TABLE special_card_uses (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    card_inventory_id BIGINT NOT NULL,
    card_type_id BIGINT NOT NULL,
    card_quantity_after BIGINT NOT NULL,
    effect INTEGER,
    amount INTEGER,
    started_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ,
    pang_after BIGINT NOT NULL,
    experience_after BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_special_card_uses_ids CHECK (
        card_inventory_id > 0 AND card_type_id BETWEEN 0 AND 4294967295
    ),
    CONSTRAINT ck_special_card_uses_quantity CHECK (card_quantity_after >= 0),
    CONSTRAINT ck_special_card_uses_timed CHECK (
        (effect IS NULL AND amount IS NULL AND started_at IS NULL AND expires_at IS NULL)
        OR (effect IS NOT NULL AND amount IS NOT NULL AND started_at IS NOT NULL
            AND expires_at > started_at)
    )
);
CREATE INDEX ix_special_card_uses_account_created
    ON special_card_uses (account_id, created_at, operation_id);
CREATE TRIGGER tr_special_card_uses_immutable
    BEFORE UPDATE OR DELETE ON special_card_uses
    FOR EACH ROW EXECUTE FUNCTION card_pack_operations_are_immutable();
