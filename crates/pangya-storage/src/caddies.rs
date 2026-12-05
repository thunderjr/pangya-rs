//! PostgreSQL persistence for caddie employment (issue #19).
//!
//! The lifecycle follows SuperSS-Dev: a monthly caddie is employed for thirty days from its
//! purchase (`Game Server/GAME/item_manager.cpp:477-488`, `:1005-1018`), goes on holiday and
//! comes off its owner when the month ends (`Game Server/SESSION/player_manager.cpp:395-425`),
//! and paying its fee employs it for thirty days from the payment
//! (`Game Server/GAME/channel.cpp:5675-5776`). Every operation is one transaction under the
//! account lock.

use super::*;
use pangya_domain::{CADDIE_EMPLOYMENT_DAYS, CaddieFeeOutcome, InventoryItemId, OwnedCaddie};

type CaddieRow = (i64, i64, bool, Option<DateTime<Utc>>, bool, i16, i64);

const CADDIE_COLUMNS: &str = "e.inventory_item_id, i.item_type_id, e.monthly, e.employed_until, \
     e.holiday_notice, e.level, e.experience";

fn caddie(row: CaddieRow) -> Result<OwnedCaddie, RepositoryError> {
    let (id, type_id, monthly, employed_until, holiday_notice, level, experience) = row;
    Ok(OwnedCaddie {
        id: InventoryItemId::new(id).map_err(|_| RepositoryError::CorruptData)?,
        type_id: u32::try_from(type_id).map_err(|_| RepositoryError::CorruptData)?,
        monthly,
        employed_until: employed_until.map(Into::into),
        holiday_notice,
        level: u8::try_from(level).map_err(|_| RepositoryError::CorruptData)?,
        experience: u32::try_from(experience).map_err(|_| RepositoryError::CorruptData)?,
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
}
