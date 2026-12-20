-- Timed inventory rows (issue #26 / Magic Box). SuperSS marks a row that runs out by the day with
-- `flag` `0x60` when it is a rental, which stays owned once over so it can be renewed or deleted,
-- or `0x20` when it is simply gone once over, such as a Magic Box random-box part
-- (`GAME/item_manager.cpp:259-276`; its warehouse load drops an expired non-rental row,
-- `bk-squema-postgres.sql:14302`). `timed_from` is when the current run started. Rows with an
-- `expires_at` from before this migration are rentals.
ALTER TABLE inventory_items
    ADD COLUMN time_flag SMALLINT,
    ADD COLUMN timed_from TIMESTAMPTZ,
    ADD CONSTRAINT ck_inventory_items_time_flag CHECK (
        time_flag IS NULL OR (time_flag IN (32, 96) AND expires_at IS NOT NULL)
    );
UPDATE inventory_items SET time_flag = 96, timed_from = expires_at - interval '7 days'
WHERE expires_at IS NOT NULL;

-- A Magic Box exchange may grant a set's parts: every granted row is kept.
ALTER TABLE magic_box_exchanges
    ADD COLUMN granted_inventory_item_ids BIGINT[] NOT NULL DEFAULT '{}';
