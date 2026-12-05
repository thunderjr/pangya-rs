//! The locker (issue #6): password, entry mode and stored Pang.
//!
//! SuperSS keeps these in `pangya_dolfini_locker` and moves Pang by updating the locker and the
//! wallet in two separate writes (`Game Server/GAME/channel.cpp:14524-14597`); here a move is one
//! transaction, recorded so a replayed frame returns the same balances.

use pangya_domain::{
    EconomyCommit, EconomyError, LockerPangMove, LockerPangMoved, LockerPassword, LockerState,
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
