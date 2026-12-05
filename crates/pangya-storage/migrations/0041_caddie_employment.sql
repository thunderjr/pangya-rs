-- Caddie employment (issue #19). A caddie whose `Caddie.iff` row names a monthly fee is
-- employed for thirty days at a time and goes on holiday when the month ends; paying the fee
-- (client 0x0039) employs it for another thirty days from the payment. SuperSS-Dev keeps this as
-- `rent_flag`/`end_date` on its caddie row (`Game Server/GAME/item_manager.cpp:1005-1018`,
-- `channel.cpp:5675-5776`). Rows are created on first sight of a caddie, so purchases, gifts and
-- mail claims need no change.
CREATE TABLE caddie_employment (
    inventory_item_id BIGINT PRIMARY KEY,
    account_id BIGINT NOT NULL,
    monthly BOOLEAN NOT NULL,
    employed_until TIMESTAMPTZ,
    holiday_notice BOOLEAN NOT NULL DEFAULT false,
    level SMALLINT NOT NULL DEFAULT 0,
    experience BIGINT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT fk_caddie_employment_item FOREIGN KEY (account_id, inventory_item_id)
        REFERENCES inventory_items (account_id, id) ON DELETE CASCADE,
    CONSTRAINT ck_caddie_employment_term CHECK (monthly = (employed_until IS NOT NULL)),
    CONSTRAINT ck_caddie_employment_progress CHECK (
        level BETWEEN 0 AND 255 AND experience BETWEEN 0 AND 4294967295
    )
);
CREATE INDEX ix_caddie_employment_account ON caddie_employment (account_id);

-- Every fee paid, kept after the caddie itself is gone.
CREATE TABLE caddie_fee_payments (
    id BIGSERIAL PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    inventory_item_id BIGINT NOT NULL,
    item_type_id BIGINT NOT NULL,
    pang_cost BIGINT NOT NULL,
    result_pang_balance BIGINT NOT NULL,
    employed_until TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ck_caddie_fee_payments_amounts CHECK (pang_cost > 0 AND result_pang_balance >= 0)
);
CREATE INDEX ix_caddie_fee_payments_account ON caddie_fee_payments (account_id, created_at);
