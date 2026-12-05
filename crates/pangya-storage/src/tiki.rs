//! PostgreSQL persistence for the legacy Tiki shop (issue #20, clients `0x0128` and `0x0129`).
//!
//! SuperSS-Dev takes the handed-in items and credits their Tiki points, or debits the points and
//! grants the `PointShop.iff` lot (`Game Server/GAME/channel.cpp:14985-15340`). Each trade is one
//! transaction under the account lock, recorded under its retail operation id.

use super::club_sets::quantity_change;
use super::*;
use pangya_domain::{
    InventoryQuantityChange, ItemDurability, ItemStacking, LegacyTikiOutcome, LegacyTikiTrade,
    TikiRecycle, TikiRecycleOutcome,
};

/// Mileage beyond which a recycle mints Tiki points: one per thousand (`channel.cpp:8680-8690`).
const MILEAGE_PER_TIKI_POINT: i64 = 1_000;

type StoredRecycle = (i64, i64, i64, Vec<i64>, Vec<i64>, Vec<i64>, Vec<i64>);

/// Sets a consumable stack of `type_id` to `after` units, creating or deleting its row, and
/// returns the change; `None` when nothing changed.
async fn set_stack(
    transaction: &mut Transaction<'_, Postgres>,
    account: i64,
    type_id: u32,
    key: &str,
    after: i64,
) -> Result<Option<InventoryQuantityChange>, RepositoryError> {
    let type_id = i64::from(type_id);
    let stack: Option<(i64, i64)> = sqlx::query_as(
        "SELECT id, quantity FROM inventory_items \
         WHERE account_id = $1 AND item_type_id = $2 AND inventory_class = 'consumable' \
         ORDER BY id LIMIT 1 FOR UPDATE",
    )
    .bind(account)
    .bind(type_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(repository_db_error)?;
    let before = stack.map_or(0, |row| row.1);
    if before == after {
        return Ok(None);
    }
    let id = match stack {
        Some((id, _)) if after == 0 => {
            sqlx::query("DELETE FROM inventory_items WHERE account_id = $1 AND id = $2")
                .bind(account)
                .bind(id)
                .execute(&mut **transaction)
                .await
                .map_err(repository_db_error)?;
            id
        }
        Some((id, _)) => {
            sqlx::query(
                "UPDATE inventory_items SET quantity = $3, updated_at = now() \
                 WHERE account_id = $1 AND id = $2",
            )
            .bind(account)
            .bind(id)
            .bind(after)
            .execute(&mut **transaction)
            .await
            .map_err(repository_db_error)?;
            id
        }
        None => sqlx::query_scalar(
            "INSERT INTO inventory_items \
             (account_id, item_type_id, starter_key, quantity, inventory_class) \
             VALUES ($1, $2, $3, $4, 'consumable') RETURNING id",
        )
        .bind(account)
        .bind(type_id)
        .bind(key)
        .bind(after)
        .fetch_one(&mut **transaction)
        .await
        .map_err(repository_db_error)?,
    };
    Ok(Some(quantity_change(id, type_id, before, after)?))
}

async fn stack_quantity(
    transaction: &mut Transaction<'_, Postgres>,
    account: i64,
    type_id: u32,
) -> Result<i64, RepositoryError> {
    let quantity: Option<i64> = sqlx::query_scalar(
        "SELECT quantity FROM inventory_items \
         WHERE account_id = $1 AND item_type_id = $2 AND inventory_class = 'consumable' \
         ORDER BY id LIMIT 1 FOR UPDATE",
    )
    .bind(account)
    .bind(i64::from(type_id))
    .fetch_optional(&mut **transaction)
    .await
    .map_err(repository_db_error)?;
    Ok(quantity.unwrap_or(0))
}

type StoredTrade = (i64, i64, Vec<i64>, Vec<i64>, Vec<i64>, Vec<i64>);

fn grant_class(kind: ItemKind) -> Option<&'static str> {
    Some(match kind {
        ItemKind::ClubSet => "club_set",
        ItemKind::Ball => "ball",
        ItemKind::Consumable => "consumable",
        ItemKind::CharacterPart => "character_part",
        ItemKind::Caddie => "caddie",
        ItemKind::CaddieItem => "caddie_item",
        ItemKind::Mascot => "mascot",
        ItemKind::Card => "card",
        ItemKind::Furniture => "furniture",
        ItemKind::Skin => "skin",
        ItemKind::AuxPart => "aux_part",
        ItemKind::HairStyle | ItemKind::SetItem | ItemKind::Character => return None,
    })
}

