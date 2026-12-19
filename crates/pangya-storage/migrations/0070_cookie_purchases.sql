-- Cookie purchases: a shop row priced in Cookies (`ItemSale::Cookie`, the cash bit of the row's
-- shop flag) is paid from `profiles.points`, the Cookie balance the client shows.
--
-- A Cookie purchase is still a `purchase` economy operation, so its item row keeps the same
-- authority chain (`item_ledger` is checked against `economy_operations`). Its Pang side is a
-- zero cost at an unchanged balance; the Cookie side is recorded beside it and mirrored into
-- `cookie_ledger`, which is checked against the operation exactly as `shop_currency_ledger` is.
ALTER TABLE economy_operations
    ADD COLUMN result_cookie_cost BIGINT,
    ADD COLUMN result_cookie_balance BIGINT,
    ADD CONSTRAINT ck_economy_operation_cookie CHECK (
        (result_cookie_cost IS NULL AND result_cookie_balance IS NULL)
        OR (command = 'purchase' AND result_cookie_cost > 0 AND result_cookie_balance >= 0
            AND result_pang_cost = 0)
    );

CREATE TABLE cookie_ledger (
    id BIGSERIAL PRIMARY KEY,
    operation_id UUID NOT NULL,
    account_id BIGINT NOT NULL,
    delta BIGINT NOT NULL,
    reason TEXT NOT NULL,
    balance_after BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT fk_cookie_ledger_operation FOREIGN KEY (operation_id, account_id)
        REFERENCES economy_operations (operation_id, account_id),
    CONSTRAINT uq_cookie_ledger_operation UNIQUE (operation_id),
    CONSTRAINT ck_cookie_ledger_reason CHECK (reason = 'purchase'),
    CONSTRAINT ck_cookie_ledger_negative CHECK (delta < 0),
    CONSTRAINT ck_cookie_ledger_balance CHECK (balance_after >= 0)
);
CREATE INDEX ix_cookie_ledger_account_created ON cookie_ledger (account_id, created_at, id);

CREATE FUNCTION enforce_cookie_ledger_authority() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE operation economy_operations%ROWTYPE;
BEGIN
    SELECT * INTO operation FROM economy_operations
      WHERE operation_id = NEW.operation_id AND account_id = NEW.account_id;
    IF NOT FOUND THEN RAISE EXCEPTION 'missing economy operation authority'; END IF;
    IF operation.command <> NEW.reason
        OR NEW.delta <> -operation.result_cookie_cost
        OR NEW.balance_after <> operation.result_cookie_balance THEN
        RAISE EXCEPTION 'cookie ledger authority mismatch';
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER tr_cookie_ledger_authority BEFORE INSERT ON cookie_ledger
    FOR EACH ROW EXECUTE FUNCTION enforce_cookie_ledger_authority();
CREATE TRIGGER tr_cookie_ledger_immutable BEFORE UPDATE OR DELETE ON cookie_ledger
    FOR EACH ROW EXECUTE FUNCTION economy_rows_are_immutable();

-- Bundles (sets, characters, caddies, mascots, dyes) keep their own record; a Cookie one
-- records its currency and the Cookie balance it left.
ALTER TABLE shop_bundle_purchases
    ADD COLUMN currency TEXT NOT NULL DEFAULT 'pang',
    ADD COLUMN result_cookie_balance BIGINT,
    ADD CONSTRAINT ck_shop_bundle_purchases_currency CHECK (
        (currency = 'pang' AND result_cookie_balance IS NULL)
        OR (currency = 'cookie' AND result_cookie_balance >= 0)
    );
