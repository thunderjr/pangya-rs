//! PostgreSQL persistence for club set progression (issue #18).
//!
//! Stat upgrades follow SuperSS-Dev `channel::requestClubSetStatsUpdate`
//! (`Game Server/GAME/channel.cpp:8406-8505`): an upgrade debits the `Enchant.iff` price of the
//! next level, a downgrade is free. Each change is one transaction under the account lock,
//! recorded under its retail operation id so a replayed frame returns the stored result.

use super::*;
use pangya_domain::{
    CHARACTER_STAT_COUNT, CharacterStat, ClubMasteryGrant, ClubSetProgress, ClubSetTransformAnswer,
    ClubSetTransformOutcome, ClubSetWorkshop, ClubStatChange, ClubStatOutcome, ClubWorkshopLevelUp,
    ClubWorkshopLevelUpOutcome, ClubWorkshopRankUp, ClubWorkshopRankUpOutcome, ClubWorkshopSettle,
    ClubWorkshopSettleOutcome, ClubWorkshopTool, ClubWorkshopToolOutcome, ClubWorkshopToolUse,
    InventoryItemId, InventoryQuantityChange,
};

/// Mastery one UCIM chip moves (`channel.cpp:9723`, `:9795`).
const MASTERY_PER_CHIP: i64 = 300;

/// A stored tool use: owner, tool, set, receiver, spent row and refund.
type StoredToolUse = (
    i64,
    String,
    i64,
    Option<i64>,
    i64,
    i64,
    i64,
    i64,
    Option<i64>,
);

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

/// Spends `wanted` units of the fullest stack of `type_id` among items and cards, deleting the
/// row at zero; `None` when no row holds that many.
pub(crate) async fn spend_units(
    transaction: &mut Transaction<'_, Postgres>,
    account: i64,
    type_id: u32,
    wanted: u16,
) -> Result<Option<(i64, i64, i64)>, RepositoryError> {
    let row: Option<(i64, i64)> = sqlx::query_as(
        "SELECT id, quantity FROM inventory_items \
         WHERE account_id = $1 AND item_type_id = $2 \
           AND inventory_class IN ('consumable', 'card', 'legacy') \
         ORDER BY quantity DESC, id LIMIT 1 FOR UPDATE",
    )
    .bind(account)
    .bind(i64::from(type_id))
    .fetch_optional(&mut **transaction)
    .await
    .map_err(repository_db_error)?;
    let wanted = i64::from(wanted);
    let Some((item, before)) = row.filter(|(_, quantity)| wanted > 0 && *quantity >= wanted) else {
        return Ok(None);
    };
    let after = before - wanted;
    if after == 0 {
        sqlx::query("DELETE FROM inventory_items WHERE account_id = $1 AND id = $2")
            .bind(account)
            .bind(item)
            .execute(&mut **transaction)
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
        .execute(&mut **transaction)
        .await
        .map_err(repository_db_error)?;
    }
    Ok(Some((item, before, after)))
}

pub(crate) fn quantity_change(
    item: i64,
    type_id: i64,
    before: i64,
    after: i64,
) -> Result<InventoryQuantityChange, RepositoryError> {
    Ok(InventoryQuantityChange {
        inventory_id: InventoryItemId::new(item).map_err(|_| RepositoryError::CorruptData)?,
        type_id: to_u32(type_id)?,
        before: to_u32(before)?,
        after: to_u32(after)?,
    })
}

/// A stored rank-up's owner, set and spent cards.
type StoredRankUp = (i64, i64, Option<i64>, Option<i64>, Option<i64>, Option<i64>);

type RankUpRow = (
    i64,
    i64,
    i64,
    i16,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    String,
);

fn stat_at(index: i16) -> Result<CharacterStat, RepositoryError> {
    usize::try_from(index)
        .ok()
        .and_then(|index| CharacterStat::ALL.get(index).copied())
        .ok_or(RepositoryError::CorruptData)
}

pub(crate) type ProgressRow = (i64, Vec<i16>, i16, Vec<i16>, i32, i32, i32, i32);

