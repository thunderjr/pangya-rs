//! The locker (issue #6): password, entry mode and stored Pang.
//!
//! SuperSS keeps these in `pangya_dolfini_locker` and moves Pang by updating the locker and the
//! wallet in two separate writes (`Game Server/GAME/channel.cpp:14524-14597`); here a move is one
//! transaction, recorded so a replayed frame returns the same balances.

use pangya_domain::{
    EconomyCommit, EconomyError, LockerItem, LockerItemDirection, LockerItemMove, LockerPangMove,
    LockerPangMoved, LockerPassword, LockerState,
};

use super::*;
use crate::economy::{
    economy_db_error, lock_economy_account, lock_operation, lock_profile_pang,
    validate_operation_id,
};

fn to_u64(value: i64) -> Result<u64, EconomyError> {
    u64::try_from(value).map_err(|_| EconomyError::CorruptData)
}

impl PgRepository {
    pub(crate) async fn locker_state_inner(
        &self,
        account_id: AccountId,
    ) -> Result<LockerState, EconomyError> {
        let Some(row) = sqlx::query(
            "SELECT password_salt, password_hash, entry_mode, pang FROM lockers \
             WHERE account_id = $1",
        )
        .bind(account_id.get())
        .fetch_optional(&self.pool)
        .await
        .map_err(economy_db_error)?
        else {
            return Ok(LockerState::default());
        };
        let salt: Option<Vec<u8>> = row.try_get("password_salt").map_err(economy_db_error)?;
        let hash: Option<Vec<u8>> = row.try_get("password_hash").map_err(economy_db_error)?;
        let password = match (salt, hash) {
            (Some(salt), Some(hash)) => Some(LockerPassword {
                salt: salt.try_into().map_err(|_| EconomyError::CorruptData)?,
                hash: hash.try_into().map_err(|_| EconomyError::CorruptData)?,
            }),
            (None, None) => None,
            _ => return Err(EconomyError::CorruptData),
        };
        let entry_mode: i16 = row.try_get("entry_mode").map_err(economy_db_error)?;
        Ok(LockerState {
            password,
            entry_mode: u8::try_from(entry_mode).map_err(|_| EconomyError::CorruptData)?,
            pang: to_u64(row.try_get("pang").map_err(economy_db_error)?)?,
        })
    }

    pub(crate) async fn set_locker_password_inner(
        &self,
        account_id: AccountId,
        password: LockerPassword,
    ) -> Result<(), EconomyError> {
        sqlx::query(
            "INSERT INTO lockers (account_id, password_salt, password_hash) VALUES ($1, $2, $3) \
             ON CONFLICT (account_id) DO UPDATE SET password_salt = EXCLUDED.password_salt, \
                 password_hash = EXCLUDED.password_hash, updated_at = now()",
        )
        .bind(account_id.get())
        .bind(password.salt.as_slice())
        .bind(password.hash.as_slice())
        .execute(&self.pool)
        .await
        .map_err(economy_db_error)?;
        Ok(())
    }

    pub(crate) async fn set_locker_entry_mode_inner(
        &self,
        account_id: AccountId,
        mode: u8,
    ) -> Result<(), EconomyError> {
        sqlx::query(
            "INSERT INTO lockers (account_id, entry_mode) VALUES ($1, $2) \
             ON CONFLICT (account_id) DO UPDATE SET entry_mode = EXCLUDED.entry_mode, \
                 updated_at = now()",
        )
        .bind(account_id.get())
        .bind(i16::from(mode))
        .execute(&self.pool)
        .await
        .map_err(economy_db_error)?;
        Ok(())
    }

