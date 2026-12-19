-- Treasure Hunter rewards (issues #5/#90). SuperSS draws a finished match's treasure items from
-- one weighted table and scales the count by the course's treasure point (`GAME/
-- treasure_hunter_system.cpp:182-202, 352-415`). Neither reference ships rows for that table,
-- so it is operator data: the rows below are a small default authored for this server from the
-- U.S. client's own consumables, and an operator may change or deactivate any of them.

-- What a treasure box can hold. `weight` is the relative chance (SuperSS treats 0 as 100);
-- `max_quantity` above one draws 1..=max_quantity of the item.
CREATE TABLE treasure_items (
    item_type_id BIGINT PRIMARY KEY,
    max_quantity INTEGER NOT NULL DEFAULT 1,
    weight INTEGER NOT NULL DEFAULT 100,
    active BOOLEAN NOT NULL DEFAULT TRUE,
    note TEXT NOT NULL DEFAULT '',
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_treasure_items_type CHECK (item_type_id BETWEEN 1 AND 4294967295),
    CONSTRAINT ck_treasure_items_quantity CHECK (max_quantity BETWEEN 1 AND 9999),
    CONSTRAINT ck_treasure_items_weight CHECK (weight BETWEEN 0 AND 1000000)
);

-- Default: everyday shot items, common ones more often.
INSERT INTO treasure_items (item_type_id, max_quantity, weight, note) VALUES
    (402653184, 3, 100, 'Spin Mastery'),        -- 0x18000000
    (402653185, 3, 100, 'Curve Mastery'),       -- 0x18000001
    (402653186, 2, 60, 'Lucky Pangya'),         -- 0x18000002
    (402653187, 2, 60, 'Nerve Stabilizer'),     -- 0x18000003
    (402653188, 2, 60, 'Strength Boost'),       -- 0x18000004
    (402653190, 2, 60, 'Silent Wind'),          -- 0x18000006
    (402653221, 2, 40, 'Power Milk'),           -- 0x18000025
    (436207633, 1, 20, 'Time Booster');         -- 0x1A000011

-- Each course's treasure point, 0..=1000; the draw is scaled by point / 1000. The 21 U.S.
-- courses start full, as K4T reports them (`GameTools/PacketCreator.cs:193-196`).
CREATE TABLE course_treasure_points (
    course SMALLINT PRIMARY KEY,
    points INTEGER NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_course_treasure_points_course CHECK (course BETWEEN 0 AND 127),
    CONSTRAINT ck_course_treasure_points_points CHECK (points BETWEEN 0 AND 1000)
);
INSERT INTO course_treasure_points (course, points)
    SELECT course, 1000 FROM generate_series(0, 20) AS course;

-- The items one player received from one settled match, once: a replayed settlement returns
-- these rows instead of drawing again.
CREATE TABLE treasure_grants (
    match_id UUID NOT NULL,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    ordinal SMALLINT NOT NULL,
    item_type_id BIGINT NOT NULL,
    quantity INTEGER NOT NULL,
    inventory_id BIGINT NOT NULL,
    quantity_after BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (match_id, account_id, ordinal),
    CONSTRAINT fk_treasure_grants_player FOREIGN KEY (match_id, account_id)
        REFERENCES match_players(match_id, account_id),
    CONSTRAINT ck_treasure_grants_ordinal CHECK (ordinal BETWEEN 0 AND 255),
    CONSTRAINT ck_treasure_grants_item CHECK (
        item_type_id BETWEEN 1 AND 4294967295 AND quantity > 0 AND inventory_id > 0
        AND quantity_after >= quantity
    )
);
-- Marks a player whose match drew nothing, so a replay does not draw again either.
CREATE TABLE treasure_grant_settlements (
    match_id UUID NOT NULL,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (match_id, account_id),
    CONSTRAINT fk_treasure_grant_settlements_player FOREIGN KEY (match_id, account_id)
        REFERENCES match_players(match_id, account_id)
);
CREATE FUNCTION treasure_grants_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'treasure grant rows are immutable'; END $$;
CREATE TRIGGER tr_treasure_grants_immutable
    BEFORE UPDATE OR DELETE ON treasure_grants
    FOR EACH ROW EXECUTE FUNCTION treasure_grants_are_immutable();
CREATE TRIGGER tr_treasure_grant_settlements_immutable
    BEFORE UPDATE OR DELETE ON treasure_grant_settlements
    FOR EACH ROW EXECUTE FUNCTION treasure_grants_are_immutable();
