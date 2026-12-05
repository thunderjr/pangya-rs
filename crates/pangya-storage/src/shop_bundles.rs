//! PostgreSQL persistence for shop purchases of characters, set items, hair dyes, free rows and
//! every kind the single-row inventory purchase does not grant.
//!
//! SuperSS-Dev's shop expands a set into its contents and skips any unique content the buyer
//! already owns, then grants the rest for the set's one price (`Game Server/GAME/channel.cpp:
//! 5910-5950`, `item_manager::getItemOfSetItem`); a character is created as an owned character
//! (`item_manager.cpp:960-997`). One transaction under the account lock charges, grants and
//! records the purchase; the operation id makes a replayed frame return the stored result.

use super::*;
use pangya_domain::{
    ItemDurability, ItemStacking, ShopBundleGranted, ShopBundleOutcome, ShopBundlePurchase,
    ShopBundleRefusal, ShopCurrency,
};

type StoredBundle = (i64, i64, Vec<i64>, Vec<i64>, Vec<i64>);

fn class_of(kind: ItemKind) -> Option<&'static str> {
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
        ItemKind::HairStyle => "hair_style",
        ItemKind::SetItem | ItemKind::Character => return None,
    })
}

fn stored(row: StoredBundle) -> Result<ShopBundleOutcome, RepositoryError> {
    let (_, balance, types, ids, quantities) = row;
    if types.len() != ids.len() || ids.len() != quantities.len() {
        return Err(RepositoryError::CorruptData);
    }
    let granted = types
        .into_iter()
        .zip(ids)
        .zip(quantities)
        .map(|((type_id, id), quantity)| {
            Ok(ShopBundleGranted {
                type_id: u32::try_from(type_id).map_err(|_| RepositoryError::CorruptData)?,
                id,
                quantity_after: u32::try_from(quantity)
                    .map_err(|_| RepositoryError::CorruptData)?,
            })
        })
        .collect::<Result<Vec<_>, RepositoryError>>()?;
    Ok(ShopBundleOutcome::Purchased {
        granted,
        pang_balance: u64::try_from(balance).map_err(|_| RepositoryError::CorruptData)?,
    })
}