impl PgRepository {
    pub(crate) async fn load_legacy_tiki_points_inner(
        &self,
        account_id: AccountId,
    ) -> Result<u64, RepositoryError> {
        let points: Option<i64> =
            sqlx::query_scalar("SELECT legacy_tiki_points FROM profiles WHERE account_id = $1")
                .bind(account_id.get())
                .fetch_optional(&self.pool)
                .await
                .map_err(repository_db_error)?;
        u64::try_from(points.unwrap_or(0)).map_err(|_| RepositoryError::CorruptData)
    }

    pub(crate) async fn trade_legacy_tiki_inner(
        &self,
        account_id: AccountId,
        operation_id: EconomyOperationId,
        trade: LegacyTikiTrade,
    ) -> Result<LegacyTikiOutcome, RepositoryError> {
        let refused = Ok(LegacyTikiOutcome::Refused);
        let account = account_id.get();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        let stored: Option<StoredTrade> = sqlx::query_as(
            "SELECT account_id, points_after, item_ids, item_type_ids, quantities_before, \
                    quantities_after FROM legacy_tiki_trades WHERE operation_id = $1",
        )
        .bind(operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if let Some((owner, points, items, types, before, after)) = stored {
            if owner != account {
                return refused;
            }
            transaction.commit().await.map_err(repository_db_error)?;
            let changes = items
                .into_iter()
                .zip(types)
                .zip(before.into_iter().zip(after))
                .map(|((item, type_id), (before, after))| {
                    quantity_change(item, type_id, before, after)
                })
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(LegacyTikiOutcome::Traded {
                changes,
                points: u64::try_from(points).map_err(|_| RepositoryError::CorruptData)?,
            });
        }
        let balance: i64 = sqlx::query_scalar(
            "SELECT legacy_tiki_points FROM profiles WHERE account_id = $1 FOR UPDATE",
        )
        .bind(account)
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let mut changes = Vec::new();
        let (direction, delta) = match &trade {
            LegacyTikiTrade::HandIn(lines) => {
                if lines.is_empty() {
                    return refused;
                }
                let equipped: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
                    "SELECT club_item_id, ball_item_id FROM equipment_sets WHERE account_id = $1 \
                     FOR UPDATE",
                )
                .bind(account)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                let (club, ball) = equipped.unwrap_or((None, None));
                let mut earned = 0_i64;
                for line in lines {
                    let id = line.inventory_id.get();
                    let row: Option<(i64, i64)> = sqlx::query_as(
                        "SELECT item_type_id, quantity FROM inventory_items \
                         WHERE account_id = $1 AND id = $2 FOR UPDATE",
                    )
                    .bind(account)
                    .bind(id)
                    .fetch_optional(&mut *transaction)
                    .await
                    .map_err(repository_db_error)?;
                    let wanted = i64::from(line.quantity);
                    let Some((type_id, quantity)) = row else {
                        return refused;
                    };
                    if type_id != i64::from(line.type_id)
                        || wanted == 0
                        || quantity < wanted
                        || club == Some(id)
                        || ball == Some(id)
                    {
                        return refused;
                    }
                    let after = quantity - wanted;
                    if after == 0 {
                        // A worn part comes off its character with the row.
                        sqlx::query(
                            "DELETE FROM character_part_slots \
                             WHERE account_id = $1 AND inventory_item_id = $2",
                        )
                        .bind(account)
                        .bind(id)
                        .execute(&mut *transaction)
                        .await
                        .map_err(repository_db_error)?;
                        sqlx::query(
                            "DELETE FROM inventory_items WHERE account_id = $1 AND id = $2",
                        )
                        .bind(account)
                        .bind(id)
                        .execute(&mut *transaction)
                        .await
                        .map_err(repository_db_error)?;
                    } else {
                        sqlx::query(
                            "UPDATE inventory_items SET quantity = $3, updated_at = now() \
                             WHERE account_id = $1 AND id = $2",
                        )
                        .bind(account)
                        .bind(id)
                        .bind(after)
                        .execute(&mut *transaction)
                        .await
                        .map_err(repository_db_error)?;
                    }
                    changes.push(quantity_change(id, type_id, quantity, after)?);
                    earned = earned
                        .checked_add(
                            i64::try_from(line.points).map_err(|_| RepositoryError::CorruptData)?,
                        )
                        .ok_or(RepositoryError::CorruptData)?;
                }
                ("hand_in", earned)
            }
            LegacyTikiTrade::Buy(lines) => {
                if lines.is_empty() {
                    return refused;
                }
                let mut cost = 0_i64;
                for line in lines {
                    cost = cost
                        .checked_add(
                            i64::try_from(line.points).map_err(|_| RepositoryError::CorruptData)?,
                        )
                        .ok_or(RepositoryError::CorruptData)?;
                }
                if cost > balance {
                    return refused;
                }
                for (index, line) in lines.iter().enumerate() {
                    let definition = line.definition;
                    let Some(class) = grant_class(definition.kind) else {
                        return refused;
                    };
                    let type_id = i64::from(definition.type_id.get());
                    let key = format!("tiki.{}.{index}", operation_id.get().simple());
                    match definition.stacking {
                        ItemStacking::Stackable { max_stack } => {
                            let stack: Option<(i64, i64)> = sqlx::query_as(
                                "SELECT id, quantity FROM inventory_items \
                                 WHERE account_id = $1 AND item_type_id = $2 \
                                   AND inventory_class = $3 ORDER BY id LIMIT 1 FOR UPDATE",
                            )
                            .bind(account)
                            .bind(type_id)
                            .bind(class)
                            .fetch_optional(&mut *transaction)
                            .await
                            .map_err(repository_db_error)?;
                            let before = stack.map_or(0, |row| row.1);
                            let after = before + i64::from(line.quantity.max(1));
                            if after > i64::from(max_stack) {
                                return refused;
                            }
                            let id = if let Some((id, _)) = stack {
                                sqlx::query(
                                    "UPDATE inventory_items SET quantity = $3, \
                                     updated_at = now() WHERE account_id = $1 AND id = $2",
                                )
                                .bind(account)
                                .bind(id)
                                .bind(after)
                                .execute(&mut *transaction)
                                .await
                                .map_err(repository_db_error)?;
                                id
                            } else {
                                sqlx::query_scalar(
                                    "INSERT INTO inventory_items \
                                     (account_id, item_type_id, starter_key, quantity, \
                                      inventory_class) VALUES ($1, $2, $3, $4, $5) RETURNING id",
                                )
                                .bind(account)
                                .bind(type_id)
                                .bind(&key)
                                .bind(after)
                                .bind(class)
                                .fetch_one(&mut *transaction)
                                .await
                                .map_err(repository_db_error)?
                            };
                            changes.push(quantity_change(id, type_id, before, after)?);
                        }
                        ItemStacking::Unique => {
                            if line.quantity != 1 {
                                return refused;
                            }
                            let durability = match definition.durability {
                                ItemDurability::Nondurable => None,
                                ItemDurability::Durable { max, .. } => Some(i64::from(max)),
                            };
                            let id: i64 = sqlx::query_scalar(
                                "INSERT INTO inventory_items \
                                 (account_id, item_type_id, starter_key, quantity, durability, \
                                  inventory_class) VALUES ($1, $2, $3, 1, $4, $5) RETURNING id",
                            )
                            .bind(account)
                            .bind(type_id)
                            .bind(&key)
                            .bind(durability)
                            .bind(class)
                            .fetch_one(&mut *transaction)
                            .await
                            .map_err(repository_db_error)?;
                            changes.push(quantity_change(id, type_id, 0, 1)?);
                        }
                    }
                }
                ("buy", -cost)
            }
        };
        let points = balance
            .checked_add(delta)
            .filter(|points| *points >= 0)
            .ok_or(RepositoryError::CorruptData)?;
        sqlx::query(
            "UPDATE profiles SET legacy_tiki_points = $2, updated_at = now() \
             WHERE account_id = $1",
        )
        .bind(account)
        .bind(points)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let column = |pick: fn(&InventoryQuantityChange) -> i64| -> Vec<i64> {
            changes.iter().map(pick).collect()
        };
        sqlx::query(
            "INSERT INTO legacy_tiki_trades \
             (operation_id, account_id, direction, points_delta, points_after, item_ids, \
              item_type_ids, quantities_before, quantities_after) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(operation_id.get())
        .bind(account)
        .bind(direction)
        .bind(delta)
        .bind(points)
        .bind(column(|row| row.inventory_id.get()))
        .bind(column(|row| i64::from(row.type_id)))
        .bind(column(|row| i64::from(row.before)))
        .bind(column(|row| i64::from(row.after)))
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(LegacyTikiOutcome::Traded {
            changes,
            points: u64::try_from(points).map_err(|_| RepositoryError::CorruptData)?,
        })
    }

    pub(crate) async fn recycle_tiki_inner(
        &self,
        recycle: TikiRecycle,
    ) -> Result<TikiRecycleOutcome, RepositoryError> {
        let refused = Ok(TikiRecycleOutcome::Refused);
        let account = recycle.account_id.get();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, recycle.account_id).await?;
        let stored: Option<StoredRecycle> = sqlx::query_as(
            "SELECT account_id, result_pang_balance, tiki_points, item_ids, item_type_ids, \
                    quantities_before, quantities_after FROM tiki_recycles WHERE operation_id = $1",
        )
        .bind(recycle.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if let Some((owner, balance, points, items, types, before, after)) = stored {
            if owner != account {
                return refused;
            }
            transaction.commit().await.map_err(repository_db_error)?;
            let changes = items
                .into_iter()
                .zip(types)
                .zip(before.into_iter().zip(after))
                .map(|((item, type_id), (before, after))| {
                    quantity_change(item, type_id, before, after)
                })
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(TikiRecycleOutcome::Recycled {
                changes,
                pang_balance: u64::try_from(balance).map_err(|_| RepositoryError::CorruptData)?,
                tiki_points: u32::try_from(points).map_err(|_| RepositoryError::CorruptData)?,
            });
        }
        if recycle.lines.is_empty() {
            return refused;
        }
        let cost = i64::try_from(recycle.pang_cost).map_err(|_| RepositoryError::CorruptData)?;
        let pang: i64 =
            sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id = $1 FOR UPDATE")
                .bind(account)
                .fetch_one(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
        if pang < cost {
            return refused;
        }
        let equipped: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT club_item_id, ball_item_id FROM equipment_sets WHERE account_id = $1 FOR UPDATE",
        )
        .bind(account)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let (club, ball) = equipped.unwrap_or((None, None));
        let mut changes = Vec::with_capacity(recycle.lines.len() + 2);
        for line in &recycle.lines {
            let id = line.inventory_id.get();
            let row: Option<(i64, i64)> = sqlx::query_as(
                "SELECT item_type_id, quantity FROM inventory_items \
                 WHERE account_id = $1 AND id = $2 FOR UPDATE",
            )
            .bind(account)
            .bind(id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
            let wanted = i64::from(line.quantity);
            let Some((type_id, quantity)) = row else {
                return refused;
            };
            if type_id != i64::from(line.type_id)
                || wanted == 0
                || quantity < wanted
                || club == Some(id)
                || ball == Some(id)
            {
                return refused;
            }
            let after = quantity - wanted;
            if after == 0 {
                sqlx::query(
                    "DELETE FROM character_part_slots WHERE account_id = $1 AND inventory_item_id = $2",
                )
                .bind(account)
                .bind(id)
                .execute(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                sqlx::query("DELETE FROM inventory_items WHERE account_id = $1 AND id = $2")
                    .bind(account)
                    .bind(id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(repository_db_error)?;
            } else {
                sqlx::query(
                    "UPDATE inventory_items SET quantity = $3, updated_at = now() \
                     WHERE account_id = $1 AND id = $2",
                )
                .bind(account)
                .bind(id)
                .bind(after)
                .execute(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
            }
            changes.push(quantity_change(id, type_id, quantity, after)?);
        }
        let key = |what: &str| format!("tiki.{what}.{}", recycle.operation_id.get().simple());
        let mileage_total = stack_quantity(&mut transaction, account, recycle.mileage_type_id)
            .await?
            + i64::from(recycle.mileage);
        let points = mileage_total / MILEAGE_PER_TIKI_POINT;
        if let Some(change) = set_stack(
            &mut transaction,
            account,
            recycle.mileage_type_id,
            &key("mileage"),
            mileage_total % MILEAGE_PER_TIKI_POINT,
        )
        .await?
        {
            changes.push(change);
        }
        if points > 0 {
            let held =
                stack_quantity(&mut transaction, account, recycle.tiki_point_type_id).await?;
            if let Some(change) = set_stack(
                &mut transaction,
                account,
                recycle.tiki_point_type_id,
                &key("points"),
                held + points,
            )
            .await?
            {
                changes.push(change);
            }
        }
        let balance = pang - cost;
        sqlx::query("UPDATE profiles SET pang = $2, updated_at = now() WHERE account_id = $1")
            .bind(account)
            .bind(balance)
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        let column = |pick: fn(&InventoryQuantityChange) -> i64| -> Vec<i64> {
            changes.iter().map(pick).collect()
        };
        sqlx::query(
            "INSERT INTO tiki_recycles \
             (operation_id, account_id, pang_cost, result_pang_balance, mileage, tiki_points, \
              item_ids, item_type_ids, quantities_before, quantities_after) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(recycle.operation_id.get())
        .bind(account)
        .bind(cost)
        .bind(balance)
        .bind(i64::from(recycle.mileage))
        .bind(points)
        .bind(column(|row| row.inventory_id.get()))
        .bind(column(|row| i64::from(row.type_id)))
        .bind(column(|row| i64::from(row.before)))
        .bind(column(|row| i64::from(row.after)))
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(TikiRecycleOutcome::Recycled {
            changes,
            pang_balance: u64::try_from(balance).map_err(|_| RepositoryError::CorruptData)?,
            tiki_points: u32::try_from(points).map_err(|_| RepositoryError::CorruptData)?,
        })
    }
}
