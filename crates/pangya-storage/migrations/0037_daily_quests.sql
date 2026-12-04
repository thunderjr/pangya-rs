-- Daily quests (issue #8).
--
-- One lineup per server day, shared by every player, as SuperSS-Dev keeps one global
-- `DailyQuestInfo` (`Game Server/UTIL/mgr_daily_quest.cpp:649-720`). The first request of a day
-- writes it; every concurrent writer then reads the same row back.
CREATE TABLE daily_quest_lineups (
    server_day BIGINT PRIMARY KEY,
    quest_type_ids BIGINT[] NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_daily_quest_lineup_day CHECK (server_day >= 0),
    CONSTRAINT ck_daily_quest_lineup_size CHECK (cardinality(quest_type_ids) BETWEEN 0 AND 3)
);

-- Which lineup a player last received and when, the `DailyQuestInfoUser` dates the client shows.
CREATE TABLE player_daily_quest_state (
    account_id BIGINT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    server_day BIGINT NOT NULL,
    refreshed_at TIMESTAMPTZ NOT NULL,
    accepted_at TIMESTAMPTZ,
    CONSTRAINT ck_player_daily_quest_day CHECK (server_day >= 0)
);

-- A player's quest instances. The id is the per-player "status id" the client echoes in
-- 0x0152-0x0154. Offered quests not accepted by the next refresh are removed; accepted quests
-- stay until they are submitted or dismissed.
CREATE TABLE player_quests (
    id BIGSERIAL PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    quest_type_id BIGINT NOT NULL,
    server_day BIGINT NOT NULL,
    status TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    accepted_at TIMESTAMPTZ,
    CONSTRAINT uq_player_quests_owner UNIQUE (account_id, id),
    CONSTRAINT ck_player_quests_type CHECK (quest_type_id BETWEEN 1 AND 4294967295),
    CONSTRAINT ck_player_quests_id CHECK (id BETWEEN 1 AND 2147483647),
    CONSTRAINT ck_player_quests_status CHECK (
        (status = 'offered' AND accepted_at IS NULL)
        OR (status = 'accepted' AND accepted_at IS NOT NULL)
    )
);
CREATE INDEX ix_player_quests_account ON player_quests (account_id, status, id);

-- Progress counters created when a quest is accepted, one per objective, as SuperSS-Dev adds a
-- counter item per quest stuff (`mgr_daily_quest.cpp:586-606`).
CREATE TABLE player_quest_counters (
    id BIGSERIAL PRIMARY KEY,
    account_id BIGINT NOT NULL,
    quest_id BIGINT NOT NULL,
    objective_type_id BIGINT NOT NULL,
    counter_type_id BIGINT NOT NULL,
    value BIGINT NOT NULL DEFAULT 0,
    target BIGINT NOT NULL,
    CONSTRAINT fk_player_quest_counters_quest FOREIGN KEY (account_id, quest_id)
        REFERENCES player_quests (account_id, id) ON DELETE CASCADE,
    CONSTRAINT ck_player_quest_counters_id CHECK (id BETWEEN 1 AND 2147483647),
    CONSTRAINT ck_player_quest_counters_types CHECK (
        objective_type_id BETWEEN 1 AND 4294967295
        AND counter_type_id BETWEEN 1 AND 4294967295
    ),
    CONSTRAINT ck_player_quest_counters_values CHECK (
        value BETWEEN 0 AND 4294967295 AND target BETWEEN 1 AND 4294967295
    )
);
CREATE INDEX ix_player_quest_counters_quest ON player_quest_counters (account_id, quest_id, id);
