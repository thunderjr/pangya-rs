-- Issue #7: durable mailbox (letters and shop gifts) with claimable attachments.
--
-- A mail is addressed by an `i32` on the wire (SuperSS `MailBox::id`,
-- `Game Server/TYPE/pangya_game_st.h:2723`), hence the id ceiling.
CREATE TABLE mails (
    id BIGSERIAL PRIMARY KEY,
    operation_id UUID NOT NULL,
    recipient_account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    sender_account_id BIGINT REFERENCES accounts(id) ON DELETE SET NULL,
    sender_name TEXT NOT NULL,
    kind TEXT NOT NULL,
    message BYTEA NOT NULL,
    pang_cost BIGINT NOT NULL,
    sender_pang_after BIGINT NOT NULL,
    visit_count INTEGER NOT NULL DEFAULT 0,
    read_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT uq_mails_operation UNIQUE (operation_id),
    CONSTRAINT ck_mails_id_wire CHECK (id <= 2147483647),
    CONSTRAINT ck_mails_kind CHECK (kind IN ('letter', 'gift')),
    CONSTRAINT ck_mails_message_width CHECK (octet_length(message) <= 512),
    CONSTRAINT ck_mails_sender_name CHECK (char_length(sender_name) BETWEEN 1 AND 64),
    CONSTRAINT ck_mails_pang CHECK (pang_cost >= 0 AND sender_pang_after >= 0),
    CONSTRAINT ck_mails_visits CHECK (visit_count >= 0)
);
CREATE INDEX ix_mails_recipient_id ON mails (recipient_account_id, id DESC);
CREATE INDEX ix_mails_recipient_unread ON mails (recipient_account_id, id DESC)
    WHERE read_at IS NULL;

CREATE TABLE mail_attachments (
    id BIGSERIAL PRIMARY KEY,
    mail_id BIGINT NOT NULL REFERENCES mails(id) ON DELETE CASCADE,
    slot SMALLINT NOT NULL,
    item_type_id BIGINT NOT NULL,
    quantity INTEGER NOT NULL,
    claimed_at TIMESTAMPTZ,
    claimed_inventory_id BIGINT,
    CONSTRAINT uq_mail_attachments_slot UNIQUE (mail_id, slot),
    CONSTRAINT ck_mail_attachments_slot CHECK (slot BETWEEN 0 AND 3),
    CONSTRAINT ck_mail_attachments_type CHECK (item_type_id BETWEEN 0 AND 4294967295),
    CONSTRAINT ck_mail_attachments_quantity CHECK (quantity > 0),
    CONSTRAINT ck_mail_attachments_claim CHECK (
        (claimed_at IS NULL) = (claimed_inventory_id IS NULL)
    )
);
CREATE INDEX ix_mail_attachments_unclaimed ON mail_attachments (mail_id)
    WHERE claimed_at IS NULL;
