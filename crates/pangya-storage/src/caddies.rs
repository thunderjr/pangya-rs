//! PostgreSQL persistence for caddie employment (issue #19).
//!
//! The lifecycle follows SuperSS-Dev: a monthly caddie is employed for thirty days from its
//! purchase (`Game Server/GAME/item_manager.cpp:477-488`, `:1005-1018`), goes on holiday and
//! comes off its owner when the month ends (`Game Server/SESSION/player_manager.cpp:395-425`),
//! and paying its fee employs it for thirty days from the payment
//! (`Game Server/GAME/channel.cpp:5675-5776`). Every operation is one transaction under the
//! account lock.

use super::*;
use pangya_domain::{
    CADDIE_EMPLOYMENT_DAYS, CaddieExperienceGranted, CaddieFeeOutcome, CaddiePartOutcome,
    CaddiePartPurchase, InventoryItemId, MatchId, OwnedCaddie, ShopCurrency, add_caddie_experience,
};

type CaddieRow = (
    i64,
    i64,
    bool,
    Option<DateTime<Utc>>,
    bool,
    i16,
    i64,
    Option<i64>,
    Option<DateTime<Utc>>,
);

const CADDIE_COLUMNS: &str = "e.inventory_item_id, i.item_type_id, e.monthly, e.employed_until, \
     e.holiday_notice, e.level, e.experience, e.parts_type_id, e.parts_until";

fn caddie(row: CaddieRow) -> Result<OwnedCaddie, RepositoryError> {
    let (
        id,
        type_id,
        monthly,
        employed_until,
        holiday_notice,
        level,
        experience,
        parts_type_id,
        parts_until,
    ) = row;
    let parts = match (parts_type_id, parts_until) {
        (Some(type_id), Some(until)) => Some((
            u32::try_from(type_id).map_err(|_| RepositoryError::CorruptData)?,
            until.into(),
        )),
        _ => None,
    };
    Ok(OwnedCaddie {
        id: InventoryItemId::new(id).map_err(|_| RepositoryError::CorruptData)?,
        type_id: u32::try_from(type_id).map_err(|_| RepositoryError::CorruptData)?,
        monthly,
        employed_until: employed_until.map(Into::into),
        holiday_notice,
        level: u8::try_from(level).map_err(|_| RepositoryError::CorruptData)?,
        experience: u32::try_from(experience).map_err(|_| RepositoryError::CorruptData)?,
        parts,
    })
}

