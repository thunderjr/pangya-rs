-- The locker (issue #6, the Dolfini storage): one row per account that has used it, holding the
-- password and the stored Pang. SuperSS keeps the password in plain text
-- (`pangya_dolfini_locker.senha varchar(5)`); here it is a salted SHA-256.
CREATE TABLE lockers (
    account_id BIGINT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    password_salt BYTEA,
    password_hash BYTEA,
    entry_mode SMALLINT NOT NULL DEFAULT 0,
    pang BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_lockers_password CHECK (
        (password_salt IS NULL AND password_hash IS NULL)
        OR (octet_length(password_salt) = 16 AND octet_length(password_hash) = 32)
    ),
    CONSTRAINT ck_lockers_entry_mode CHECK (entry_mode BETWEEN 0 AND 255),
    CONSTRAINT ck_lockers_pang CHECK (pang >= 0)
);

-- Pang moved in or out (client 0x00D4), keyed by the operation id derived from the authenticated
-- transport and the exact encrypted frame, so a replayed frame returns the stored balances
-- instead of moving the Pang again.
CREATE TABLE locker_pang_moves (
    operation_id UUID PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id),
    deposit BOOLEAN NOT NULL,
    amount BIGINT NOT NULL,
    pang_after BIGINT NOT NULL,
    locker_pang_after BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_locker_pang_moves_amounts CHECK (amount > 0 AND pang_after >= 0
        AND locker_pang_after >= 0)
);
CREATE INDEX ix_locker_pang_moves_account_created
    ON locker_pang_moves (account_id, created_at, operation_id);

CREATE FUNCTION locker_pang_moves_are_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'locker pang moves are immutable'; END $$;
CREATE TRIGGER tr_locker_pang_moves_immutable
    BEFORE UPDATE OR DELETE ON locker_pang_moves
    FOR EACH ROW EXECUTE FUNCTION locker_pang_moves_are_immutable();
