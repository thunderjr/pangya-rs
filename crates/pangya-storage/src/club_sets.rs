//! PostgreSQL persistence for club set progression (issue #18).
//!
//! Stat upgrades follow SuperSS-Dev `channel::requestClubSetStatsUpdate`
//! (`Game Server/GAME/channel.cpp:8406-8505`): an upgrade debits the `Enchant.iff` price of the
//! next level, a downgrade is free. Each change is one transaction under the account lock,
//! recorded under its retail operation id so a replayed frame returns the stored result.

use super::*;
use pangya_domain::{
    CHARACTER_STAT_COUNT, ClubSetProgress, ClubSetWorkshop, ClubStatChange, ClubStatOutcome,
};

type ProgressRow = (i64, Vec<i16>, i16, Vec<i16>, i32, i32, i32, i32);

fn progress(row: ProgressRow) -> Result<ClubSetProgress, RepositoryError> {
    let (inventory_id, stats, flag, workshop_stats, mastery, recovery, level, rank) = row;
    let mut levels = [0_u8; CHARACTER_STAT_COUNT];
    let mut gains = [0_i16; CHARACTER_STAT_COUNT];
    if stats.len() != CHARACTER_STAT_COUNT || workshop_stats.len() != CHARACTER_STAT_COUNT {
        return Err(RepositoryError::CorruptData);
    }
    for (index, value) in stats.into_iter().enumerate() {
        levels[index] = u8::try_from(value).map_err(|_| RepositoryError::CorruptData)?;
    }
    for (index, value) in workshop_stats.into_iter().enumerate() {
        gains[index] = value;
    }
    Ok(ClubSetProgress {
        inventory_id,
        stats: levels,
        workshop: ClubSetWorkshop {
            flag,
            stats: gains,
            mastery,
            recovery,
            level,
            rank,
        },
    })
}

impl PgRepository {
    pub(crate) async fn load_club_sets_inner(
        &self,
        account_id: AccountId,
    ) -> Result<Vec<ClubSetProgress>, RepositoryError> {
        let rows: Vec<ProgressRow> = sqlx::query_as(
            "SELECT i.id, COALESCE(p.stats, '{0,0,0,0,0}'::SMALLINT[]), \
                    COALESCE(p.workshop_flag, 0::SMALLINT), \
                    COALESCE(p.workshop_stats, '{0,0,0,0,0}'::SMALLINT[]), \
                    COALESCE(p.workshop_mastery, 0), COALESCE(p.workshop_recovery, 0), \
                    COALESCE(p.workshop_level, 0), COALESCE(p.workshop_rank, 0) \
             FROM inventory_items i \
             LEFT JOIN club_set_progress p \
               ON p.account_id = i.account_id AND p.inventory_item_id = i.id \
             WHERE i.account_id = $1 AND i.inventory_class IN ('club_set', 'legacy') \
             ORDER BY i.id",
        )
        .bind(account_id.get())
        .fetch_all(&self.pool)
        .await
        .map_err(repository_db_error)?;
        rows.into_iter().map(progress).collect()
    }

    pub(crate) async fn change_club_stat_inner(
        &self,
        change: ClubStatChange,
    ) -> Result<ClubStatOutcome, RepositoryError> {
        let account = change.account_id.get();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, change.account_id).await?;
        let stored: Option<(i64, i16, i64, i64)> = sqlx::query_as(
            "SELECT account_id, level_after, pang_cost, result_pang_balance \
             FROM club_set_stat_operations WHERE operation_id = $1",
        )
        .bind(change.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if let Some((owner, level_after, pang_cost, balance)) = stored {
            if owner != account {
                return Ok(ClubStatOutcome::Refused);
            }
            transaction.commit().await.map_err(repository_db_error)?;
            return Ok(ClubStatOutcome::Changed {
                level_after: u8::try_from(level_after).map_err(|_| RepositoryError::CorruptData)?,
                pang_cost: u64::try_from(pang_cost).map_err(|_| RepositoryError::CorruptData)?,
                pang_balance: u64::try_from(balance).map_err(|_| RepositoryError::CorruptData)?,
            });
        }
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM inventory_items WHERE account_id = $1 AND id = $2 \
             AND inventory_class IN ('club_set', 'legacy'))",
        )
        .bind(account)
        .bind(change.inventory_id.get())
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if !owned {
            return Ok(ClubStatOutcome::Refused);
        }
        sqlx::query(
            "INSERT INTO club_set_progress (inventory_item_id, account_id) VALUES ($2, $1) \
             ON CONFLICT (inventory_item_id) DO NOTHING",
        )
        .bind(account)
        .bind(change.inventory_id.get())
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let stats: Vec<i16> = sqlx::query_scalar(
            "SELECT stats FROM club_set_progress \
             WHERE account_id = $1 AND inventory_item_id = $2 FOR UPDATE",
        )
        .bind(account)
        .bind(change.inventory_id.get())
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let index = change.stat.index();
        let current = *stats.get(index).ok_or(RepositoryError::CorruptData)?;
        if current != i16::from(change.expected_level) {
            return Ok(ClubStatOutcome::Refused);
        }
        let after = if change.upgrade {
            current + 1
        } else {
            current - 1
        };
        if !(0..=255).contains(&after) {
            return Ok(ClubStatOutcome::Refused);
        }
        let cost = if change.upgrade {
            i64::try_from(change.pang_cost).map_err(|_| RepositoryError::CorruptData)?
        } else {
            0
        };
        let pang: i64 =
            sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id = $1 FOR UPDATE")
                .bind(account)
                .fetch_one(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
        if pang < cost {
            return Ok(ClubStatOutcome::Refused);
        }
        let balance = pang - cost;
        sqlx::query("UPDATE profiles SET pang = $2, updated_at = now() WHERE account_id = $1")
            .bind(account)
            .bind(balance)
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        sqlx::query(
            "UPDATE club_set_progress SET stats[$3] = $4, updated_at = now() \
             WHERE account_id = $1 AND inventory_item_id = $2",
        )
        .bind(account)
        .bind(change.inventory_id.get())
        // SQL arrays are one-based.
        .bind(i32::try_from(index + 1).map_err(|_| RepositoryError::CorruptData)?)
        .bind(after)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        sqlx::query(
            "INSERT INTO club_set_stat_operations \
             (operation_id, account_id, inventory_item_id, direction, stat, level_after, \
              pang_cost, result_pang_balance) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(change.operation_id.get())
        .bind(account)
        .bind(change.inventory_id.get())
        .bind(if change.upgrade {
            "upgrade"
        } else {
            "downgrade"
        })
        .bind(i16::try_from(index).map_err(|_| RepositoryError::CorruptData)?)
        .bind(after)
        .bind(cost)
        .bind(balance)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(ClubStatOutcome::Changed {
            level_after: u8::try_from(after).map_err(|_| RepositoryError::CorruptData)?,
            pang_cost: u64::try_from(cost).map_err(|_| RepositoryError::CorruptData)?,
            pang_balance: u64::try_from(balance).map_err(|_| RepositoryError::CorruptData)?,
        })
    }
}
