//! PostgreSQL persistence for club set progression (issue #18).
//!
//! Stat upgrades follow SuperSS-Dev `channel::requestClubSetStatsUpdate`
//! (`Game Server/GAME/channel.cpp:8406-8505`): an upgrade debits the `Enchant.iff` price of the
//! next level, a downgrade is free. Each change is one transaction under the account lock,
//! recorded under its retail operation id so a replayed frame returns the stored result.

use super::*;
use pangya_domain::{
    CHARACTER_STAT_COUNT, CharacterStat, ClubSetProgress, ClubSetWorkshop, ClubStatChange,
    ClubStatOutcome, ClubWorkshopLevelUp, ClubWorkshopLevelUpOutcome, ClubWorkshopSettle,
    ClubWorkshopSettleOutcome, InventoryItemId, InventoryQuantityChange,
};

const PROGRESS_COLUMNS: &str = "p.inventory_item_id, p.stats, p.workshop_flag, p.workshop_stats, \
     p.workshop_mastery, p.workshop_recovery, p.workshop_level, p.workshop_rank";

fn to_u32(value: i64) -> Result<u32, RepositoryError> {
    u32::try_from(value).map_err(|_| RepositoryError::CorruptData)
}

/// Locks a club set's progress row, creating it at zero first.
async fn lock_progress(
    transaction: &mut Transaction<'_, Postgres>,
    account: i64,
    club: i64,
) -> Result<ClubSetProgress, RepositoryError> {
    sqlx::query(
        "INSERT INTO club_set_progress (inventory_item_id, account_id) VALUES ($2, $1) \
         ON CONFLICT (inventory_item_id) DO NOTHING",
    )
    .bind(account)
    .bind(club)
    .execute(&mut **transaction)
    .await
    .map_err(repository_db_error)?;
    let row: ProgressRow = sqlx::query_as(&format!(
        "SELECT {PROGRESS_COLUMNS} FROM club_set_progress p \
         WHERE p.account_id = $1 AND p.inventory_item_id = $2 FOR UPDATE"
    ))
    .bind(account)
    .bind(club)
    .fetch_one(&mut **transaction)
    .await
    .map_err(repository_db_error)?;
    progress(row)
}

async fn owns_club_set(
    transaction: &mut Transaction<'_, Postgres>,
    account: i64,
    club: i64,
) -> Result<bool, RepositoryError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM inventory_items WHERE account_id = $1 AND id = $2 \
         AND inventory_class IN ('club_set', 'legacy'))",
    )
    .bind(account)
    .bind(club)
    .fetch_one(&mut **transaction)
    .await
    .map_err(repository_db_error)
}

/// Writes one workshop point (`delta` of +1 or -1) and the recovery points spent.
async fn write_workshop_point(
    transaction: &mut Transaction<'_, Postgres>,
    account: i64,
    club: i64,
    stat: CharacterStat,
    delta: i16,
    recovery_delta: i32,
) -> Result<ClubSetWorkshop, RepositoryError> {
    let row: ProgressRow = sqlx::query_as(&format!(
        "UPDATE club_set_progress p SET workshop_stats[$3] = p.workshop_stats[$3] + $4, \
             workshop_recovery = p.workshop_recovery + $5, updated_at = now() \
         WHERE p.account_id = $1 AND p.inventory_item_id = $2 RETURNING {PROGRESS_COLUMNS}"
    ))
    .bind(account)
    .bind(club)
    // SQL arrays are one-based.
    .bind(i32::try_from(stat.index() + 1).map_err(|_| RepositoryError::CorruptData)?)
    .bind(delta)
    .bind(recovery_delta)
    .fetch_one(&mut **transaction)
    .await
    .map_err(repository_db_error)?;
    Ok(progress(row)?.workshop)
}

