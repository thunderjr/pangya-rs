-- Club set workshop rank-ups, transforms and mastery (issue #18, clients 0x0167-0x0169).
-- A rank-up spends a set's mastery (and optionally cards) on its next rank and one stat point;
-- it may offer a transform into a special set, which the player accepts (0x0168) or declines
-- (0x0169). SuperSS-Dev keeps the offer on the session (`channel.cpp:10445-10900`); here each
-- rank-up is one row keyed by its retail operation id, so every step is exactly once.
CREATE TABLE club_workshop_rank_ups (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    club_item_id BIGINT NOT NULL,
    club_type_id BIGINT NOT NULL,
    stat SMALLINT NOT NULL,
    bonus_stat SMALLINT,
    rank_after INTEGER NOT NULL,
    mastery_cost BIGINT NOT NULL,
    consumed_item_id BIGINT,
    consumed_type_id BIGINT,
    quantity_before BIGINT,
    quantity_after BIGINT,
    transform_type_id BIGINT,
    transformed_item_id BIGINT,
    state TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    settled_at TIMESTAMPTZ,
    CONSTRAINT ck_club_workshop_rank_ups CHECK (
        stat BETWEEN 0 AND 4
        AND (bonus_stat IS NULL OR bonus_stat BETWEEN 0 AND 4)
        AND rank_after BETWEEN 1 AND 5
        AND mastery_cost >= 0
        AND state IN ('ranked', 'offered', 'transformed', 'declined')
        AND (state = 'ranked') = (transform_type_id IS NULL)
        AND (transformed_item_id IS NULL OR state = 'transformed')
        AND (consumed_item_id IS NULL) = (consumed_type_id IS NULL)
    )
);
CREATE INDEX ix_club_workshop_rank_ups_account
    ON club_workshop_rank_ups (account_id, created_at);

-- Mastery a club set earned in one match, granted once per match and player.
CREATE TABLE club_mastery_grants (
    match_id UUID NOT NULL,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    club_item_id BIGINT NOT NULL,
    points BIGINT NOT NULL,
    granted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (match_id, account_id),
    CONSTRAINT ck_club_mastery_grants_points CHECK (points > 0)
);
