-- Stroke play for two to four players (issue #24).
--
-- Widens roster order to 0..3 and place to 1..4 everywhere the stroke_two authority checks them.
-- Mode and reward formula keep their names: the per-player reward formula is unchanged, and
-- renaming them would orphan every committed row and course record.
--
-- The function bodies are copied from 0006, 0007 and 0025; only the order/place bounds change,
-- except validate_stroke_forfeit_pair, which is rewritten for N players:
--   * a settled match has every row settled, with places exactly 1..N;
--   * at most one winner_by_forfeit, at place 1, and then every other player forfeited directly;
--   * without one, at least one player finished and every direct forfeit ranks below all of them.
-- For two players this accepts what 0007 accepted, plus a direct forfeit after the opponent
-- already holed (place 2 behind a finisher), which the game now settles instead of stranding.

ALTER TABLE match_players DROP CONSTRAINT ck_match_players_order;
ALTER TABLE match_players ADD CONSTRAINT ck_match_players_order
    CHECK (participant_order BETWEEN 0 AND 3);
ALTER TABLE match_players DROP CONSTRAINT ck_match_players_place;
ALTER TABLE match_players ADD CONSTRAINT ck_match_players_place
    CHECK (place IS NULL OR place BETWEEN 1 AND 4);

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
        ) IS NOT TRUE
    THEN
        RAISE EXCEPTION 'match ledger authority is invalid';
    END IF;
    RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION validate_stroke_forfeit_pair() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    parent_mode TEXT;
    player_count BIGINT;
    settled_count BIGINT;
    distinct_place_count BIGINT;
    highest_place SMALLINT;
    winner_count BIGINT;
    winner_first_count BIGINT;
    direct_forfeit_count BIGINT;
    finisher_count BIGINT;
    worst_finisher_place SMALLINT;
    best_direct_forfeit_place SMALLINT;
BEGIN
    SELECT mode INTO parent_mode FROM matches WHERE id = NEW.match_id;
    IF parent_mode IS DISTINCT FROM 'stroke_two' THEN
        RETURN NEW;
    END IF;

    SELECT
        count(*),
        count(*) FILTER (WHERE completion IS NOT NULL),
        count(DISTINCT place),
        max(place),
        count(*) FILTER (WHERE completion = 'winner_by_forfeit'),
        count(*) FILTER (WHERE completion = 'winner_by_forfeit' AND place = 1),
        count(*) FILTER (WHERE completion IN ('give_up', 'disconnect', 'turn_timeout')),
        count(*) FILTER (
            WHERE completion IS NOT NULL
              AND completion NOT IN ('winner_by_forfeit', 'give_up', 'disconnect', 'turn_timeout')
        ),
        max(place) FILTER (
            WHERE completion IS NOT NULL
              AND completion NOT IN ('winner_by_forfeit', 'give_up', 'disconnect', 'turn_timeout')
        ),
        min(place) FILTER (WHERE completion IN ('give_up', 'disconnect', 'turn_timeout'))
    INTO player_count, settled_count, distinct_place_count, highest_place,
         winner_count, winner_first_count, direct_forfeit_count, finisher_count,
         worst_finisher_place, best_direct_forfeit_place
    FROM match_players
    WHERE match_id = NEW.match_id;

    IF settled_count = 0 THEN
        RETURN NEW;
    END IF;
    IF player_count NOT BETWEEN 2 AND 4
        OR settled_count <> player_count
        OR distinct_place_count <> player_count
        OR highest_place <> player_count
        OR winner_count > 1
        OR (
            winner_count = 1
            AND (winner_first_count <> 1 OR direct_forfeit_count <> player_count - 1)
        )
        OR (
            winner_count = 0
            AND (
                finisher_count = 0
                OR best_direct_forfeit_place <= worst_finisher_place
            )
        )
    THEN
        RAISE EXCEPTION 'stroke winner-by-forfeit pairing is invalid';
    END IF;
    RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION validate_course_record_authority() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    authoritative_match_id UUID;
    authoritative_account_id BIGINT;
    authoritative_player_key UUID;
    authoritative_mode TEXT;
    authoritative_formula TEXT;
    authoritative_course_id BIGINT;
    authoritative_holes SMALLINT;
    authoritative_status TEXT;
    authoritative_par SMALLINT;
    authoritative_completion TEXT;
    authoritative_strokes SMALLINT;
    authoritative_score SMALLINT;
    authoritative_place SMALLINT;
BEGIN
    SELECT m.id, mp.account_id, mp.player_result_key, m.mode, m.reward_formula,
           m.course_id, m.hole, m.status, m.par, mp.completion, mp.strokes, mp.score, mp.place
    INTO authoritative_match_id, authoritative_account_id, authoritative_player_key,
         authoritative_mode, authoritative_formula, authoritative_course_id,
         authoritative_holes, authoritative_status, authoritative_par,
         authoritative_completion, authoritative_strokes, authoritative_score,
         authoritative_place
    FROM matches m
    JOIN match_players mp ON mp.match_id = m.id
    WHERE m.id = NEW.best_match_id
      AND mp.player_result_key = NEW.best_player_result_key;
    IF NOT FOUND
        OR authoritative_match_id IS NULL
        OR authoritative_match_id IS DISTINCT FROM NEW.best_match_id
        OR authoritative_account_id IS NULL
        OR authoritative_account_id IS DISTINCT FROM NEW.account_id
        OR authoritative_player_key IS NULL
        OR authoritative_player_key IS DISTINCT FROM NEW.best_player_result_key
        OR authoritative_mode IS DISTINCT FROM NEW.mode
        OR authoritative_mode IS DISTINCT FROM 'stroke_two'
        OR authoritative_formula IS DISTINCT FROM 'stroke-two-v1'
        OR authoritative_course_id IS DISTINCT FROM NEW.course_id
        OR authoritative_holes IS NULL
        OR authoritative_holes <= 0
        OR authoritative_status IS NULL
        OR authoritative_status NOT IN ('results_pending', 'committed')
        OR authoritative_completion IS NULL
        OR authoritative_completion IS DISTINCT FROM 'holed'
        OR authoritative_strokes IS NULL
        OR authoritative_strokes IS DISTINCT FROM NEW.best_strokes
        OR authoritative_score IS NULL
        OR authoritative_score IS DISTINCT FROM NEW.best_score
        OR authoritative_place IS NULL
        OR authoritative_place NOT BETWEEN 1 AND 4
        OR authoritative_par IS NULL
        OR authoritative_score IS DISTINCT FROM
            authoritative_strokes - authoritative_par * authoritative_holes
    THEN
        RAISE EXCEPTION 'course record authority is invalid';
    END IF;
    RETURN NEW;
END
$$;