fn stat_at(index: i16) -> Result<CharacterStat, RepositoryError> {
    usize::try_from(index)
        .ok()
        .and_then(|index| CharacterStat::ALL.get(index).copied())
        .ok_or(RepositoryError::CorruptData)
}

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

    pub(crate) async fn level_up_club_workshop_inner(
        &self,
        level_up: ClubWorkshopLevelUp,
    ) -> Result<ClubWorkshopLevelUpOutcome, RepositoryError> {
        let account = level_up.account_id.get();
        let club = level_up.club_id.get();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, level_up.account_id).await?;
        let stored: Option<(i64, i64, i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT account_id, club_item_id, consumed_item_id, consumed_type_id, \
                    quantity_before, quantity_after \
             FROM club_workshop_level_ups WHERE operation_id = $1",
        )
        .bind(level_up.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if let Some((owner, stored_club, item, type_id, before, after)) = stored {
            if owner != account {
                return Ok(ClubWorkshopLevelUpOutcome::Refused);
            }
            let workshop = lock_progress(&mut transaction, account, stored_club)
                .await?
                .workshop;
            transaction.commit().await.map_err(repository_db_error)?;
            return Ok(ClubWorkshopLevelUpOutcome::Drawn {
                consumed: InventoryQuantityChange {
                    inventory_id: InventoryItemId::new(item)
                        .map_err(|_| RepositoryError::CorruptData)?,
                    type_id: to_u32(type_id)?,
                    before: to_u32(before)?,
                    after: to_u32(after)?,
                },
                workshop,
            });
        }
        if level_up.quantity == 0 || !owns_club_set(&mut transaction, account, club).await? {
            return Ok(ClubWorkshopLevelUpOutcome::Refused);
        }
        let current = lock_progress(&mut transaction, account, club).await?;
        if current.workshop.stats != level_up.expected_stats {
            return Ok(ClubWorkshopLevelUpOutcome::Refused);
        }
        // The fullest stack of that item or card pays (SuperSS-Dev finds one warehouse row by
        // type id, `channel.cpp:10086` and `:10113`).
        let row: Option<(i64, i64)> = sqlx::query_as(
            "SELECT id, quantity FROM inventory_items \
             WHERE account_id = $1 AND item_type_id = $2 \
               AND inventory_class IN ('consumable', 'card', 'legacy') \
             ORDER BY quantity DESC, id LIMIT 1 FOR UPDATE",
        )
        .bind(account)
        .bind(i64::from(level_up.consumed_type_id))
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let wanted = i64::from(level_up.quantity);
        let Some((item, before)) = row.filter(|(_, quantity)| *quantity >= wanted) else {
            return Ok(ClubWorkshopLevelUpOutcome::Refused);
        };
        let after = before - wanted;
        if after == 0 {
            sqlx::query("DELETE FROM inventory_items WHERE account_id = $1 AND id = $2")
                .bind(account)
                .bind(item)
                .execute(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
        } else {
            sqlx::query(
                "UPDATE inventory_items SET quantity = $3, updated_at = now() \
                 WHERE account_id = $1 AND id = $2",
            )
            .bind(account)
            .bind(item)
            .bind(after)
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        }
        let workshop =
            write_workshop_point(&mut transaction, account, club, level_up.stat, 1, 0).await?;
        sqlx::query(
            "INSERT INTO club_workshop_level_ups \
             (operation_id, account_id, club_item_id, stat, consumed_item_id, consumed_type_id, \
              quantity_before, quantity_after) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(level_up.operation_id.get())
        .bind(account)
        .bind(club)
        .bind(i16::try_from(level_up.stat.index()).map_err(|_| RepositoryError::CorruptData)?)
        .bind(item)
        .bind(i64::from(level_up.consumed_type_id))
        .bind(before)
        .bind(after)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(ClubWorkshopLevelUpOutcome::Drawn {
            consumed: InventoryQuantityChange {
                inventory_id: InventoryItemId::new(item)
                    .map_err(|_| RepositoryError::CorruptData)?,
                type_id: level_up.consumed_type_id,
                before: to_u32(before)?,
                after: to_u32(after)?,
            },
            workshop,
        })
    }

    pub(crate) async fn settle_club_workshop_inner(
        &self,
        settle: ClubWorkshopSettle,
    ) -> Result<ClubWorkshopSettleOutcome, RepositoryError> {
        let account = settle.account_id.get();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, settle.account_id).await?;
        let stored: Option<(i64, i64, i16, String)> = sqlx::query_as(
            "SELECT account_id, club_item_id, stat, state FROM club_workshop_level_ups \
             WHERE operation_id = $1 FOR UPDATE",
        )
        .bind(settle.level_up.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let Some((owner, club, stat, state)) = stored else {
            return Ok(ClubWorkshopSettleOutcome::Refused);
        };
        let wanted = if settle.keep { "kept" } else { "undone" };
        if owner != account || (state != "drawn" && state != wanted) {
            return Ok(ClubWorkshopSettleOutcome::Refused);
        }
        let stat = stat_at(stat)?;
        let club_id = InventoryItemId::new(club).map_err(|_| RepositoryError::CorruptData)?;
        if !owns_club_set(&mut transaction, account, club).await? {
            return Ok(ClubWorkshopSettleOutcome::Refused);
        }
        let current = lock_progress(&mut transaction, account, club).await?;
        if state == wanted {
            transaction.commit().await.map_err(repository_db_error)?;
            return Ok(ClubWorkshopSettleOutcome::Settled {
                club_id,
                stat,
                workshop: current.workshop,
                first: false,
            });
        }
        let workshop = if settle.keep {
            current.workshop
        } else {
            let recovery = u32::try_from(current.workshop.recovery).unwrap_or(u32::MAX);
            if recovery >= settle.recovery_limit || current.workshop.stats[stat.index()] < 1 {
                return Ok(ClubWorkshopSettleOutcome::Refused);
            }
            write_workshop_point(&mut transaction, account, club, stat, -1, 1).await?
        };
        sqlx::query(
            "UPDATE club_workshop_level_ups SET state = $2, settled_at = now() \
             WHERE operation_id = $1",
        )
        .bind(settle.level_up.get())
        .bind(wanted)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(ClubWorkshopSettleOutcome::Settled {
            club_id,
            stat,
            workshop,
            first: true,
        })
    }
}