impl PgRepository {
    pub(crate) async fn purchase_shop_bundle_inner(
        &self,
        purchase: ShopBundlePurchase,
    ) -> Result<ShopBundleOutcome, RepositoryError> {
        let refused = |reason| Ok(ShopBundleOutcome::Refused(reason));
        let account = purchase.account_id.get();
        let operation = purchase.operation_id.get();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, purchase.account_id).await?;
        let replay: Option<StoredBundle> = sqlx::query_as(
            "SELECT account_id, result_pang_balance, granted_item_type_ids, granted_ids, \
                    granted_quantities FROM shop_bundle_purchases WHERE operation_id = $1",
        )
        .bind(operation)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if let Some(row) = replay {
            if row.0 != account {
                return refused(ShopBundleRefusal::Invalid);
            }
            transaction.commit().await.map_err(repository_db_error)?;
            return stored(row);
        }
        if purchase.grants.is_empty() {
            return refused(ShopBundleRefusal::Invalid);
        }
        let price = i64::try_from(purchase.price).map_err(|_| RepositoryError::CorruptData)?;
        let cookie = purchase.currency == ShopCurrency::Cookie;
        let (pang, points): (i64, i64) =
            sqlx::query_as("SELECT pang, points FROM profiles WHERE account_id = $1 FOR UPDATE")
                .bind(account)
                .fetch_one(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
        // `InsufficientPang` reports a short balance in the row's own currency.
        if (if cookie { points } else { pang }) < price {
            return refused(ShopBundleRefusal::InsufficientPang);
        }
        let mut granted = Vec::with_capacity(purchase.grants.len());
        for (index, grant) in purchase.grants.iter().enumerate() {
            let definition = grant.definition;
            let type_id = i64::from(definition.type_id.get());
            let key = format!("shop.{}.{index}", purchase.operation_id.get().simple());
            if definition.kind == ItemKind::Character {
                let owned: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM characters \
                     WHERE account_id = $1 AND item_type_id = $2)",
                )
                .bind(account)
                .bind(type_id)
                .fetch_one(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                if owned {
                    continue;
                }
                let id: i64 = sqlx::query_scalar(
                    "INSERT INTO characters (account_id, item_type_id, starter_key) \
                     VALUES ($1, $2, $3) RETURNING id",
                )
                .bind(account)
                .bind(type_id)
                .bind(&key)
                .fetch_one(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                granted.push(ShopBundleGranted {
                    type_id: definition.type_id.get(),
                    id,
                    quantity_after: 1,
                });
                continue;
            }
            if definition.kind == ItemKind::HairStyle {
                // A dye is not an inventory row: it recolours the buyer's character of its type
                // (`item_manager.cpp:3373-3398`), and buying one for a character the buyer does
                // not own fails the purchase (`:3391-3393`).
                let Some(dye) = grant.hair_dye else {
                    return refused(ShopBundleRefusal::Invalid);
                };
                let character: Option<i64> = sqlx::query_scalar(
                    "UPDATE characters SET hair_color = $3 \
                     WHERE id = (SELECT id FROM characters \
                                 WHERE account_id = $1 AND item_type_id = $2 \
                                 ORDER BY id LIMIT 1) \
                     RETURNING id",
                )
                .bind(account)
                .bind(i64::from(dye.character_type_id.get()))
                .bind(i16::from(dye.colour))
                .fetch_optional(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                let Some(id) = character else {
                    return refused(ShopBundleRefusal::CharacterMissing);
                };
                granted.push(ShopBundleGranted {
                    type_id: definition.type_id.get(),
                    id,
                    quantity_after: 1,
                });
                continue;
            }
            let Some(class) = class_of(definition.kind) else {
                return refused(ShopBundleRefusal::Invalid);
            };
            if definition.kind == ItemKind::Card {
                // Cards are one row each, however many of a kind the buyer holds
                // (`ck_inventory_m7_shape`), so every unit bought is a new row.
                for unit in 0..grant.quantity.max(1) {
                    let id: i64 = sqlx::query_scalar(
                        "INSERT INTO inventory_items \
                         (account_id, item_type_id, starter_key, quantity, inventory_class) \
                         VALUES ($1, $2, $3, 1, 'card') RETURNING id",
                    )
                    .bind(account)
                    .bind(type_id)
                    .bind(format!("{key}.{unit}"))
                    .fetch_one(&mut *transaction)
                    .await
                    .map_err(repository_db_error)?;
                    granted.push(ShopBundleGranted {
                        type_id: definition.type_id.get(),
                        id,
                        quantity_after: 1,
                    });
                }
                continue;
            }
            match definition.stacking {
                ItemStacking::Unique => {
                    let owned: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM inventory_items \
                         WHERE account_id = $1 AND item_type_id = $2)",
                    )
                    .bind(account)
                    .bind(type_id)
                    .fetch_one(&mut *transaction)
                    .await
                    .map_err(repository_db_error)?;
                    if owned {
                        continue;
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
                    granted.push(ShopBundleGranted {
                        type_id: definition.type_id.get(),
                        id,
                        quantity_after: 1,
                    });
                }
                ItemStacking::Stackable { max_stack } => {
                    let quantity = i64::from(grant.quantity.max(1));
                    let stack: Option<(i64, i64)> = sqlx::query_as(
                        "SELECT id, quantity FROM inventory_items \
                         WHERE account_id = $1 AND item_type_id = $2 AND inventory_class = $3 \
                         ORDER BY id LIMIT 1 FOR UPDATE",
                    )
                    .bind(account)
                    .bind(type_id)
                    .bind(class)
                    .fetch_optional(&mut *transaction)
                    .await
                    .map_err(repository_db_error)?;
                    let after = stack.map_or(0, |row| row.1) + quantity;
                    if after > i64::from(max_stack) {
                        return refused(ShopBundleRefusal::StackFull);
                    }
                    let id = if let Some((id, _)) = stack {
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
                        id
                    } else {
                        sqlx::query_scalar(
                            "INSERT INTO inventory_items \
                             (account_id, item_type_id, starter_key, quantity, inventory_class) \
                             VALUES ($1, $2, $3, $4, $5) RETURNING id",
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
                    granted.push(ShopBundleGranted {
                        type_id: definition.type_id.get(),
                        id,
                        quantity_after: u32::try_from(after)
                            .map_err(|_| RepositoryError::CorruptData)?,
                    });
                }
            }
        }
        // Everything was already owned: nothing to sell (SuperSS refuses an empty grant).
        if granted.is_empty() {
            return refused(ShopBundleRefusal::AlreadyOwned);
        }
        let (balance, cookie_balance) = if cookie {
            (pang, Some(points - price))
        } else {
            (pang - price, None)
        };
        sqlx::query(
            "UPDATE profiles SET pang = $2, points = COALESCE($3, points), updated_at = now() \
             WHERE account_id = $1",
        )
        .bind(account)
        .bind(balance)
        .bind(cookie_balance)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let column = |pick: fn(&ShopBundleGranted) -> i64| -> Vec<i64> {
            granted.iter().map(pick).collect()
        };
        sqlx::query(
            "INSERT INTO shop_bundle_purchases \
             (operation_id, account_id, sold_item_type_id, pang_cost, result_pang_balance, \
              granted_item_type_ids, granted_ids, granted_quantities, currency, \
              result_cookie_balance) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(operation)
        .bind(account)
        .bind(i64::from(purchase.sold.get()))
        .bind(price)
        .bind(balance)
        .bind(column(|row| i64::from(row.type_id)))
        .bind(column(|row| row.id))
        .bind(column(|row| i64::from(row.quantity_after)))
        .bind(purchase.currency.as_str())
        .bind(cookie_balance)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(ShopBundleOutcome::Purchased {
            granted,
            pang_balance: u64::try_from(balance).map_err(|_| RepositoryError::CorruptData)?,
        })
    }
}
