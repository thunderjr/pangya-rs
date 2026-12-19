-- Issue #125: mail the server sends on its own behalf, such as level-up prizes (SuperSS-Dev
-- `player::addExp` -> `MailBoxManager::sendMessageWithItem(0, uid, ...)`,
-- `Game Server/SESSION/player.cpp:128-176`). A system mail has no sending account and costs
-- nothing; its operation id makes each prize exactly-once.
ALTER TABLE mails DROP CONSTRAINT ck_mails_kind;
-- 'box' is the Papel/box prize mail from 0050.
ALTER TABLE mails ADD CONSTRAINT ck_mails_kind CHECK (
    kind IN ('letter', 'gift', 'box', 'system')
);
ALTER TABLE mails ADD CONSTRAINT ck_mails_system_sender CHECK (
    kind <> 'system' OR (sender_account_id IS NULL AND pang_cost = 0 AND sender_pang_after = 0)
);

-- A claimed Pang Pouch (0x1A000010, 436207632) is credited to the Pang balance, not filed in
-- the inventory (SuperSS-Dev `item_manager::addItem`, `GAME/item_manager.cpp:1597-1617`), so
-- its claim names no inventory row.
ALTER TABLE mail_attachments DROP CONSTRAINT ck_mail_attachments_claim;
ALTER TABLE mail_attachments ADD CONSTRAINT ck_mail_attachments_claim CHECK (
    (claimed_at IS NULL) = (claimed_inventory_id IS NULL)
    OR (item_type_id = 436207632 AND claimed_at IS NOT NULL AND claimed_inventory_id IS NULL)
);