pub(crate) fn progress(row: ProgressRow) -> Result<ClubSetProgress, RepositoryError> {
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

    pub(crate) async fn rank_up_club_workshop_inner(
        &self,
        rank_up: ClubWorkshopRankUp,
    ) -> Result<ClubWorkshopRankUpOutcome, RepositoryError> {
        let account = rank_up.account_id.get();
        let club = rank_up.club_id.get();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, rank_up.account_id).await?;
        let stored: Option<StoredRankUp> = sqlx::query_as(
            "SELECT account_id, club_item_id, consumed_item_id, consumed_type_id, \
                        quantity_before, quantity_after \
                 FROM club_workshop_rank_ups WHERE operation_id = $1",
        )
        .bind(rank_up.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if let Some((owner, stored_club, item, type_id, before, after)) = stored {
            if owner != account || !owns_club_set(&mut transaction, account, stored_club).await? {
                return Ok(ClubWorkshopRankUpOutcome::Refused);
            }
            let workshop = lock_progress(&mut transaction, account, stored_club)
                .await?
                .workshop;
            transaction.commit().await.map_err(repository_db_error)?;
            let consumed = match (item, type_id, before, after) {
                (Some(item), Some(type_id), Some(before), Some(after)) => {
                    Some(quantity_change(item, type_id, before, after)?)
                }
                _ => None,
            };
            return Ok(ClubWorkshopRankUpOutcome::Ranked { consumed, workshop });
        }
        let club_type: Option<i64> = sqlx::query_scalar(
            "SELECT item_type_id FROM inventory_items WHERE account_id = $1 AND id = $2 \
             AND inventory_class IN ('club_set', 'legacy')",
        )
        .bind(account)
        .bind(club)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let Some(club_type) = club_type else {
            return Ok(ClubWorkshopRankUpOutcome::Refused);
        };
        let current = lock_progress(&mut transaction, account, club)
            .await?
            .workshop;
        let mastery = u32::try_from(current.mastery).unwrap_or(0);
        if current.stats != rank_up.expected.stats
            || current.mastery != rank_up.expected.mastery
            || mastery < rank_up.mastery_cost
        {
            return Ok(ClubWorkshopRankUpOutcome::Refused);
        }
        let spent = match rank_up.cards {
            Some((type_id, count)) => {
                let Some(spent) = spend_units(&mut transaction, account, type_id, count).await?
                else {
                    return Ok(ClubWorkshopRankUpOutcome::Refused);
                };
                Some((spent, type_id))
            }
            None => None,
        };
        let mut stats = current.stats;
        stats[rank_up.stat.index()] += 1;
        if let Some(bonus) = rank_up.bonus_stat {
            stats[bonus.index()] += 1;
        }
        let row: ProgressRow = sqlx::query_as(&format!(
            "UPDATE club_set_progress p SET workshop_stats = $3, workshop_recovery = 0, \
                 workshop_rank = $4, workshop_level = $5, \
                 workshop_mastery = p.workshop_mastery - $6, updated_at = now() \
             WHERE p.account_id = $1 AND p.inventory_item_id = $2 RETURNING {PROGRESS_COLUMNS}"
        ))
        .bind(account)
        .bind(club)
        .bind(stats.to_vec())
        .bind(rank_up.rank)
        .bind(rank_up.level)
        .bind(i32::try_from(rank_up.mastery_cost).map_err(|_| RepositoryError::CorruptData)?)
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let workshop = progress(row)?.workshop;
        let stat_index = |stat: CharacterStat| i16::try_from(stat.index()).unwrap_or(0);
        sqlx::query(
            "INSERT INTO club_workshop_rank_ups \
             (operation_id, account_id, club_item_id, club_type_id, stat, bonus_stat, \
              rank_after, mastery_cost, consumed_item_id, consumed_type_id, quantity_before, \
              quantity_after, transform_type_id, state) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(rank_up.operation_id.get())
        .bind(account)
        .bind(club)
        .bind(club_type)
        .bind(stat_index(rank_up.stat))
        .bind(rank_up.bonus_stat.map(stat_index))
        .bind(rank_up.rank)
        .bind(i64::from(rank_up.mastery_cost))
        .bind(spent.map(|((item, _, _), _)| item))
        .bind(spent.map(|(_, type_id)| i64::from(type_id)))
        .bind(spent.map(|((_, before, _), _)| before))
        .bind(spent.map(|((_, _, after), _)| after))
        .bind(rank_up.transform_type_id.map(i64::from))
        .bind(if rank_up.transform_type_id.is_some() {
            "offered"
        } else {
            "ranked"
        })
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        let consumed = match spent {
            Some(((item, before, after), type_id)) => {
                Some(quantity_change(item, i64::from(type_id), before, after)?)
            }
            None => None,
        };
        Ok(ClubWorkshopRankUpOutcome::Ranked { consumed, workshop })
    }

    pub(crate) async fn answer_club_transform_inner(
        &self,
        answer: ClubSetTransformAnswer,
    ) -> Result<ClubSetTransformOutcome, RepositoryError> {
        let account = answer.account_id.get();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, answer.account_id).await?;
        let stored: Option<RankUpRow> = sqlx::query_as(
            "SELECT account_id, club_item_id, club_type_id, stat, bonus_stat, consumed_item_id, \
                    quantity_before, quantity_after, transform_type_id, transformed_item_id, state \
             FROM club_workshop_rank_ups WHERE operation_id = $1 FOR UPDATE",
        )
        .bind(answer.rank_up.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let Some((owner, club, club_type, stat, _, _, _, _, transform, transformed, state)) =
            stored
        else {
            return Ok(ClubSetTransformOutcome::Refused);
        };
        let Some(transform) = transform.filter(|_| owner == account) else {
            return Ok(ClubSetTransformOutcome::Refused);
        };
        let club_id = InventoryItemId::new(club).map_err(|_| RepositoryError::CorruptData)?;
        let stat = stat_at(stat)?;
        match (state.as_str(), answer.accept) {
            ("declined", false) => {
                transaction.commit().await.map_err(repository_db_error)?;
                return Ok(ClubSetTransformOutcome::Declined {
                    club_id,
                    stat,
                    first: false,
                });
            }
            ("transformed", true) => {
                let new = transformed.ok_or(RepositoryError::CorruptData)?;
                transaction.commit().await.map_err(repository_db_error)?;
                return Ok(ClubSetTransformOutcome::Transformed {
                    removed: club_id,
                    removed_type_id: to_u32(club_type)?,
                    club_id: InventoryItemId::new(new).map_err(|_| RepositoryError::CorruptData)?,
                    type_id: to_u32(transform)?,
                    first: false,
                });
            }
            ("offered", _) => {}
            _ => return Ok(ClubSetTransformOutcome::Refused),
        }
        if !answer.accept {
            sqlx::query(
                "UPDATE club_workshop_rank_ups SET state = 'declined', settled_at = now() \
                 WHERE operation_id = $1",
            )
            .bind(answer.rank_up.get())
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
            transaction.commit().await.map_err(repository_db_error)?;
            return Ok(ClubSetTransformOutcome::Declined {
                club_id,
                stat,
                first: true,
            });
        }
        // The special set replaces the ranked one (`channel.cpp:10752-10790`); one already owned
        // is never offered, and one bought since refuses rather than duplicating it.
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM inventory_items WHERE account_id = $1 AND item_type_id = $2)",
        )
        .bind(account)
        .bind(transform)
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if owned || !owns_club_set(&mut transaction, account, club).await? {
            return Ok(ClubSetTransformOutcome::Refused);
        }
        let key = format!("transform.{}", answer.rank_up.get().simple());
        let new: i64 = sqlx::query_scalar(
            "INSERT INTO inventory_items \
             (account_id, item_type_id, starter_key, quantity, inventory_class) \
             VALUES ($1, $2, $3, 1, 'club_set') RETURNING id",
        )
        .bind(account)
        .bind(transform)
        .bind(&key)
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        // An equipped set hands its slot to the special set instead of leaving none.
        sqlx::query(
            "UPDATE equipment_sets SET club_item_id = $3, version = version + 1, updated_at = now() \
             WHERE account_id = $1 AND club_item_id = $2",
        )
        .bind(account)
        .bind(club)
        .bind(new)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        sqlx::query("DELETE FROM inventory_items WHERE account_id = $1 AND id = $2")
            .bind(account)
            .bind(club)
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        sqlx::query(
            "UPDATE club_workshop_rank_ups SET state = 'transformed', transformed_item_id = $2, \
                 settled_at = now() WHERE operation_id = $1",
        )
        .bind(answer.rank_up.get())
        .bind(new)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(ClubSetTransformOutcome::Transformed {
            removed: club_id,
            removed_type_id: to_u32(club_type)?,
            club_id: InventoryItemId::new(new).map_err(|_| RepositoryError::CorruptData)?,
            type_id: to_u32(transform)?,
            first: true,
        })
    }

    pub(crate) async fn grant_club_mastery_inner(
        &self,
        grant: ClubMasteryGrant,
    ) -> Result<Option<ClubSetWorkshop>, RepositoryError> {
        if grant.points == 0 {
            return Ok(None);
        }
        let account = grant.account_id.get();
        let club = grant.club_id.get();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, grant.account_id).await?;
        if !owns_club_set(&mut transaction, account, club).await? {
            return Ok(None);
        }
        let inserted = sqlx::query(
            "INSERT INTO club_mastery_grants (match_id, account_id, club_item_id, points) \
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(grant.match_id.get())
        .bind(account)
        .bind(club)
        .bind(i64::from(grant.points))
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?
        .rows_affected();
        if inserted == 0 {
            return Ok(None);
        }
        lock_progress(&mut transaction, account, club).await?;
        let row: ProgressRow = sqlx::query_as(&format!(
            "UPDATE club_set_progress p \
             SET workshop_mastery = LEAST(p.workshop_mastery::BIGINT + $3, 2147483647)::INTEGER, \
                 updated_at = now() \
             WHERE p.account_id = $1 AND p.inventory_item_id = $2 RETURNING {PROGRESS_COLUMNS}"
        ))
        .bind(account)
        .bind(club)
        .bind(i64::from(grant.points))
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(Some(progress(row)?.workshop))
    }

    pub(crate) async fn use_club_workshop_tool_inner(
        &self,
        tool_use: ClubWorkshopToolUse,
    ) -> Result<ClubWorkshopToolOutcome, RepositoryError> {
        let refused = Ok(ClubWorkshopToolOutcome::Refused);
        let account = tool_use.account_id.get();
        let club = tool_use.club_id.get();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, tool_use.account_id).await?;
        let stored: Option<StoredToolUse> = sqlx::query_as(
            "SELECT account_id, tool, club_item_id, receiver_item_id, consumed_item_id, \
                    consumed_type_id, quantity_before, quantity_after, result_pang_balance \
             FROM club_workshop_tool_uses WHERE operation_id = $1",
        )
        .bind(tool_use.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if let Some((owner, _, stored_club, receiver, item, type_id, before, after, balance)) =
            stored
        {
            if owner != account || !owns_club_set(&mut transaction, account, stored_club).await? {
                return refused;
            }
            let club = lock_progress(&mut transaction, account, stored_club).await?;
            let receiver = match receiver {
                Some(receiver) if owns_club_set(&mut transaction, account, receiver).await? => {
                    Some(lock_progress(&mut transaction, account, receiver).await?)
                }
                _ => None,
            };
            transaction.commit().await.map_err(repository_db_error)?;
            return Ok(ClubWorkshopToolOutcome::Used {
                consumed: quantity_change(item, type_id, before, after)?,
                club,
                receiver,
                pang_balance: balance
                    .map(|balance| u64::try_from(balance).map_err(|_| RepositoryError::CorruptData))
                    .transpose()?,
            });
        }
        if !owns_club_set(&mut transaction, account, club).await? {
            return refused;
        }
        let receiver_id = match tool_use.tool {
            ClubWorkshopTool::TransferMastery { to, .. } => {
                if to == tool_use.club_id
                    || !owns_club_set(&mut transaction, account, to.get()).await?
                {
                    return refused;
                }
                Some(to.get())
            }
            _ => None,
        };
        let current = lock_progress(&mut transaction, account, club).await?;
        if current != tool_use.expected {
            return refused;
        }
        let units = match tool_use.tool {
            ClubWorkshopTool::TransferMastery { chips, .. } => chips,
            _ => 1,
        };
        let mut mastery_moved = 0_i64;
        let mut pang_refund = 0_i64;
        let mut balance = None;
        let tool = match tool_use.tool {
            ClubWorkshopTool::Recover => {
                if current.workshop.recovery <= 0 {
                    return refused;
                }
                sqlx::query(
                    "UPDATE club_set_progress SET workshop_recovery = 0, updated_at = now() \
                     WHERE account_id = $1 AND inventory_item_id = $2",
                )
                .bind(account)
                .bind(club)
                .execute(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                "recover"
            }
            ClubWorkshopTool::TransferMastery { chips, .. } => {
                // Each chip moves up to 300 points; the last moves what is left
                // (`channel.cpp:9795`).
                mastery_moved = (i64::from(chips) * MASTERY_PER_CHIP)
                    .min(i64::from(current.workshop.mastery.max(0)));
                if mastery_moved == 0 {
                    return refused;
                }
                let receiver = receiver_id.ok_or(RepositoryError::CorruptData)?;
                lock_progress(&mut transaction, account, receiver).await?;
                sqlx::query(
                    "UPDATE club_set_progress SET workshop_mastery = workshop_mastery - $3, \
                         updated_at = now() \
                     WHERE account_id = $1 AND inventory_item_id = $2",
                )
                .bind(account)
                .bind(club)
                .bind(i32::try_from(mastery_moved).map_err(|_| RepositoryError::CorruptData)?)
                .execute(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                sqlx::query(
                    "UPDATE club_set_progress \
                     SET workshop_mastery = \
                         LEAST(workshop_mastery::BIGINT + $3, 2147483647)::INTEGER, \
                         updated_at = now() \
                     WHERE account_id = $1 AND inventory_item_id = $2",
                )
                .bind(account)
                .bind(receiver)
                .bind(mastery_moved)
                .execute(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                "transfer"
            }
            ClubWorkshopTool::Reset {
                mastery_refund,
                pang_refund: refund,
            } => {
                pang_refund = i64::try_from(refund).map_err(|_| RepositoryError::CorruptData)?;
                sqlx::query(
                    "UPDATE club_set_progress \
                     SET stats = '{0,0,0,0,0}', workshop_stats = '{0,0,0,0,0}', \
                         workshop_level = 0, workshop_rank = 0, workshop_recovery = 0, \
                         workshop_mastery = \
                             LEAST(workshop_mastery::BIGINT + $3, 2147483647)::INTEGER, \
                         updated_at = now() \
                     WHERE account_id = $1 AND inventory_item_id = $2",
                )
                .bind(account)
                .bind(club)
                .bind(i64::from(mastery_refund))
                .execute(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                let pang: i64 = sqlx::query_scalar(
                    "UPDATE profiles SET pang = pang + $2, updated_at = now() \
                     WHERE account_id = $1 RETURNING pang",
                )
                .bind(account)
                .bind(pang_refund)
                .fetch_one(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                balance = Some(pang);
                "reset"
            }
        };
        let Some((item, before, after)) =
            spend_units(&mut transaction, account, tool_use.item_type_id, units).await?
        else {
            return refused;
        };
        sqlx::query(
            "INSERT INTO club_workshop_tool_uses \
             (operation_id, account_id, tool, club_item_id, receiver_item_id, consumed_item_id, \
              consumed_type_id, quantity_before, quantity_after, mastery_moved, pang_refund, \
              result_pang_balance) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(tool_use.operation_id.get())
        .bind(account)
        .bind(tool)
        .bind(club)
        .bind(receiver_id)
        .bind(item)
        .bind(i64::from(tool_use.item_type_id))
        .bind(before)
        .bind(after)
        .bind(mastery_moved)
        .bind(pang_refund)
        .bind(balance)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let club_after = lock_progress(&mut transaction, account, club).await?;
        let receiver = match receiver_id {
            Some(receiver) => Some(lock_progress(&mut transaction, account, receiver).await?),
            None => None,
        };
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(ClubWorkshopToolOutcome::Used {
            consumed: quantity_change(item, i64::from(tool_use.item_type_id), before, after)?,
            club: club_after,
            receiver,
            pang_balance: balance
                .map(|balance| u64::try_from(balance).map_err(|_| RepositoryError::CorruptData))
                .transpose()?,
        })
    }
}