    pub(crate) async fn move_locker_pang_inner(
        &self,
        request: LockerPangMove,
    ) -> Result<EconomyCommit<LockerPangMoved>, EconomyError> {
        validate_operation_id(request.operation_id)?;
        let amount = i64::try_from(request.amount)
            .ok()
            .filter(|amount| *amount > 0)
            .ok_or(EconomyError::Invalid)?;
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        lock_operation(&mut transaction, request.operation_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT account_id, deposit, amount, pang_after, locker_pang_after \
             FROM locker_pang_moves WHERE operation_id = $1",
        )
        .bind(request.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        {
            let get = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
            let deposit: bool = row.try_get("deposit").map_err(economy_db_error)?;
            if get("account_id")? != request.account_id.get()
                || deposit != request.deposit
                || get("amount")? != amount
            {
                return Err(EconomyError::IdempotencyDrift);
            }
            let moved = LockerPangMoved {
                pang: to_u64(get("pang_after")?)?,
                locker_pang: to_u64(get("locker_pang_after")?)?,
            };
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(EconomyCommit::Replayed(moved));
        }
        lock_economy_account(&mut transaction, request.account_id).await?;
        let pang = lock_profile_pang(&mut transaction, request.account_id).await?;
        sqlx::query("INSERT INTO lockers (account_id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(request.account_id.get())
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
        let locker_pang: i64 =
            sqlx::query_scalar("SELECT pang FROM lockers WHERE account_id = $1 FOR UPDATE")
                .bind(request.account_id.get())
                .fetch_one(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
        let (pang_after, locker_after) = if request.deposit {
            if pang < amount {
                return Err(EconomyError::InsufficientPang);
            }
            let locker_after = locker_pang
                .checked_add(amount)
                .ok_or(EconomyError::ArithmeticOverflow)?;
            (pang - amount, locker_after)
        } else {
            if locker_pang < amount {
                return Err(EconomyError::InsufficientPang);
            }
            let pang_after = pang
                .checked_add(amount)
                .ok_or(EconomyError::ArithmeticOverflow)?;
            (pang_after, locker_pang - amount)
        };
        sqlx::query("UPDATE profiles SET pang = $2, updated_at = now() WHERE account_id = $1")
            .bind(request.account_id.get())
            .bind(pang_after)
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
        sqlx::query("UPDATE lockers SET pang = $2, updated_at = now() WHERE account_id = $1")
            .bind(request.account_id.get())
            .bind(locker_after)
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
        sqlx::query(
            "INSERT INTO locker_pang_moves \
             (operation_id, account_id, deposit, amount, pang_after, locker_pang_after) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(request.deposit)
        .bind(amount)
        .bind(pang_after)
        .bind(locker_after)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(EconomyCommit::Committed(LockerPangMoved {
            pang: to_u64(pang_after)?,
            locker_pang: to_u64(locker_after)?,
        }))
    }
}

/// Most items one deposit or withdrawal moves.
const MAX_ITEM_MOVE: usize = 64;

fn locker_item(
    index: i64,
    inventory_id: i64,
    type_id: i64,
    quantity: i64,
) -> Result<LockerItem, EconomyError> {
    Ok(LockerItem {
        index,
        inventory_id: InventoryItemId::new(inventory_id).map_err(|_| EconomyError::CorruptData)?,
        item_type_id: ItemTypeId::try_from(type_id).map_err(|_| EconomyError::CorruptData)?,
        quantity: u32::try_from(quantity).map_err(|_| EconomyError::CorruptData)?,
    })
}

impl PgRepository {
    pub(crate) async fn locker_items_inner(
        &self,
        account_id: AccountId,
    ) -> Result<Vec<LockerItem>, EconomyError> {
        sqlx::query(
            "SELECT id, inventory_id, item_type_id, quantity FROM locker_items \
             WHERE account_id = $1 ORDER BY id DESC",
        )
        .bind(account_id.get())
        .fetch_all(&self.pool)
        .await
        .map_err(economy_db_error)?
        .iter()
        .map(|row| {
            let get = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
            locker_item(
                get("id")?,
                get("inventory_id")?,
                get("item_type_id")?,
                get("quantity")?,
            )
        })
        .collect()
    }

    /// Moves items between the inventory and the locker for client `0x00CE`/`0x00CF`, all or
    /// none. SuperSS moves them one at a time and keeps the ones moved before a failure
    /// (`Game Server/GAME/channel.cpp:14612-14717`).
    pub(crate) async fn move_locker_items_inner(
        &self,
        request: LockerItemMove,
    ) -> Result<EconomyCommit<Vec<LockerItem>>, EconomyError> {
        validate_operation_id(request.operation_id)?;
        let (deposit, keys): (bool, Vec<i64>) = match &request.direction {
            LockerItemDirection::Deposit(ids) => (true, ids.iter().map(|id| id.get()).collect()),
            LockerItemDirection::Withdraw(indexes) => (false, indexes.clone()),
        };
        let mut unique = keys.clone();
        unique.sort_unstable();
        unique.dedup();
        if keys.is_empty() || keys.len() > MAX_ITEM_MOVE || unique.len() != keys.len() {
            return Err(EconomyError::Invalid);
        }
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        lock_operation(&mut transaction, request.operation_id).await?;
        if let Some(row) =
            sqlx::query("SELECT account_id, deposit FROM locker_item_moves WHERE operation_id = $1")
                .bind(request.operation_id.get())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(economy_db_error)?
        {
            let account: i64 = row.try_get("account_id").map_err(economy_db_error)?;
            let stored_deposit: bool = row.try_get("deposit").map_err(economy_db_error)?;
            if account != request.account_id.get() || stored_deposit != deposit {
                return Err(EconomyError::IdempotencyDrift);
            }
            let moved = sqlx::query(
                "SELECT locker_index, inventory_id, item_type_id, quantity \
                 FROM locker_item_move_rows WHERE operation_id = $1 ORDER BY ordinal",
            )
            .bind(request.operation_id.get())
            .fetch_all(&mut *transaction)
            .await
            .map_err(economy_db_error)?
            .iter()
            .map(|row| {
                let get = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
                locker_item(
                    get("locker_index")?,
                    get("inventory_id")?,
                    get("item_type_id")?,
                    get("quantity")?,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(EconomyCommit::Replayed(moved));
        }
        lock_economy_account(&mut transaction, request.account_id).await?;
        sqlx::query(
            "INSERT INTO locker_item_moves (operation_id, account_id, deposit) VALUES ($1, $2, $3)",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(deposit)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        let mut moved = Vec::with_capacity(keys.len());
        for (ordinal, key) in keys.iter().enumerate() {
            let item = if deposit {
                self.deposit_one(&mut transaction, request.account_id, *key)
                    .await?
            } else {
                self.withdraw_one(&mut transaction, request.account_id, *key)
                    .await?
            };
            sqlx::query(
                "INSERT INTO locker_item_move_rows \
                 (operation_id, ordinal, locker_index, inventory_id, item_type_id, quantity) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(request.operation_id.get())
            .bind(i16::try_from(ordinal).map_err(|_| EconomyError::Invalid)?)
            .bind(item.index)
            .bind(item.inventory_id.get())
            .bind(i64::from(item.item_type_id.get()))
            .bind(i64::from(item.quantity))
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
            moved.push(item);
        }
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(EconomyCommit::Committed(moved))
    }

    async fn deposit_one(
        &self,
        transaction: &mut Transaction<'_, Postgres>,
        account_id: AccountId,
        inventory_id: i64,
    ) -> Result<LockerItem, EconomyError> {
        let row = sqlx::query(
            "SELECT item_type_id, starter_key, quantity, durability, expires_at, inventory_class, \
                    created_at \
             FROM inventory_items WHERE account_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(account_id.get())
        .bind(inventory_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(economy_db_error)?
        .ok_or(EconomyError::NotOwned)?;
        let class: String = row.try_get("inventory_class").map_err(economy_db_error)?;
        if class != "character_part" {
            return Err(EconomyError::Incompatible);
        }
        let worn: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM character_part_slots \
                            WHERE account_id = $1 AND inventory_item_id = $2)",
        )
        .bind(account_id.get())
        .bind(inventory_id)
        .fetch_one(&mut **transaction)
        .await
        .map_err(economy_db_error)?;
        if worn {
            return Err(EconomyError::VersionConflict);
        }
        let type_id: i64 = row.try_get("item_type_id").map_err(economy_db_error)?;
        let quantity: i64 = row.try_get("quantity").map_err(economy_db_error)?;
        let index: i64 = sqlx::query_scalar(
            "INSERT INTO locker_items (account_id, inventory_id, item_type_id, starter_key, \
                 quantity, durability, expires_at, inventory_class, item_created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id",
        )
        .bind(account_id.get())
        .bind(inventory_id)
        .bind(type_id)
        .bind(
            row.try_get::<String, _>("starter_key")
                .map_err(economy_db_error)?,
        )
        .bind(quantity)
        .bind(
            row.try_get::<Option<i64>, _>("durability")
                .map_err(economy_db_error)?,
        )
        .bind(
            row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("expires_at")
                .map_err(economy_db_error)?,
        )
        .bind(&class)
        .bind(
            row.try_get::<chrono::DateTime<chrono::Utc>, _>("created_at")
                .map_err(economy_db_error)?,
        )
        .fetch_one(&mut **transaction)
        .await
        .map_err(economy_db_error)?;
        sqlx::query("DELETE FROM inventory_items WHERE account_id = $1 AND id = $2")
            .bind(account_id.get())
            .bind(inventory_id)
            .execute(&mut **transaction)
            .await
            .map_err(economy_db_error)?;
        locker_item(index, inventory_id, type_id, quantity)
    }

    async fn withdraw_one(
        &self,
        transaction: &mut Transaction<'_, Postgres>,
        account_id: AccountId,
        index: i64,
    ) -> Result<LockerItem, EconomyError> {
        let row = sqlx::query(
            "DELETE FROM locker_items WHERE account_id = $1 AND id = $2 \
             RETURNING inventory_id, item_type_id, starter_key, quantity, durability, \
                       expires_at, inventory_class, item_created_at",
        )
        .bind(account_id.get())
        .bind(index)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(economy_db_error)?
        .ok_or(EconomyError::NotOwned)?;
        let inventory_id: i64 = row.try_get("inventory_id").map_err(economy_db_error)?;
        let type_id: i64 = row.try_get("item_type_id").map_err(economy_db_error)?;
        let quantity: i64 = row.try_get("quantity").map_err(economy_db_error)?;
        sqlx::query(
            "INSERT INTO inventory_items (id, account_id, item_type_id, starter_key, quantity, \
                 durability, expires_at, inventory_class, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(inventory_id)
        .bind(account_id.get())
        .bind(type_id)
        .bind(
            row.try_get::<String, _>("starter_key")
                .map_err(economy_db_error)?,
        )
        .bind(quantity)
        .bind(
            row.try_get::<Option<i64>, _>("durability")
                .map_err(economy_db_error)?,
        )
        .bind(
            row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("expires_at")
                .map_err(economy_db_error)?,
        )
        .bind(
            row.try_get::<String, _>("inventory_class")
                .map_err(economy_db_error)?,
        )
        .bind(
            row.try_get::<chrono::DateTime<chrono::Utc>, _>("item_created_at")
                .map_err(economy_db_error)?,
        )
        .execute(&mut **transaction)
        .await
        .map_err(economy_db_error)?;
        locker_item(index, inventory_id, type_id, quantity)
    }
}
