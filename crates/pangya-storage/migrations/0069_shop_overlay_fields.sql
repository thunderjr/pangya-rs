-- The shop overlay grows past price and enabled: currency, the New and Hot banners, listing,
-- and an optional sale window.
--
-- Each is written into the client's own shop fields when the shop is authored
-- (`scripts/author-client-iff.py`), so what the client draws and what the server trades come
-- from the same row. Offsets are the U.S. records' (SuperSS-Dev `IFF::ShopDados` and
-- `IFF::DateDados`, `Projeto IOCP/TYPE/data_iff.h:46-137`, with the U.S. 40-byte name):
--   currency  `0x68` bit 0 (`is_cash`: Cookie when set, Pang when clear)
--   New, Hot  `0x69` bits 0 and 1 (`stIconShop.is_new`, `is_hot`)
--   listed    `0x68` bit 5 (`is_saleable`, the bit the client's shop lists a row by)
--   window    `0x84` `active_date`, `0x88` start and `0x98` end as `SYSTEMTIME`
--
-- Every column is nullable and NULL inherits the client's own value, as `enabled` and `pang`
-- already do; `pang` keeps its name but holds the price in the row's currency.
ALTER TABLE shop_offer_overrides
    ADD COLUMN currency TEXT,
    ADD COLUMN is_new BOOLEAN,
    ADD COLUMN is_hot BOOLEAN,
    ADD COLUMN listed BOOLEAN,
    ADD COLUMN sale_start TIMESTAMPTZ,
    ADD COLUMN sale_end TIMESTAMPTZ,
    ADD CONSTRAINT ck_shop_override_currency CHECK (currency IS NULL OR currency IN ('pang', 'cookie')),
    -- A window is both ends or neither, and it runs forward.
    ADD CONSTRAINT ck_shop_override_window CHECK (
        (sale_start IS NULL AND sale_end IS NULL)
        OR (sale_start IS NOT NULL AND sale_end IS NOT NULL AND sale_start < sale_end)
    );

ALTER TABLE shop_offer_overrides
    DROP CONSTRAINT ck_shop_override_meaningful;

ALTER TABLE shop_offer_overrides
    ADD CONSTRAINT ck_shop_override_meaningful CHECK (
        enabled IS NOT NULL OR pang IS NOT NULL OR currency IS NOT NULL OR is_new IS NOT NULL
        OR is_hot IS NOT NULL OR listed IS NOT NULL OR sale_start IS NOT NULL
    );
