//! Item buffs (issue #26, client `0x00D8`).

use pangya_domain::{ActiveItemBuff, EconomyCommit, EconomyError, ItemBuffUse, ItemBuffUsed};

use super::*;
use crate::economy::{
    economy_db_error, lock_economy_account, lock_operation, validate_operation_id,
};

impl PgRepository {
    /// Takes one of the item out of its stack and starts its buff, or adds the item's minutes
    /// to the end of the buff it is already running; replays the committed result for the same
    /// operation key.
    ///
    /// SuperSS removes the item first (`GAME/channel.cpp:13372-13388`), then extends a running
    /// buff of the same item from `max(now, end)` and keeps its start (`:13409-13417`), or
    /// inserts a new one running from now (`:13429-13447`). Its in-memory list drops a buff
    /// once it ends (`SESSION/player_manager.cpp:326-347`), so an ended buff starts afresh.
    pub(crate) async fn use_item_buff_economy(
        &self,
        request: ItemBuffUse,
    ) -> Result<EconomyCommit<ItemBuffUsed>, EconomyError> {
        validate_operation_id(request.operation_id)?;
        let minutes = i32::try_from(request.minutes).map_err(|_| EconomyError::Invalid)?;
        let kind = i32::try_from(request.kind).map_err(|_| EconomyError::Invalid)?;
        let percent = i32::try_from(request.percent).map_err(|_| EconomyError::Invalid)?;
        if minutes <= 0 {
            return Err(EconomyError::Invalid);
        }
        let type_id = i64::from(request.item_type_id.get());
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        lock_operation(&mut transaction, request.operation_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT account_id, item_inventory_id, item_type_id, item_quantity_after, kind, \
                    percent, started_at, expires_at \
             FROM item_buff_uses WHERE operation_id = $1",
        )
        .bind(request.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        {
            let get = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
            if get("account_id")? != request.account_id.get() || get("item_type_id")? != type_id {
                return Err(EconomyError::IdempotencyDrift);
            }
            let result = used(
                get("item_inventory_id")?,
                get("item_quantity_after")?,
                buff(
                    type_id,
                    row.try_get("kind").map_err(economy_db_error)?,
                    row.try_get("percent").map_err(economy_db_error)?,
                    row.try_get("started_at").map_err(economy_db_error)?,
                    row.try_get("expires_at").map_err(economy_db_error)?,
                )?,
            )?;
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(EconomyCommit::Replayed(result));
        }
        lock_economy_account(&mut transaction, request.account_id).await?;
        let item = sqlx::query(
            "SELECT id, quantity FROM inventory_items \
             WHERE account_id = $1 AND item_type_id = $2 AND inventory_class = 'consumable' \
             ORDER BY id LIMIT 1 FOR UPDATE",
        )
        .bind(request.account_id.get())
        .bind(type_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        .ok_or(EconomyError::NotOwned)?;
        let item_id: i64 = item.try_get("id").map_err(economy_db_error)?;
        let quantity: i64 = item.try_get("quantity").map_err(economy_db_error)?;
        if quantity < 1 {
            return Err(EconomyError::Depleted);
        }
        let after = quantity - 1;
        if after == 0 {
            sqlx::query("DELETE FROM inventory_items WHERE id = $1")
                .bind(item_id)
                .execute(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
        } else {
            sqlx::query(
                "UPDATE inventory_items SET quantity = $2, updated_at = now() WHERE id = $1",
            )
            .bind(item_id)
            .bind(after)
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
        }
        let row = sqlx::query(
            "INSERT INTO item_buffs (account_id, item_type_id, kind, percent, started_at, expires_at) \
             VALUES ($1, $2, $3, $4, now(), now() + make_interval(mins => $5)) \
             ON CONFLICT (account_id, item_type_id) DO UPDATE SET \
               kind = EXCLUDED.kind, percent = EXCLUDED.percent, \
               started_at = CASE WHEN item_buffs.expires_at > now() \
                                 THEN item_buffs.started_at ELSE now() END, \
               expires_at = GREATEST(item_buffs.expires_at, now()) + make_interval(mins => $5) \
             RETURNING started_at, expires_at",
        )
        .bind(request.account_id.get())
        .bind(type_id)
        .bind(kind)
        .bind(percent)
        .bind(minutes)
        .fetch_one(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        let started: DateTime<Utc> = row.try_get("started_at").map_err(economy_db_error)?;
        let expires: DateTime<Utc> = row.try_get("expires_at").map_err(economy_db_error)?;
        sqlx::query(
            "INSERT INTO item_buff_uses \
             (operation_id, account_id, item_inventory_id, item_type_id, item_quantity_after, \
              kind, percent, started_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(item_id)
        .bind(type_id)
        .bind(after)
        .bind(kind)
        .bind(percent)
        .bind(started)
        .bind(expires)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(EconomyCommit::Committed(used(
            item_id,
            after,
            buff(type_id, kind, percent, started, expires)?,
        )?))
    }

    /// The account's running item buffs, by item.
    pub(crate) async fn active_item_buffs_economy(
        &self,
        account_id: AccountId,
    ) -> Result<Vec<ActiveItemBuff>, EconomyError> {
        let rows = sqlx::query(
            "SELECT item_type_id, kind, percent, started_at, expires_at FROM item_buffs \
             WHERE account_id = $1 AND expires_at > now() ORDER BY item_type_id",
        )
        .bind(account_id.get())
        .fetch_all(&self.pool)
        .await
        .map_err(economy_db_error)?;
        rows.iter()
            .map(|row| {
                buff(
                    row.try_get("item_type_id").map_err(economy_db_error)?,
                    row.try_get("kind").map_err(economy_db_error)?,
                    row.try_get("percent").map_err(economy_db_error)?,
                    row.try_get("started_at").map_err(economy_db_error)?,
                    row.try_get("expires_at").map_err(economy_db_error)?,
                )
            })
            .collect()
    }
}

fn buff(
    item_type_id: i64,
    kind: i32,
    percent: i32,
    started: DateTime<Utc>,
    expires: DateTime<Utc>,
) -> Result<ActiveItemBuff, EconomyError> {
    Ok(ActiveItemBuff {
        item_type_id: ItemTypeId::try_from(item_type_id).map_err(|_| EconomyError::CorruptData)?,
        kind: u32::try_from(kind).map_err(|_| EconomyError::CorruptData)?,
        percent: u32::try_from(percent).map_err(|_| EconomyError::CorruptData)?,
        started_at: started.timestamp(),
        expires_at: expires.timestamp(),
    })
}

fn used(
    inventory_id: i64,
    quantity_after: i64,
    buff: ActiveItemBuff,
) -> Result<ItemBuffUsed, EconomyError> {
    Ok(ItemBuffUsed {
        inventory_id: InventoryItemId::new(inventory_id).map_err(|_| EconomyError::CorruptData)?,
        quantity_after: u32::try_from(quantity_after).map_err(|_| EconomyError::CorruptData)?,
        buff,
    })
}