impl PgRepository {
    pub(crate) async fn refresh_caddies_inner(
        &self,
        account_id: AccountId,
        monthly_fees: BTreeMap<u32, u32>,
    ) -> Result<Vec<OwnedCaddie>, RepositoryError> {
        let monthly_types: Vec<i64> = monthly_fees
            .iter()
            .filter(|(_, fee)| **fee > 0)
            .map(|(type_id, _)| i64::from(*type_id))
            .collect();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        sqlx::query(
            "INSERT INTO caddie_employment (inventory_item_id, account_id, monthly, employed_until) \
             SELECT i.id, i.account_id, i.item_type_id = ANY($2), \
                    CASE WHEN i.item_type_id = ANY($2) \
                         THEN i.created_at + make_interval(days => $3) END \
             FROM inventory_items i \
             WHERE i.account_id = $1 AND i.inventory_class = 'caddie' \
             ON CONFLICT (inventory_item_id) DO NOTHING",
        )
        .bind(account_id.get())
        .bind(&monthly_types)
        .bind(i32::try_from(CADDIE_EMPLOYMENT_DAYS).unwrap_or(30))
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        // A caddie on holiday cannot be carried into a game.
        sqlx::query(
            "DELETE FROM player_equipment_slots s USING caddie_employment e \
             WHERE s.account_id = $1 AND s.slot_family = 'caddie' \
               AND e.account_id = s.account_id AND e.inventory_item_id = s.inventory_item_id \
               AND e.monthly AND e.employed_until <= now()",
        )
        .bind(account_id.get())
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let rows: Vec<CaddieRow> = sqlx::query_as(&format!(
            "SELECT {CADDIE_COLUMNS} FROM caddie_employment e \
             JOIN inventory_items i ON i.account_id = e.account_id AND i.id = e.inventory_item_id \
             WHERE e.account_id = $1 ORDER BY e.inventory_item_id"
        ))
        .bind(account_id.get())
        .fetch_all(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        rows.into_iter().map(caddie).collect()
    }

    pub(crate) async fn pay_caddie_fee_inner(
        &self,
        account_id: AccountId,
        caddie_id: InventoryItemId,
        fee: u32,
    ) -> Result<CaddieFeeOutcome, RepositoryError> {
        if fee == 0 {
            return Ok(CaddieFeeOutcome::Refused);
        }
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        let row: Option<CaddieRow> = sqlx::query_as(&format!(
            "SELECT {CADDIE_COLUMNS} FROM caddie_employment e \
             JOIN inventory_items i ON i.account_id = e.account_id AND i.id = e.inventory_item_id \
             WHERE e.account_id = $1 AND e.inventory_item_id = $2 FOR UPDATE OF e"
        ))
        .bind(account_id.get())
        .bind(caddie_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        // Only a monthly caddie has a fee to pay (`channel.cpp:5711-5714`).
        let Some(row) = row.filter(|row| row.2) else {
            return Ok(CaddieFeeOutcome::Refused);
        };
        let type_id = row.1;
        let pang: i64 =
            sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id = $1 FOR UPDATE")
                .bind(account_id.get())
                .fetch_one(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
        let fee = i64::from(fee);
        if pang < fee {
            return Ok(CaddieFeeOutcome::Refused);
        }
        let balance = pang - fee;
        sqlx::query("UPDATE profiles SET pang = $2, updated_at = now() WHERE account_id = $1")
            .bind(account_id.get())
            .bind(balance)
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        let updated: CaddieRow = sqlx::query_as(&format!(
            "WITH paid AS ( \
                 UPDATE caddie_employment \
                 SET employed_until = now() + make_interval(days => $3), updated_at = now() \
                 WHERE account_id = $1 AND inventory_item_id = $2 \
                 RETURNING * \
             ) \
             SELECT {CADDIE_COLUMNS} FROM paid e \
             JOIN inventory_items i ON i.account_id = e.account_id AND i.id = e.inventory_item_id"
        ))
        .bind(account_id.get())
        .bind(caddie_id.get())
        .bind(i32::try_from(CADDIE_EMPLOYMENT_DAYS).unwrap_or(30))
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        sqlx::query(
            "INSERT INTO caddie_fee_payments \
             (account_id, inventory_item_id, item_type_id, pang_cost, result_pang_balance, \
              employed_until) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(account_id.get())
        .bind(caddie_id.get())
        .bind(type_id)
        .bind(fee)
        .bind(balance)
        .bind(updated.3)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(CaddieFeeOutcome::Paid {
            caddie: caddie(updated)?,
            pang_balance: u64::try_from(balance).map_err(|_| RepositoryError::CorruptData)?,
        })
    }

    pub(crate) async fn set_caddie_holiday_notice_inner(
        &self,
        account_id: AccountId,
        caddie_id: InventoryItemId,
        notice: bool,
    ) -> Result<(), RepositoryError> {
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        sqlx::query(
            "UPDATE caddie_employment SET holiday_notice = $3, updated_at = now() \
             WHERE account_id = $1 AND inventory_item_id = $2 AND monthly \
               AND holiday_notice <> $3",
        )
        .bind(account_id.get())
        .bind(caddie_id.get())
        .bind(notice)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)
    }

    /// Puts a part on the player's caddie of `caddie_type_id` for the days bought, charging
    /// first. The same part again adds its days to whatever time it has left; another part
    /// replaces it, as a caddie wears one (SuperSS `item_manager::addItem`, `CAD_ITEM`,
    /// `GAME/item_manager.cpp:1044-1098`).
    pub(crate) async fn buy_caddie_part_inner(
        &self,
        request: CaddiePartPurchase,
    ) -> Result<CaddiePartOutcome, RepositoryError> {
        let cost = i64::try_from(request.cost).map_err(|_| RepositoryError::CorruptData)?;
        if cost <= 0 || request.days == 0 {
            return Ok(CaddiePartOutcome::Insufficient);
        }
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, request.account_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT account_id, caddie_inventory_id, parts_until, pang_after, points_after \
             FROM caddie_part_purchases WHERE operation_id = $1",
        )
        .bind(request.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?
        {
            let account: i64 = row.try_get("account_id").map_err(repository_db_error)?;
            if account != request.account_id.get() {
                return Err(RepositoryError::CorruptData);
            }
            let outcome = bought(
                row.try_get("caddie_inventory_id")
                    .map_err(repository_db_error)?,
                row.try_get("parts_until").map_err(repository_db_error)?,
                row.try_get("pang_after").map_err(repository_db_error)?,
                row.try_get("points_after").map_err(repository_db_error)?,
            )?;
            transaction.commit().await.map_err(repository_db_error)?;
            return Ok(outcome);
        }
        let caddie_id: Option<i64> = sqlx::query_scalar(
            "SELECT e.inventory_item_id FROM caddie_employment e \
             JOIN inventory_items i ON i.account_id = e.account_id AND i.id = e.inventory_item_id \
             WHERE e.account_id = $1 AND i.item_type_id = $2 \
             ORDER BY e.inventory_item_id LIMIT 1 FOR UPDATE OF e",
        )
        .bind(request.account_id.get())
        .bind(i64::from(request.caddie_type_id))
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let Some(caddie_id) = caddie_id else {
            return Ok(CaddiePartOutcome::NoCaddie);
        };
        let balances =
            sqlx::query("SELECT pang, points FROM profiles WHERE account_id = $1 FOR UPDATE")
                .bind(request.account_id.get())
                .fetch_one(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
        let mut pang: i64 = balances.try_get("pang").map_err(repository_db_error)?;
        let mut points: i64 = balances.try_get("points").map_err(repository_db_error)?;
        let (balance, currency) = match request.currency {
            ShopCurrency::Pang => (&mut pang, "pang"),
            ShopCurrency::Cookie => (&mut points, "cookie"),
        };
        if *balance < cost {
            return Ok(CaddiePartOutcome::Insufficient);
        }
        *balance -= cost;
        sqlx::query(
            "UPDATE profiles SET pang = $2, points = $3, updated_at = now() WHERE account_id = $1",
        )
        .bind(request.account_id.get())
        .bind(pang)
        .bind(points)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let parts_until: DateTime<Utc> = sqlx::query_scalar(
            "UPDATE caddie_employment SET \
               parts_until = CASE WHEN parts_type_id = $3 \
                                  THEN GREATEST(parts_until, now()) ELSE now() END \
                             + make_interval(days => $4), \
               parts_type_id = $3, updated_at = now() \
             WHERE account_id = $1 AND inventory_item_id = $2 RETURNING parts_until",
        )
        .bind(request.account_id.get())
        .bind(caddie_id)
        .bind(i64::from(request.parts_type_id))
        .bind(i32::from(request.days))
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        sqlx::query(
            "INSERT INTO caddie_part_purchases \
             (operation_id, account_id, caddie_inventory_id, parts_type_id, days, currency, cost, \
              parts_until, pang_after, points_after) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(caddie_id)
        .bind(i64::from(request.parts_type_id))
        .bind(i32::from(request.days))
        .bind(currency)
        .bind(cost)
        .bind(parts_until)
        .bind(pang)
        .bind(points)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        bought(caddie_id, parts_until, pang, points)
    }

    /// Adds one match's experience to the account's equipped caddie, once per match.
    pub(crate) async fn grant_caddie_experience_inner(
        &self,
        match_id: MatchId,
        account_id: AccountId,
        experience: u64,
    ) -> Result<Option<CaddieExperienceGranted>, RepositoryError> {
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT caddie_inventory_id, level_after, experience_after \
             FROM caddie_experience_grants WHERE match_id = $1 AND account_id = $2",
        )
        .bind(match_id.get())
        .bind(account_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?
        {
            let granted = granted(
                row.try_get("caddie_inventory_id")
                    .map_err(repository_db_error)?,
                row.try_get("level_after").map_err(repository_db_error)?,
                row.try_get("experience_after")
                    .map_err(repository_db_error)?,
            )?;
            transaction.commit().await.map_err(repository_db_error)?;
            return Ok(Some(granted));
        }
        let equipped = sqlx::query(
            "SELECT e.inventory_item_id, e.level, e.experience FROM player_equipment_slots s \
             JOIN caddie_employment e \
               ON e.account_id = s.account_id AND e.inventory_item_id = s.inventory_item_id \
             WHERE s.account_id = $1 AND s.slot_family = 'caddie' FOR UPDATE OF e",
        )
        .bind(account_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let Some(equipped) = equipped else {
            return Ok(None);
        };
        let caddie_id: i64 = equipped
            .try_get("inventory_item_id")
            .map_err(repository_db_error)?;
        let level: i16 = equipped.try_get("level").map_err(repository_db_error)?;
        let current: i64 = equipped
            .try_get("experience")
            .map_err(repository_db_error)?;
        let (level, current) = add_caddie_experience(
            u8::try_from(level).map_err(|_| RepositoryError::CorruptData)?,
            u32::try_from(current).map_err(|_| RepositoryError::CorruptData)?,
            experience,
        );
        sqlx::query(
            "UPDATE caddie_employment SET level = $3, experience = $4, updated_at = now() \
             WHERE account_id = $1 AND inventory_item_id = $2",
        )
        .bind(account_id.get())
        .bind(caddie_id)
        .bind(i16::from(level))
        .bind(i64::from(current))
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        sqlx::query(
            "INSERT INTO caddie_experience_grants \
             (match_id, account_id, caddie_inventory_id, experience, level_after, experience_after) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(match_id.get())
        .bind(account_id.get())
        .bind(caddie_id)
        .bind(i64::try_from(experience).unwrap_or(i64::MAX))
        .bind(i16::from(level))
        .bind(i64::from(current))
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(Some(granted(
            caddie_id,
            i16::from(level),
            i64::from(current),
        )?))
    }
}

fn bought(
    caddie_id: i64,
    parts_until: DateTime<Utc>,
    pang: i64,
    points: i64,
) -> Result<CaddiePartOutcome, RepositoryError> {
    Ok(CaddiePartOutcome::Bought {
        caddie_id: InventoryItemId::new(caddie_id).map_err(|_| RepositoryError::CorruptData)?,
        parts_until: parts_until.into(),
        pang_balance: u64::try_from(pang).map_err(|_| RepositoryError::CorruptData)?,
        points_balance: u64::try_from(points).map_err(|_| RepositoryError::CorruptData)?,
    })
}

fn granted(
    caddie_id: i64,
    level: i16,
    experience: i64,
) -> Result<CaddieExperienceGranted, RepositoryError> {
    Ok(CaddieExperienceGranted {
        caddie_id: InventoryItemId::new(caddie_id).map_err(|_| RepositoryError::CorruptData)?,
        level: u8::try_from(level).map_err(|_| RepositoryError::CorruptData)?,
        experience: u32::try_from(experience).map_err(|_| RepositoryError::CorruptData)?,
    })
}
