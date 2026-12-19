-- Score each played hole against its own par from the client's Course.iff, as SuperSS-Dev does
-- (`Game Server/GAME/hole.cpp:243-247`, `GAME/game.cpp:1708-1715`). `hole_pars` holds the
-- played holes' pars in play order, one per hole of the card. NULL keeps the older shape: every
-- hole is worth `par`.
ALTER TABLE matches ADD COLUMN hole_pars SMALLINT[];
ALTER TABLE matches ADD CONSTRAINT ck_matches_hole_pars CHECK (
    hole_pars IS NULL
    OR (
        array_ndims(hole_pars) = 1
        AND array_length(hole_pars, 1) = hole
        AND array_lower(hole_pars, 1) = 1
        AND 1 <= ALL (hole_pars)
        AND 10 >= ALL (hole_pars)
    )
);

-- The card's total par, whichever shape the match was stored with.
CREATE FUNCTION match_total_par(match_par SMALLINT, match_holes SMALLINT, match_hole_pars SMALLINT[])
RETURNS INTEGER
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE
        WHEN match_hole_pars IS NULL THEN match_par::INTEGER * match_holes
        ELSE (SELECT SUM(p)::INTEGER FROM unnest(match_hole_pars) AS p)
    END
$$;

CREATE OR REPLACE FUNCTION reject_invalid_match_history_mutation() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.id IS DISTINCT FROM OLD.id
        OR NEW.result_commit_key IS DISTINCT FROM OLD.result_commit_key
        OR NEW.mode IS DISTINCT FROM OLD.mode
        OR NEW.course_id IS DISTINCT FROM OLD.course_id
        OR NEW.hole IS DISTINCT FROM OLD.hole
        OR NEW.par IS DISTINCT FROM OLD.par
        OR NEW.hole_pars IS DISTINCT FROM OLD.hole_pars
        OR NEW.catalog_sha256 IS DISTINCT FROM OLD.catalog_sha256
        OR NEW.seed IS DISTINCT FROM OLD.seed
        OR NEW.weather IS DISTINCT FROM OLD.weather
        OR NEW.wind_speed_tenths IS DISTINCT FROM OLD.wind_speed_tenths
        OR NEW.wind_angle_degrees IS DISTINCT FROM OLD.wind_angle_degrees
        OR NEW.reward_formula IS DISTINCT FROM OLD.reward_formula
        OR NEW.created_at IS DISTINCT FROM OLD.created_at
    THEN
        RAISE EXCEPTION 'match identity and configuration are immutable';
    END IF;
    IF OLD.status IN ('committed', 'aborted') AND NEW IS DISTINCT FROM OLD THEN
        RAISE EXCEPTION 'terminal match history rows are immutable';
    END IF;
    IF NOT (
        (OLD.status = 'loading' AND NEW.status IN ('loading', 'in_game', 'aborted'))
        OR (OLD.status = 'in_game' AND NEW.status IN ('in_game', 'results_pending', 'aborted'))
        OR (OLD.status = 'results_pending'
            AND NEW.status IN ('results_pending', 'committed', 'aborted'))
        OR (OLD.status IN ('committed', 'aborted') AND NEW.status = OLD.status)
    ) THEN
        RAISE EXCEPTION 'match lifecycle transition is invalid';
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
    authoritative_hole_pars SMALLINT[];
    authoritative_completion TEXT;
    authoritative_strokes SMALLINT;
    authoritative_score SMALLINT;
    authoritative_place SMALLINT;
BEGIN
    SELECT m.id, mp.account_id, mp.player_result_key, m.mode, m.reward_formula,
           m.course_id, m.hole, m.status, m.par, m.hole_pars, mp.completion, mp.strokes, mp.score, mp.place
    INTO authoritative_match_id, authoritative_account_id, authoritative_player_key,
         authoritative_mode, authoritative_formula, authoritative_course_id,
         authoritative_holes, authoritative_status, authoritative_par, authoritative_hole_pars,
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
            authoritative_strokes - match_total_par(
                authoritative_par, authoritative_holes, authoritative_hole_pars
            )
    THEN
        RAISE EXCEPTION 'course record authority is invalid';
    END IF;
    RETURN NEW;
END
$$;
