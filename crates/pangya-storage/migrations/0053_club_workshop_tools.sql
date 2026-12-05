-- Club set workshop tools (issue #18, clients 0x016B-0x016D): a recovery item restores a set's
-- recovery points, UCIM chips move mastery between two sets, and a reset item clears a set's
-- bought stats and workshop (a hard reset refunding half of what they cost). SuperSS-Dev applies
-- each in memory (`channel.cpp:9715-10041`, `:10912-11130`); here each use is one row keyed by its
-- retail operation id, so a replayed frame changes nothing twice.
CREATE TABLE club_workshop_tool_uses (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    tool TEXT NOT NULL,
    club_item_id BIGINT NOT NULL,
    receiver_item_id BIGINT,
    consumed_item_id BIGINT NOT NULL,
    consumed_type_id BIGINT NOT NULL,
    quantity_before BIGINT NOT NULL,
    quantity_after BIGINT NOT NULL,
    mastery_moved BIGINT NOT NULL DEFAULT 0,
    pang_refund BIGINT NOT NULL DEFAULT 0,
    result_pang_balance BIGINT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_club_workshop_tool_uses CHECK (
        tool IN ('recover', 'transfer', 'reset')
        AND (tool = 'transfer') = (receiver_item_id IS NOT NULL)
        AND quantity_after >= 0 AND quantity_before > quantity_after
        AND mastery_moved >= 0 AND pang_refund >= 0
    )
);
CREATE INDEX ix_club_workshop_tool_uses_account
    ON club_workshop_tool_uses (account_id, created_at);
