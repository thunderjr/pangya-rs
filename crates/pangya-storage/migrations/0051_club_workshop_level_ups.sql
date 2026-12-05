-- Club set workshop level-ups (issue #18, clients 0x0164-0x0166). A level-up spends an item or
-- card row on one workshop point, which the player then keeps (0x0165) or gives back for one of
-- the set's recovery points (0x0166). SuperSS-Dev keeps the pending choice on the session
-- (`channel::requestClubSetWorkShopUpLevel`, `Game Server/GAME/channel.cpp:10043-10443`); here
-- each level-up is one row keyed by its retail operation id, so every step is exactly once.
CREATE TABLE club_workshop_level_ups (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    club_item_id BIGINT NOT NULL,
    stat SMALLINT NOT NULL,
    consumed_item_id BIGINT NOT NULL,
    consumed_type_id BIGINT NOT NULL,
    quantity_before BIGINT NOT NULL,
    quantity_after BIGINT NOT NULL,
    state TEXT NOT NULL DEFAULT 'drawn',
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    settled_at TIMESTAMPTZ,
    CONSTRAINT ck_club_workshop_level_ups CHECK (
        stat BETWEEN 0 AND 4
        AND state IN ('drawn', 'kept', 'undone')
        AND consumed_type_id BETWEEN 0 AND 4294967295
        AND quantity_after >= 0 AND quantity_before > quantity_after
    )
);
CREATE INDEX ix_club_workshop_level_ups_account
    ON club_workshop_level_ups (account_id, created_at);
