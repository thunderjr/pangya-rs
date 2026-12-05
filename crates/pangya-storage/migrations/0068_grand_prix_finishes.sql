-- Grand Prix finishes (issue #16): one row per player per finished Grand Prix match.
--
-- A finish ranks the player among the AI field and pays the event's rewards plus those of the
-- player's rank (SuperSS-Dev `GrandPrix::sendRewardRankAndGrandPrix`, `grand_prix.cpp:1733-1890`).
-- The row is written in the same transaction as the rewards, so a finish replayed after a
-- dropped acknowledgement finds it and pays nothing twice.
CREATE TABLE grand_prix_finishes (
    match_id UUID NOT NULL,
    account_id BIGINT NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    event_link BIGINT NOT NULL,
    position INTEGER NOT NULL,
    finished_at TIMESTAMPTZ NOT NULL DEFAULT now(),

    CONSTRAINT pk_grand_prix_finishes PRIMARY KEY (match_id, account_id),
    CONSTRAINT ck_grand_prix_finishes_link CHECK (event_link BETWEEN 1 AND 4294967295),
    CONSTRAINT ck_grand_prix_finishes_position CHECK (position BETWEEN 1 AND 30)
);
