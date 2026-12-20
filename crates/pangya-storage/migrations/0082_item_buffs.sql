-- Item buffs (issue #26, client 0x00D8). Using an item that has a `TimeLimitItem.iff` row takes
-- one out of the stack and starts its buff. As in SuperSS `channel::requestUseItemBuff`
-- (`GAME/channel.cpp:13327-13480`), each item runs one buff: the same item again while it runs
-- adds its minutes to the end, and one used after its buff ended starts afresh.
CREATE TABLE item_buffs (
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    item_type_id BIGINT NOT NULL,
    kind INTEGER NOT NULL,
    percent INTEGER NOT NULL,
    started_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (account_id, item_type_id),
    CONSTRAINT ck_item_buffs_type CHECK (item_type_id BETWEEN 1 AND 4294967295),
    CONSTRAINT ck_item_buffs_values CHECK (kind >= 0 AND percent >= 0),
    CONSTRAINT ck_item_buffs_window CHECK (expires_at > started_at)
);

-- One row per use, keyed by the operation id derived from the authenticated frame, so a replayed
-- frame returns the stored result instead of using a second item. The item row may be gone
-- afterwards, so its id is recorded without a foreign key, as `item_ledger` does.
CREATE TABLE item_buff_uses (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    item_inventory_id BIGINT NOT NULL,
    item_type_id BIGINT NOT NULL,
    item_quantity_after BIGINT NOT NULL,
    kind INTEGER NOT NULL,
    percent INTEGER NOT NULL,
    started_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_item_buff_uses_ids CHECK (
        item_inventory_id > 0 AND item_type_id BETWEEN 1 AND 4294967295
    ),
    CONSTRAINT ck_item_buff_uses_quantity CHECK (item_quantity_after >= 0),
    CONSTRAINT ck_item_buff_uses_window CHECK (expires_at > started_at)
);
CREATE INDEX ix_item_buff_uses_account_created
    ON item_buff_uses (account_id, created_at, operation_id);
CREATE FUNCTION item_buff_uses_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'item buff use rows are immutable'; END $$;
CREATE TRIGGER tr_item_buff_uses_immutable
    BEFORE UPDATE OR DELETE ON item_buff_uses
    FOR EACH ROW EXECUTE FUNCTION item_buff_uses_are_immutable();
