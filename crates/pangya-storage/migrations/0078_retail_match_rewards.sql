-- The retail-v1 match reward: Pang and experience as SuperSS-Dev pays them
-- (`pangya_domain::retail_reward_v1`). It sits next to solo-v1 and stroke-two-v1 rather than
-- replacing them: a match keeps the formula it began under, so every old row stays valid.
--
-- A retail-v1 reward may legitimately be zero (level 70 earns no experience, a card whose first
-- hole was never holed earns none), so the table-wide reward check now only fixes the shape and
-- sign, and the per-formula trigger keeps solo-v1 and stroke-two-v1 as exact as before.

ALTER TABLE matches DROP CONSTRAINT ck_matches_reward_formula;
ALTER TABLE matches ADD CONSTRAINT ck_matches_reward_formula CHECK (
    (mode = 'solo_practice' AND reward_formula IN ('solo-v1', 'retail-v1')) OR
    (mode = 'stroke_two' AND reward_formula IN ('stroke-two-v1', 'retail-v1'))
);

ALTER TABLE currency_ledger DROP CONSTRAINT ck_currency_ledger_reason;
ALTER TABLE currency_ledger ADD CONSTRAINT ck_currency_ledger_reason
    CHECK (reason IN ('solo-v1', 'stroke-two-v1', 'retail-v1'));
ALTER TABLE progression_ledger DROP CONSTRAINT ck_progression_ledger_reason;
ALTER TABLE progression_ledger ADD CONSTRAINT ck_progression_ledger_reason
    CHECK (reason IN ('solo-v1', 'stroke-two-v1', 'retail-v1'));

ALTER TABLE match_players DROP CONSTRAINT ck_match_players_rewards;
ALTER TABLE match_players ADD CONSTRAINT ck_match_players_rewards CHECK (
    (strokes IS NULL AND score IS NULL AND place IS NULL AND completion IS NULL
        AND pang_reward IS NULL AND experience_reward IS NULL
        AND pang_balance_after IS NULL AND experience_balance_after IS NULL)
    OR
    (strokes IS NOT NULL AND place IS NOT NULL AND completion IS NOT NULL
        AND pang_reward IS NOT NULL AND experience_reward IS NOT NULL
        AND pang_balance_after IS NOT NULL AND experience_balance_after IS NOT NULL
        AND pang_balance_after >= 0 AND experience_balance_after >= 0
        AND (
            (completion IN ('holed', 'stroke_cap') AND strokes > 0 AND score IS NOT NULL
                AND pang_reward >= 0 AND experience_reward >= 0 AND NOT quit)
            OR
            (completion = 'winner_by_forfeit' AND score IS NULL
                AND pang_reward >= 0 AND experience_reward >= 0 AND NOT quit)
            OR
            (completion IN ('give_up', 'disconnect', 'turn_timeout', 'game_timeout')
                AND score IS NULL AND pang_reward = 0 AND experience_reward = 0 AND quit)
            OR
            (completion IN ('give_up', 'disconnect', 'turn_timeout') AND strokes > 0
                AND score IS NOT NULL AND pang_reward = 0 AND experience_reward = 0 AND quit)
        ))
);

-- The function bodies are copied from 0074 (settlement) and 0040 (ledger); each only gains the
-- retail-v1 branches.
CREATE OR REPLACE FUNCTION validate_match_player_settlement() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    parent_mode TEXT;
    parent_formula TEXT;
    parent_result_key UUID;
