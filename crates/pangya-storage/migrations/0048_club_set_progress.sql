-- Club set progression (issue #18): the stat upgrades bought with pang (client 0x004B) and the
-- workshop state, both per owned club set. SuperSS-Dev keeps them on the warehouse row as `c[5]`
-- and `ClubsetWorkshop { flag, c[5], mastery, recovery_pts, level, rank }`
-- (`Game Server/TYPE/pangya_game_st.h`, `struct WarehouseItem`). A missing row reads as zero.
CREATE TABLE club_set_progress (
    inventory_item_id BIGINT PRIMARY KEY,
    account_id BIGINT NOT NULL,
    stats SMALLINT[] NOT NULL DEFAULT '{0,0,0,0,0}',
    workshop_flag SMALLINT NOT NULL DEFAULT 0,
    workshop_stats SMALLINT[] NOT NULL DEFAULT '{0,0,0,0,0}',
    workshop_mastery INTEGER NOT NULL DEFAULT 0,
    workshop_recovery INTEGER NOT NULL DEFAULT 0,
    workshop_level INTEGER NOT NULL DEFAULT 0,
    workshop_rank INTEGER NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT fk_club_set_progress_item FOREIGN KEY (account_id, inventory_item_id)
        REFERENCES inventory_items (account_id, id) ON DELETE CASCADE,
    CONSTRAINT ck_club_set_progress_stats CHECK (
        cardinality(stats) = 5 AND 0 <= ALL (stats) AND 255 >= ALL (stats)
        AND cardinality(workshop_stats) = 5
    )
);

-- Every 0x004B stat change, keyed by the retail operation id so a replayed frame returns it.
CREATE TABLE club_set_stat_operations (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    inventory_item_id BIGINT NOT NULL,
    direction TEXT NOT NULL,
    stat SMALLINT NOT NULL,
    level_after SMALLINT NOT NULL,
    pang_cost BIGINT NOT NULL,
    result_pang_balance BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_club_set_stat_operations CHECK (
        direction IN ('upgrade', 'downgrade') AND stat BETWEEN 0 AND 4
        AND pang_cost >= 0 AND result_pang_balance >= 0
    )
);
