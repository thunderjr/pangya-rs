//! Part rentals (issue #26).

use pangya_domain::{EconomyCommit, EconomyError, RentalChange, RentalChangeKind, RentalChanged};

use super::*;
use crate::economy::{
    economy_db_error, lock_economy_account, lock_operation, lock_profile_pang,
    validate_operation_id,
};

impl PgRepository {
    /// Rents a part for `days`, or extends an owned rental to `days` from now, charging the
    /// part's rental price first; replays the committed result for the same operation key.
    ///
    /// SuperSS rents for seven days (`GAME/item_manager.cpp:259-266`) and extends to seven days
    /// from the moment of extending (`GAME/channel.cpp:6715`). It moves the end date before
    /// charging, so a player short of Pang still gets the extension (`:6721-6730`,
    /// `TYPE/player_info.cpp:1686-1687`); here an unaffordable change refuses first. K4T refuses
    /// to rent a part the player already owns (`Functions/GameShopCoreSystem.cs:125-158`).
    pub(crate) async fn change_rental_economy(
        &self,
        request: RentalChange,
    ) -> Result<EconomyCommit<RentalChanged>, EconomyError> {
        validate_operation_id(request.operation_id)?;
        let cost = i64::try_from(request.pang_cost).map_err(|_| EconomyError::Invalid)?;
        if cost <= 0 || request.days == 0 {
            return Err(EconomyError::Invalid);
        }
        let command = match request.kind {
            RentalChangeKind::Rent(_) => "rent",
            RentalChangeKind::Extend(_) => "extend",
        };
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        lock_operation(&mut transaction, request.operation_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT account_id, command, inventory_id, item_type_id, pang_cost, pang_after, \
                    expires_at FROM rental_operations WHERE operation_id = $1",
        )
        .bind(request.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        {
            let get = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
            let stored: String = row.try_get("command").map_err(economy_db_error)?;
            if get("account_id")? != request.account_id.get() || stored != command {
                return Err(EconomyError::IdempotencyDrift);
            }
            let expires: DateTime<Utc> = row.try_get("expires_at").map_err(economy_db_error)?;
            let result = changed(
                get("inventory_id")?,
                get("item_type_id")?,
                expires,
                get("pang_cost")?,
                get("pang_after")?,
            )?;
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(EconomyCommit::Replayed(result));
        }
        lock_economy_account(&mut transaction, request.account_id).await?;
        let pang = lock_profile_pang(&mut transaction, request.account_id).await?;
        let pang_after = pang
            .checked_sub(cost)
            .ok_or(EconomyError::InsufficientPang)?;
        if pang_after < 0 {
            return Err(EconomyError::InsufficientPang);
        }
        let days = i32::from(request.days);
        let (inventory_id, item_type_id, expires): (i64, i64, DateTime<Utc>) = match request.kind {
            RentalChangeKind::Rent(type_id) => {
                let type_id = i64::from(type_id.get());
                let owned: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM inventory_items \
                                    WHERE account_id = $1 AND item_type_id = $2 \
                                      AND (expires_at IS NULL OR expires_at > now()))",
                )
                .bind(request.account_id.get())
                .bind(type_id)
                .fetch_one(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
                if owned {
                    return Err(EconomyError::Incompatible);
                }
                let row = sqlx::query(
                    "INSERT INTO inventory_items \
                     (account_id, item_type_id, starter_key, quantity, inventory_class, expires_at, \
                      time_flag, timed_from) \
                     VALUES ($1, $2, $3, 1, 'character_part', now() + make_interval(days => $4), \
                             96, now()) \
                     RETURNING id, expires_at",
                )
                .bind(request.account_id.get())
                .bind(type_id)
                .bind(format!("rental.{}", request.operation_id.get().simple()))
                .bind(days)
                .fetch_one(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
                (
                    row.try_get("id").map_err(economy_db_error)?,
                    type_id,
                    row.try_get("expires_at").map_err(economy_db_error)?,
                )
            }
            RentalChangeKind::Extend(inventory_id) => {
                let row = sqlx::query(
                    "UPDATE inventory_items \
                     SET expires_at = now() + make_interval(days => $3), time_flag = 96, \
                         timed_from = now(), updated_at = now() \
                     WHERE account_id = $1 AND id = $2 AND inventory_class = 'character_part' \
                       AND expires_at IS NOT NULL \
                     RETURNING item_type_id, expires_at",
                )
                .bind(request.account_id.get())
                .bind(inventory_id.get())
                .bind(days)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(economy_db_error)?
                .ok_or(EconomyError::NotOwned)?;
                (
                    inventory_id.get(),
                    row.try_get("item_type_id").map_err(economy_db_error)?,
                    row.try_get("expires_at").map_err(economy_db_error)?,
                )
            }
        };
        sqlx::query("UPDATE profiles SET pang = $2, updated_at = now() WHERE account_id = $1")
            .bind(request.account_id.get())
            .bind(pang_after)
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
        sqlx::query(
            "INSERT INTO rental_operations \
             (operation_id, account_id, command, inventory_id, item_type_id, pang_cost, \
              pang_after, expires_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(command)
        .bind(inventory_id)
        .bind(item_type_id)
        .bind(cost)
        .bind(pang_after)
        .bind(expires)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(EconomyCommit::Committed(changed(
            inventory_id,
            item_type_id,
            expires,
            cost,
            pang_after,
        )?))
    }
}

fn changed(
    inventory_id: i64,
    item_type_id: i64,
    expires: DateTime<Utc>,
    cost: i64,
    pang_after: i64,
) -> Result<RentalChanged, EconomyError> {
    Ok(RentalChanged {
        inventory_id: InventoryItemId::new(inventory_id).map_err(|_| EconomyError::CorruptData)?,
        item_type_id: ItemTypeId::try_from(item_type_id).map_err(|_| EconomyError::CorruptData)?,
        expires_at: expires.into(),
        pang_cost: u64::try_from(cost).map_err(|_| EconomyError::CorruptData)?,
        pang_balance: u64::try_from(pang_after).map_err(|_| EconomyError::CorruptData)?,
    })
}