BEGIN
    SELECT mode, reward_formula, result_commit_key
    INTO parent_mode, parent_formula, parent_result_key
    FROM matches WHERE id = NEW.match_id;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'match player parent authority is invalid';
    END IF;

    IF parent_mode = 'solo_practice' AND parent_formula = 'solo-v1' THEN
        IF NEW.participant_order IS DISTINCT FROM 0
            OR NEW.player_result_key IS DISTINCT FROM parent_result_key
            OR (
                (NEW.strokes IS NULL AND NEW.score IS NULL AND NEW.place IS NULL
                    AND NEW.completion IS NULL AND NEW.pang_reward IS NULL
                    AND NEW.experience_reward IS NULL AND NEW.pang_balance_after IS NULL
                    AND NEW.experience_balance_after IS NULL)
                OR
                (NEW.strokes > 0 AND NEW.score IS NOT NULL
                    AND NEW.place IS NOT DISTINCT FROM 1
                    AND NEW.completion IS NOT DISTINCT FROM 'holed'
                    AND NOT NEW.quit AND NEW.pang_reward > 0
                    AND NEW.experience_reward > 0
                    AND NEW.pang_balance_after IS NOT NULL
                    AND NEW.experience_balance_after IS NOT NULL)
            ) IS NOT TRUE
        THEN
            RAISE EXCEPTION 'solo match player settlement is invalid';
        END IF;
    ELSIF parent_mode = 'stroke_two' AND parent_formula = 'stroke-two-v1' THEN
        IF NEW.participant_order NOT BETWEEN 0 AND 3
            OR NEW.player_result_key IS NULL
            OR NEW.player_result_key IS NOT DISTINCT FROM parent_result_key
            OR (
                (NEW.strokes IS NULL AND NEW.score IS NULL AND NEW.place IS NULL
                    AND NEW.completion IS NULL AND NEW.pang_reward IS NULL
                    AND NEW.experience_reward IS NULL AND NEW.pang_balance_after IS NULL
                    AND NEW.experience_balance_after IS NULL)
                OR
                (NEW.place BETWEEN 1 AND 4 AND NEW.completion IS NOT NULL
                    AND NEW.pang_balance_after IS NOT NULL
                    AND NEW.experience_balance_after IS NOT NULL
                    AND (
                        (NEW.completion IN ('holed', 'stroke_cap') AND NEW.strokes > 0
                            AND NEW.score IS NOT NULL AND NOT NEW.quit
                            AND NEW.pang_reward > 0 AND NEW.experience_reward > 0)
                        OR
                        (NEW.completion = 'winner_by_forfeit'
                            AND NEW.strokes IS NOT NULL AND NEW.score IS NULL AND NOT NEW.quit
                            AND NEW.pang_reward = 10 AND NEW.experience_reward = 5)
                        OR
                        (NEW.completion IN (
                                'give_up', 'disconnect', 'turn_timeout', 'game_timeout'
                            )
                            AND NEW.strokes IS NOT NULL AND NEW.score IS NULL AND NEW.quit
                            AND NEW.pang_reward = 0 AND NEW.experience_reward = 0)
                        OR
                        (NEW.completion IN ('give_up', 'disconnect', 'turn_timeout')
                            AND NEW.strokes > 0 AND NEW.score IS NOT NULL AND NEW.quit
                            AND NEW.pang_reward = 0 AND NEW.experience_reward = 0)
                    ))
            ) IS NOT TRUE
        THEN
            RAISE EXCEPTION 'stroke match player settlement is invalid';
        END IF;
    ELSIF parent_mode = 'solo_practice' AND parent_formula = 'retail-v1' THEN
        IF NEW.participant_order IS DISTINCT FROM 0
            OR NEW.player_result_key IS DISTINCT FROM parent_result_key
            OR (
                (NEW.strokes IS NULL AND NEW.score IS NULL AND NEW.place IS NULL
                    AND NEW.completion IS NULL AND NEW.pang_reward IS NULL
                    AND NEW.experience_reward IS NULL AND NEW.pang_balance_after IS NULL
                    AND NEW.experience_balance_after IS NULL)
                OR
                (NEW.strokes > 0 AND NEW.score IS NOT NULL
                    AND NEW.place IS NOT DISTINCT FROM 1
                    AND NEW.completion IS NOT DISTINCT FROM 'holed'
                    AND NOT NEW.quit AND NEW.pang_reward >= 0
                    AND NEW.experience_reward >= 0
                    AND NEW.pang_balance_after IS NOT NULL
                    AND NEW.experience_balance_after IS NOT NULL)
            ) IS NOT TRUE
        THEN
            RAISE EXCEPTION 'solo match player settlement is invalid';
        END IF;
    ELSIF parent_mode = 'stroke_two' AND parent_formula = 'retail-v1' THEN
        IF NEW.participant_order NOT BETWEEN 0 AND 3
            OR NEW.player_result_key IS NULL
            OR NEW.player_result_key IS NOT DISTINCT FROM parent_result_key
            OR (
                (NEW.strokes IS NULL AND NEW.score IS NULL AND NEW.place IS NULL
                    AND NEW.completion IS NULL AND NEW.pang_reward IS NULL
                    AND NEW.experience_reward IS NULL AND NEW.pang_balance_after IS NULL
                    AND NEW.experience_balance_after IS NULL)
                OR
                (NEW.place BETWEEN 1 AND 4 AND NEW.completion IS NOT NULL
                    AND NEW.pang_balance_after IS NOT NULL
                    AND NEW.experience_balance_after IS NOT NULL
                    AND (
                        (NEW.completion IN ('holed', 'stroke_cap') AND NEW.strokes > 0
                            AND NEW.score IS NOT NULL AND NOT NEW.quit
                            AND NEW.pang_reward >= 0 AND NEW.experience_reward >= 0)
                        OR
                        (NEW.completion = 'winner_by_forfeit'
                            AND NEW.strokes IS NOT NULL AND NEW.score IS NULL AND NOT NEW.quit
                            AND NEW.pang_reward >= 0 AND NEW.experience_reward >= 0)
                        OR
                        (NEW.completion IN (
                                'give_up', 'disconnect', 'turn_timeout', 'game_timeout'
                            )
                            AND NEW.strokes IS NOT NULL AND NEW.score IS NULL AND NEW.quit
                            AND NEW.pang_reward = 0 AND NEW.experience_reward = 0)
                        OR
                        (NEW.completion IN ('give_up', 'disconnect', 'turn_timeout')
                            AND NEW.strokes > 0 AND NEW.score IS NOT NULL AND NEW.quit
                            AND NEW.pang_reward = 0 AND NEW.experience_reward = 0)
                    ))
            ) IS NOT TRUE
        THEN
            RAISE EXCEPTION 'stroke match player settlement is invalid';
        END IF;
    ELSE
        RAISE EXCEPTION 'match player parent mode/formula is invalid';
    END IF;
    RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION validate_match_ledger_authority() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    parent_mode TEXT;
    parent_formula TEXT;
    parent_result_key UUID;
    player_order SMALLINT;
    player_key UUID;
