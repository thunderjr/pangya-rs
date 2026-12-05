//! PostgreSQL persistence for Cadie's Magic Box exchanges (issue #19, client `0x0158`).
//!
//! One transaction under the account lock checks and consumes every ingredient, grants the item
//! and records the exchange, as SuperSS-Dev's `requestCadieCauldronExchange` does in memory
//! (`Game Server/GAME/channel.cpp:6960-7240`). Anything that does not hold is a refusal with
//! nothing changed.

use super::*;
use pangya_domain::{
    InventoryItemId, InventoryQuantityChange, ItemStacking, MagicBoxExchange, MagicBoxOutcome,
};

fn inventory_class_of(kind: ItemKind) -> Option<&'static str> {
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
        // A set item is opened into its contents, which this path does not do yet; a character
        // is not inventory.
        ItemKind::SetItem | ItemKind::Character => return None,
    })
}

fn to_u32(value: i64) -> Result<u32, RepositoryError> {
    u32::try_from(value).map_err(|_| RepositoryError::CorruptData)
}

fn inventory_id(value: i64) -> Result<InventoryItemId, RepositoryError> {
    InventoryItemId::new(value).map_err(|_| RepositoryError::CorruptData)
}

impl PgRepository {
    pub(crate) async fn exchange_magic_box_inner(
        &self,
        account_id: AccountId,
        exchange: MagicBoxExchange,
    ) -> Result<MagicBoxOutcome, RepositoryError> {
        let Some(class) = inventory_class_of(exchange.grant.kind) else {
            return Ok(MagicBoxOutcome::Refused);
        };
        let mut ids: Vec<i64> = exchange
            .ingredients
            .iter()
            .map(|ingredient| ingredient.inventory_id.get())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        if exchange.ingredients.is_empty()
            || ids.len() != exchange.ingredients.len()
            || exchange.grant_quantity == 0
            || exchange
                .ingredients
                .iter()
                .any(|ingredient| ingredient.quantity == 0)
        {
            return Ok(MagicBoxOutcome::Refused);
        }
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        // Equipment before inventory, the order every inventory mutation takes.
        let equipped: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT club_item_id, ball_item_id FROM equipment_sets WHERE account_id = $1 \
             FOR UPDATE",
        )
        .bind(account_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let (club, ball) = equipped.unwrap_or((None, None));
        let mut removed = Vec::with_capacity(exchange.ingredients.len());
        for ingredient in &exchange.ingredients {
            let id = ingredient.inventory_id.get();
            let row: Option<(i64, i64)> = sqlx::query_as(
                "SELECT item_type_id, quantity FROM inventory_items \
                 WHERE account_id = $1 AND id = $2 FOR UPDATE",
            )
            .bind(account_id.get())
            .bind(id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
            let Some((type_id, quantity)) = row else {
                return Ok(MagicBoxOutcome::Refused);
            };
            let wanted = i64::from(ingredient.quantity);
            if type_id != i64::from(ingredient.type_id)
                || quantity < wanted
                || club == Some(id)
                || ball == Some(id)
            {
                return Ok(MagicBoxOutcome::Refused);
            }
            let after = quantity - wanted;
            if after == 0 {
                // A worn part comes off its character with the row; every other slot cascades.
                sqlx::query(
                    "DELETE FROM character_part_slots WHERE account_id = $1 AND inventory_item_id = $2",
                )
                .bind(account_id.get())
                .bind(id)
                .execute(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                sqlx::query("DELETE FROM inventory_items WHERE account_id = $1 AND id = $2")
                    .bind(account_id.get())
                    .bind(id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(repository_db_error)?;
            } else {
                sqlx::query(
                    "UPDATE inventory_items SET quantity = $3, updated_at = now() \
                     WHERE account_id = $1 AND id = $2",
                )
                .bind(account_id.get())
                .bind(id)
                .bind(after)
                .execute(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
            }
            removed.push(InventoryQuantityChange {
                inventory_id: ingredient.inventory_id,
                type_id: ingredient.type_id,
                before: to_u32(quantity)?,
                after: to_u32(after)?,
            });
        }
        let grant_type = i64::from(exchange.grant.type_id.get());
        let grant_quantity = i64::from(exchange.grant_quantity);
        let granted = match exchange.grant.stacking {
            ItemStacking::Stackable { max_stack } => {
                let stack: Option<(i64, i64)> = sqlx::query_as(
                    "SELECT id, quantity FROM inventory_items \
                     WHERE account_id = $1 AND item_type_id = $2 AND inventory_class = $3 \
                     ORDER BY id LIMIT 1 FOR UPDATE",
                )
                .bind(account_id.get())
                .bind(grant_type)
                .bind(class)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                let before = stack.map_or(0, |row| row.1);
                let after = before + grant_quantity;
                if after > i64::from(max_stack) {
                    return Ok(MagicBoxOutcome::Refused);
                }
                let id = if let Some((id, _)) = stack {
                    sqlx::query(
                        "UPDATE inventory_items SET quantity = $3, updated_at = now() \
                         WHERE account_id = $1 AND id = $2",
                    )
                    .bind(account_id.get())
                    .bind(id)
                    .bind(after)
                    .execute(&mut *transaction)
                    .await
                    .map_err(repository_db_error)?;
                    id
                } else {
                    insert_granted(&mut transaction, account_id, grant_type, after, class).await?
                };
                (id, before, after)
            }
            ItemStacking::Unique => {
                // A unique item is never owned twice (`channel.cpp:7033-7036`).
                let owned: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM inventory_items \
                     WHERE account_id = $1 AND item_type_id = $2)",
                )
                .bind(account_id.get())
                .bind(grant_type)
                .fetch_one(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                if owned || grant_quantity != 1 {
                    return Ok(MagicBoxOutcome::Refused);
                }
                let id = insert_granted(&mut transaction, account_id, grant_type, 1, class).await?;
                (id, 0, 1)
            }
        };
        let column = |pick: fn(&InventoryQuantityChange) -> i64| -> Vec<i64> {
            removed.iter().map(pick).collect()
        };
        sqlx::query(
            "INSERT INTO magic_box_exchanges \
             (account_id, recipe, exchanges, consumed_inventory_item_ids, consumed_item_type_ids, \
              consumed_quantities, granted_inventory_item_id, granted_item_type_id, \
              granted_quantity) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(account_id.get())
        .bind(i32::try_from(exchange.recipe).map_err(|_| RepositoryError::CorruptData)?)
        .bind(i32::try_from(exchange.exchanges).map_err(|_| RepositoryError::CorruptData)?)
        .bind(column(|change| change.inventory_id.get()))
        .bind(column(|change| i64::from(change.type_id)))
        .bind(column(|change| {
            i64::from(change.before) - i64::from(change.after)
        }))
        .bind(granted.0)
        .bind(grant_type)
        .bind(grant_quantity)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(MagicBoxOutcome::Exchanged {
            removed,
            granted: InventoryQuantityChange {
                inventory_id: inventory_id(granted.0)?,
                type_id: exchange.grant.type_id.get(),
                before: to_u32(granted.1)?,
                after: to_u32(granted.2)?,
            },
        })
    }
}

async fn insert_granted(
    transaction: &mut Transaction<'_, Postgres>,
    account_id: AccountId,
    type_id: i64,
    quantity: i64,
    class: &str,
) -> Result<i64, RepositoryError> {
    sqlx::query_scalar(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(account_id.get())
    .bind(type_id)
    .bind(format!("magicbox.{}", uuid::Uuid::new_v4().simple()))
    .bind(quantity)
    .bind(class)
    .fetch_one(&mut **transaction)
    .await
    .map_err(repository_db_error)
}
