-- Card bonuses at match settlement (issues #5/#90). SuperSS raises a player's Pang and EXP rates
-- by an NPC card on the equipped character and by a running Pang %/EXP % special card
-- (`GAME/game.cpp:2003-2024`), and pays the Pang part as the result's bonus Pang
-- (`Game::requestCalculePang`, `:1251-1265`). One row per settled match and player, written once,
-- so a replayed settlement reports the bonus already paid instead of paying it twice.
CREATE TABLE match_card_bonuses (
    match_id UUID NOT NULL,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    pang_bonus BIGINT NOT NULL,
    experience_bonus BIGINT NOT NULL,
    pang_after BIGINT NOT NULL,
    experience_after BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (match_id, account_id),
    CONSTRAINT fk_match_card_bonuses_player FOREIGN KEY (match_id, account_id)
        REFERENCES match_players(match_id, account_id),
    CONSTRAINT ck_match_card_bonuses_amounts CHECK (
        pang_bonus >= 0 AND experience_bonus >= 0 AND (pang_bonus > 0 OR experience_bonus > 0)
    ),
    CONSTRAINT ck_match_card_bonuses_balances CHECK (pang_after >= 0 AND experience_after >= 0)
);
CREATE FUNCTION match_card_bonuses_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'match card bonus rows are immutable'; END $$;
CREATE TRIGGER tr_match_card_bonuses_immutable
    BEFORE UPDATE OR DELETE ON match_card_bonuses
    FOR EACH ROW EXECUTE FUNCTION match_card_bonuses_are_immutable();