BEGIN
    SELECT m.mode, m.reward_formula, m.result_commit_key,
           mp.participant_order, mp.player_result_key
    INTO parent_mode, parent_formula, parent_result_key, player_order, player_key
    FROM matches m
    JOIN match_players mp ON mp.match_id = m.id
    WHERE m.id = NEW.match_id
      AND mp.account_id = NEW.account_id
      AND mp.player_result_key = NEW.idempotency_key;
    IF NOT FOUND
        OR player_key IS NULL
        OR player_key IS DISTINCT FROM NEW.idempotency_key
        OR (
            (parent_mode = 'solo_practice' AND parent_formula = 'solo-v1'
                AND NEW.reason = 'solo-v1' AND player_order = 0
                AND player_key IS NOT DISTINCT FROM parent_result_key)
            OR
            (parent_mode = 'stroke_two' AND parent_formula = 'stroke-two-v1'
                AND NEW.reason = 'stroke-two-v1' AND player_order BETWEEN 0 AND 3
                AND player_key IS DISTINCT FROM parent_result_key)
            OR
            (parent_mode = 'solo_practice' AND parent_formula = 'retail-v1'
                AND NEW.reason = 'retail-v1' AND player_order = 0
                AND player_key IS NOT DISTINCT FROM parent_result_key)
            OR
            (parent_mode = 'stroke_two' AND parent_formula = 'retail-v1'
                AND NEW.reason = 'retail-v1' AND player_order BETWEEN 0 AND 3
                AND player_key IS DISTINCT FROM parent_result_key)
        ) IS NOT TRUE
    THEN
        RAISE EXCEPTION 'match ledger authority is invalid';
    END IF;
    RETURN NEW;
