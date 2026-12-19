-- A player who finished the whole card and then left before the match settled is still a quit
-- (no Pang or experience), but keeps the card's score. SuperSS-Dev counts the departure as a
-- quit (`Game Server/GAME/versus.cpp:98-160`, `GAME/game.cpp:1310-1313`) and still saves the
-- score (`GAME/game.cpp:1329`).
--
-- The reward check is copied from 0007 and the function body from 0040. In both only the
-- direct-forfeit branch changes: a give-up, disconnect or turn timeout with at least one stroke
-- may now carry a score. A game timeout, which only ever ends an unfinished card, still may not.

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
                AND pang_reward > 0 AND experience_reward > 0 AND NOT quit)
            OR
            (completion = 'winner_by_forfeit' AND score IS NULL
                AND pang_reward = 10 AND experience_reward = 5 AND NOT quit)
            OR
            (completion IN ('give_up', 'disconnect', 'turn_timeout', 'game_timeout')
                AND score IS NULL AND pang_reward = 0 AND experience_reward = 0 AND quit)
            OR
            (completion IN ('give_up', 'disconnect', 'turn_timeout') AND strokes > 0
                AND score IS NOT NULL AND pang_reward = 0 AND experience_reward = 0 AND quit)
        ))
);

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
    ELSE
        RAISE EXCEPTION 'match player parent mode/formula is invalid';
    END IF;
    RETURN NEW;
END
$$;
