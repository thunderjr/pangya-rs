-- Lifetime match statistics (the 0x0045 block) and the per-match ledger that makes recording a
-- match's 0x0006 report exactly-once. Sums and maxima follow SuperSS-Dev `UserInfo::add`
-- (`Game Server/TYPE/pangya_game_st.h:614-712`).
CREATE TABLE player_statistics (
    account_id BIGINT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    strokes BIGINT NOT NULL DEFAULT 0 CHECK (strokes >= 0),
    putts BIGINT NOT NULL DEFAULT 0 CHECK (putts >= 0),
    play_time_seconds BIGINT NOT NULL DEFAULT 0 CHECK (play_time_seconds >= 0),
    shot_time_seconds BIGINT NOT NULL DEFAULT 0 CHECK (shot_time_seconds >= 0),
    pangya_shots BIGINT NOT NULL DEFAULT 0 CHECK (pangya_shots >= 0),
    timeouts BIGINT NOT NULL DEFAULT 0 CHECK (timeouts >= 0),
    out_of_bounds BIGINT NOT NULL DEFAULT 0 CHECK (out_of_bounds >= 0),
    distance BIGINT NOT NULL DEFAULT 0 CHECK (distance >= 0),
    holes BIGINT NOT NULL DEFAULT 0 CHECK (holes >= 0),
    holes_unfinished BIGINT NOT NULL DEFAULT 0 CHECK (holes_unfinished >= 0),
    hole_in_ones BIGINT NOT NULL DEFAULT 0 CHECK (hole_in_ones >= 0),
    albatrosses BIGINT NOT NULL DEFAULT 0 CHECK (albatrosses >= 0),
    bunkers BIGINT NOT NULL DEFAULT 0 CHECK (bunkers >= 0),
    fairways BIGINT NOT NULL DEFAULT 0 CHECK (fairways >= 0),
    putt_ins BIGINT NOT NULL DEFAULT 0 CHECK (putt_ins >= 0),
    games_played BIGINT NOT NULL DEFAULT 0 CHECK (games_played >= 0),
    games_quit BIGINT NOT NULL DEFAULT 0 CHECK (games_quit >= 0),
    disconnects BIGINT NOT NULL DEFAULT 0 CHECK (disconnects >= 0),
    score BIGINT NOT NULL DEFAULT 0,
    best_drive REAL NOT NULL DEFAULT 0 CHECK (best_drive >= 0),
    best_long_putt REAL NOT NULL DEFAULT 0 CHECK (best_long_putt >= 0),
    best_chip_in REAL NOT NULL DEFAULT 0 CHECK (best_chip_in >= 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- One row per player per match: a second report for the same match changes nothing.
CREATE TABLE match_statistics_reports (
    match_id UUID NOT NULL,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (match_id, account_id)
);