END
$$;

-- A retail-v1 stroke match keeps course records like a stroke-two-v1 one. The course-record
-- function is patched in place rather than restated, so the version already installed (whichever
-- migration last wrote it) keeps everything else it checks.
DO $$
DECLARE
    definition TEXT;
    before TEXT := 'OR authoritative_formula IS DISTINCT FROM ''stroke-two-v1''';
    after TEXT := 'OR authoritative_formula NOT IN (''stroke-two-v1'', ''retail-v1'')';
BEGIN
    definition := pg_get_functiondef('validate_course_record_authority()'::regprocedure);
    IF position(before IN definition) = 0 THEN
        RAISE EXCEPTION 'course record authority does not have the expected formula check';
    END IF;
    EXECUTE replace(definition, before, after);
END
$$;

-- How each retail-v1 player's reward was reached, written once at settlement. `pang_clamped`
-- is the Pang the server's bounds removed from the client's shot-sync figures; `pang`,
-- `bonus_pang` and `experience` are the formula's result and `paid_*` what was credited (zero
-- for a quit).
CREATE TABLE match_player_rewards (
    match_id UUID NOT NULL,
    account_id BIGINT NOT NULL,
    player_result_key UUID NOT NULL,
    formula TEXT NOT NULL,
    reward_mode TEXT NOT NULL,
    star_num SMALLINT NOT NULL,
    course_pang_rate REAL NOT NULL,
    clear_bonus INTEGER NOT NULL,
    hole_count SMALLINT NOT NULL,
    players SMALLINT NOT NULL,
    place SMALLINT NOT NULL,
    holes_reached SMALLINT NOT NULL,
    level SMALLINT NOT NULL,
    client_pang BIGINT NOT NULL,
    client_bonus_pang BIGINT NOT NULL,
    cleared BOOLEAN NOT NULL,
    shuffle BOOLEAN NOT NULL,
    experience_rate INTEGER NOT NULL,
    pang_rate INTEGER NOT NULL,
    pang_clamped BIGINT NOT NULL,
    pang BIGINT NOT NULL,
    bonus_pang BIGINT NOT NULL,
    experience BIGINT NOT NULL,
    paid_pang BIGINT NOT NULL,
    paid_experience BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (match_id, account_id),
    CONSTRAINT fk_match_player_rewards_player FOREIGN KEY (match_id, account_id, player_result_key)
        REFERENCES match_players(match_id, account_id, player_result_key),
    CONSTRAINT ck_match_player_rewards_formula CHECK (formula = 'retail-v1'),
    CONSTRAINT ck_match_player_rewards_mode CHECK (reward_mode IN (
        'versus', 'practice', 'hole_repeat', 'tourney', 'grand_prix', 'grand_prix_rookie'
    )),
    CONSTRAINT ck_match_player_rewards_inputs CHECK (
        star_num BETWEEN 0 AND 15 AND clear_bonus >= 0
        AND hole_count BETWEEN 1 AND 18 AND players BETWEEN 1 AND 4
        AND place BETWEEN 0 AND 3 AND holes_reached BETWEEN 0 AND 18 AND level BETWEEN 0 AND 70
        AND client_pang >= 0 AND client_bonus_pang >= 0
        AND experience_rate >= 0 AND pang_rate >= 0 AND pang_clamped >= 0
    ),
    CONSTRAINT ck_match_player_rewards_amounts CHECK (
        pang >= 0 AND bonus_pang >= 0 AND experience >= 0
        AND paid_pang >= 0 AND paid_experience >= 0
    )
);
CREATE INDEX ix_match_player_rewards_clamped ON match_player_rewards (created_at)
    WHERE pang_clamped > 0;
CREATE FUNCTION match_player_rewards_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'match player reward rows are immutable'; END $$;
CREATE TRIGGER tr_match_player_rewards_immutable
    BEFORE UPDATE OR DELETE ON match_player_rewards
    FOR EACH ROW EXECUTE FUNCTION match_player_rewards_are_immutable();
