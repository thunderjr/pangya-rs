-- Grand Prix clears (issue #16): the best rank each player has finished each Grand Prix in.
--
-- SuperSS-Dev keeps these per player as `GrandPrixClear { typeid, position }`
-- (`Game Server/TYPE/pangya_game_st.h:2842-2854`), keyed by the event's link type id. They are
-- listed when the Grand Prix lobby opens (`0x0250`, `channel.cpp:542-568`), they unlock events
-- whose `clear_gp_typeid` names them (`channel.cpp:4440-4446`), and a better finish replaces
-- a worse one (`PlayerInfo::updateGrandPrixClear`, `player_info.cpp:2176-2220`).
CREATE TABLE grand_prix_clears (
    account_id BIGINT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    event_link BIGINT NOT NULL,
    best_position INTEGER NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),

    CONSTRAINT pk_grand_prix_clears PRIMARY KEY (account_id, event_link),
    CONSTRAINT ck_grand_prix_clears_link CHECK (event_link BETWEEN 1 AND 4294967295),
    CONSTRAINT ck_grand_prix_clears_position CHECK (best_position BETWEEN 1 AND 30)
);
