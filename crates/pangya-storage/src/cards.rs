//! Card Holic inventory changes (issue #5).

use pangya_domain::{
    CardPackOpen, CardPackOpened, CardSlotChange, CardSlotChangeKind, CardSlotChanged, CardStack,
    EconomyCommit, EconomyError,
};
use sqlx::Row as _;

use super::*;
use crate::economy::{
    economy_db_error, lock_economy_account, lock_operation, validate_operation_id,
};

/// Most cards one opening may grant; the largest reference pack draws three.
const MAX_DRAWN_CARDS: usize = 10;

fn stack(inventory_id: i64, type_id: i64, quantity: i64) -> Result<CardStack, EconomyError> {
    Ok(CardStack {
        inventory_id: InventoryItemId::new(inventory_id).map_err(|_| EconomyError::CorruptData)?,
        item_type_id: ItemTypeId::try_from(type_id).map_err(|_| EconomyError::CorruptData)?,
        quantity: u32::try_from(quantity).map_err(|_| EconomyError::CorruptData)?,
    })
}

impl PgRepository {
    /// Opens one owned card pack for client `0x00CA`, or replays the committed draw for the same
    /// operation key.
    ///
    /// Cards are `quantity = 1` inventory rows here (`0012_widen_inventory_classes.sql`), so each
    /// drawn card is a new row; the pack row loses one unit and goes when it reaches zero.
    pub(crate) async fn open_card_pack_economy(
        &self,
        request: CardPackOpen,
    ) -> Result<EconomyCommit<CardPackOpened>, EconomyError> {
        validate_operation_id(request.operation_id)?;
        if request.cards.is_empty() || request.cards.len() > MAX_DRAWN_CARDS {
            return Err(EconomyError::Invalid);
        }
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        lock_operation(&mut transaction, request.operation_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT account_id, pack_inventory_id, pack_type_id, pack_quantity_after \
             FROM card_pack_operations WHERE operation_id = $1",
        )
        .bind(request.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        {
            let account: i64 = row.try_get("account_id").map_err(economy_db_error)?;
            let pack_id: i64 = row.try_get("pack_inventory_id").map_err(economy_db_error)?;
            let pack_type: i64 = row.try_get("pack_type_id").map_err(economy_db_error)?;
            if account != request.account_id.get()
                || pack_id != request.pack_inventory_id.get()
                || pack_type != i64::from(request.pack_type_id.get())
            {
                return Err(EconomyError::IdempotencyDrift);
            }
            let pack = stack(
                pack_id,
                pack_type,
                row.try_get("pack_quantity_after")
                    .map_err(economy_db_error)?,
            )?;
            let cards = sqlx::query(
                "SELECT inventory_id, card_type_id, quantity_after FROM card_pack_operation_cards \
                 WHERE operation_id = $1 ORDER BY ordinal",
            )
            .bind(request.operation_id.get())
            .fetch_all(&mut *transaction)
            .await
            .map_err(economy_db_error)?
            .iter()
            .map(|card| {
                stack(
                    card.try_get("inventory_id").map_err(economy_db_error)?,
                    card.try_get("card_type_id").map_err(economy_db_error)?,
                    card.try_get("quantity_after").map_err(economy_db_error)?,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(EconomyCommit::Replayed(CardPackOpened { pack, cards }));
        }
        lock_economy_account(&mut transaction, request.account_id).await?;
        // SuperSS consumes whatever row the id names whatever type the client claimed
        // (`GAME/channel.cpp:12676-12708`); here the row must be the named pack.
        let row = sqlx::query(
            "SELECT item_type_id, quantity, inventory_class FROM inventory_items \
             WHERE account_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(request.account_id.get())
        .bind(request.pack_inventory_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        .ok_or(EconomyError::NotOwned)?;
        let row_type: i64 = row.try_get("item_type_id").map_err(economy_db_error)?;
        let quantity: i64 = row.try_get("quantity").map_err(economy_db_error)?;
        let class: String = row.try_get("inventory_class").map_err(economy_db_error)?;
        if row_type != i64::from(request.pack_type_id.get()) || class != "card" {
            return Err(EconomyError::Incompatible);
        }
        if quantity < 1 {
            return Err(EconomyError::Depleted);
        }
        let pack_after = quantity - 1;
        if pack_after == 0 {
            sqlx::query("DELETE FROM inventory_items WHERE id = $1")
                .bind(request.pack_inventory_id.get())
                .execute(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
        } else {
            sqlx::query(
                "UPDATE inventory_items SET quantity = $2, updated_at = now() WHERE id = $1",
            )
            .bind(request.pack_inventory_id.get())
            .bind(pack_after)
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
        }
        sqlx::query(
            "INSERT INTO card_pack_operations \
             (operation_id, account_id, pack_inventory_id, pack_type_id, pack_quantity_after) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(request.pack_inventory_id.get())
        .bind(i64::from(request.pack_type_id.get()))
        .bind(pack_after)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        let mut cards = Vec::with_capacity(request.cards.len());
        for (ordinal, card_type) in request.cards.iter().enumerate() {
            let key = format!("card.{}.{ordinal}", request.operation_id.get());
            let inventory_id: i64 = sqlx::query_scalar(
                "INSERT INTO inventory_items \
                 (account_id, item_type_id, starter_key, quantity, inventory_class) \
                 VALUES ($1, $2, $3, 1, 'card') RETURNING id",
            )
            .bind(request.account_id.get())
            .bind(i64::from(card_type.get()))
            .bind(&key)
            .fetch_one(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
            sqlx::query(
                "INSERT INTO card_pack_operation_cards \
                 (operation_id, ordinal, inventory_id, card_type_id, quantity_after) \
                 VALUES ($1, $2, $3, $4, 1)",
            )
            .bind(request.operation_id.get())
            .bind(i16::try_from(ordinal).map_err(|_| EconomyError::Invalid)?)
            .bind(inventory_id)
            .bind(i64::from(card_type.get()))
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
            cards.push(stack(inventory_id, i64::from(card_type.get()), 1)?);
        }
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(EconomyCommit::Committed(CardPackOpened {
            pack: stack(
                request.pack_inventory_id.get(),
                i64::from(request.pack_type_id.get()),
                pack_after,
            )?,
            cards,
        }))
    }

    /// Changes one character card slot for client `0x018A`/`0x018B`/`0x018C`, or replays the
    /// committed result for the same operation key.
    ///
    /// Follows SuperSS `channel::requestCharacterCardEquip`/`…WithPatcher`/`…Remove`
    /// (`GAME/channel.cpp:7699-8385`): the character and the card or remover must be owned under
    /// the ids and type ids the client named; equipping takes the card out of the card inventory
    /// into an empty slot; removing uses up one remover and returns the card as a new row.
    pub(crate) async fn change_card_slot_economy(
        &self,
        request: CardSlotChange,
    ) -> Result<EconomyCommit<CardSlotChanged>, EconomyError> {
        validate_operation_id(request.operation_id)?;
        if !(1..=12).contains(&request.slot) {
            return Err(EconomyError::Invalid);
        }
        let command = match request.kind {
            CardSlotChangeKind::Equip { .. } => "equip",
            CardSlotChangeKind::Remove { .. } => "remove",
        };
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        lock_operation(&mut transaction, request.operation_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT account_id, command, character_id, slot, card_type_id, card_inventory_id, \
                    card_quantity_after, tool_inventory_id, tool_type_id, tool_quantity_after \
             FROM card_slot_operations WHERE operation_id = $1",
        )
        .bind(request.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        {
            let get_i64 = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
            let stored_command: String = row.try_get("command").map_err(economy_db_error)?;
            let stored_slot: i16 = row.try_get("slot").map_err(economy_db_error)?;
            if get_i64("account_id")? != request.account_id.get()
                || stored_command != command
                || get_i64("character_id")? != request.character_id.get()
                || stored_slot != i16::from(request.slot)
            {
                return Err(EconomyError::IdempotencyDrift);
            }
            let card_type = get_i64("card_type_id")?;
            let tool_id: Option<i64> =
                row.try_get("tool_inventory_id").map_err(economy_db_error)?;
            let tool_type: Option<i64> = row.try_get("tool_type_id").map_err(economy_db_error)?;
            let tool_after: Option<i64> = row
                .try_get("tool_quantity_after")
                .map_err(economy_db_error)?;
            let tool = match (tool_id, tool_type, tool_after) {
                (Some(id), Some(type_id), Some(after)) => Some(stack(id, type_id, after)?),
                _ => None,
            };
            let result = CardSlotChanged {
                card_type_id: ItemTypeId::try_from(card_type)
                    .map_err(|_| EconomyError::CorruptData)?,
                card: stack(
                    get_i64("card_inventory_id")?,
                    card_type,
                    get_i64("card_quantity_after")?,
                )?,
                tool,
            };
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(EconomyCommit::Replayed(result));
        }
        lock_economy_account(&mut transaction, request.account_id).await?;
        let character_type: i64 = sqlx::query_scalar(
            "SELECT item_type_id FROM characters WHERE account_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(request.account_id.get())
        .bind(request.character_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        .ok_or(EconomyError::NotOwned)?;
        if character_type != i64::from(request.character_type_id.get()) {
            return Err(EconomyError::NotOwned);
        }
        let occupant: Option<i64> = sqlx::query_scalar(
            "SELECT card_type_id FROM character_card_slots \
             WHERE character_id = $1 AND slot = $2 FOR UPDATE",
        )
        .bind(request.character_id.get())
        .bind(i16::from(request.slot))
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        let result = match request.kind {
            CardSlotChangeKind::Equip {
                card_inventory_id,
                card_type_id,
                tool_type_id,
            } => {
                if occupant.is_some() {
                    return Err(EconomyError::Incompatible);
                }
                let card = sqlx::query(
                    "SELECT item_type_id, inventory_class FROM inventory_items \
                     WHERE account_id = $1 AND id = $2 FOR UPDATE",
                )
                .bind(request.account_id.get())
                .bind(card_inventory_id.get())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(economy_db_error)?
                .ok_or(EconomyError::NotOwned)?;
                let owned_type: i64 = card.try_get("item_type_id").map_err(economy_db_error)?;
                let class: String = card.try_get("inventory_class").map_err(economy_db_error)?;
                if owned_type != i64::from(card_type_id.get()) || class != "card" {
                    return Err(EconomyError::NotOwned);
                }
                let tool = match tool_type_id {
                    Some(tool_type) => {
                        let row = sqlx::query(
                            "SELECT id FROM inventory_items \
                             WHERE account_id = $1 AND item_type_id = $2 \
                               AND inventory_class IN ('consumable', 'legacy') \
                             ORDER BY id LIMIT 1 FOR UPDATE",
                        )
                        .bind(request.account_id.get())
                        .bind(i64::from(tool_type.get()))
                        .fetch_optional(&mut *transaction)
                        .await
                        .map_err(economy_db_error)?
                        .ok_or(EconomyError::NotOwned)?;
                        let id: i64 = row.try_get("id").map_err(economy_db_error)?;
                        Some(use_one(&mut transaction, id, tool_type).await?)
                    }
                    None => None,
                };
                sqlx::query("DELETE FROM inventory_items WHERE id = $1")
                    .bind(card_inventory_id.get())
                    .execute(&mut *transaction)
                    .await
                    .map_err(economy_db_error)?;
                sqlx::query(
                    "INSERT INTO character_card_slots (account_id, character_id, slot, card_type_id) \
                     VALUES ($1, $2, $3, $4)",
                )
                .bind(request.account_id.get())
                .bind(request.character_id.get())
                .bind(i16::from(request.slot))
                .bind(i64::from(card_type_id.get()))
                .execute(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
                CardSlotChanged {
                    card_type_id,
                    card: stack(card_inventory_id.get(), i64::from(card_type_id.get()), 0)?,
                    tool,
                }
            }
            CardSlotChangeKind::Remove {
                tool_inventory_id,
                tool_type_id,
            } => {
                let card_type = occupant.ok_or(EconomyError::Invalid)?;
                let tool_type: i64 = sqlx::query_scalar(
                    "SELECT item_type_id FROM inventory_items \
                     WHERE account_id = $1 AND id = $2 \
                       AND inventory_class IN ('consumable', 'legacy') FOR UPDATE",
                )
                .bind(request.account_id.get())
                .bind(tool_inventory_id.get())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(economy_db_error)?
                .ok_or(EconomyError::NotOwned)?;
                if tool_type != i64::from(tool_type_id.get()) {
                    return Err(EconomyError::NotOwned);
                }
                let tool = use_one(&mut transaction, tool_inventory_id.get(), tool_type_id).await?;
                sqlx::query(
                    "DELETE FROM character_card_slots WHERE character_id = $1 AND slot = $2",
                )
                .bind(request.character_id.get())
                .bind(i16::from(request.slot))
                .execute(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
                let key = format!("card.{}.r", request.operation_id.get());
                let returned: i64 = sqlx::query_scalar(
                    "INSERT INTO inventory_items \
                     (account_id, item_type_id, starter_key, quantity, inventory_class) \
                     VALUES ($1, $2, $3, 1, 'card') RETURNING id",
                )
                .bind(request.account_id.get())
                .bind(card_type)
                .bind(&key)
                .fetch_one(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
                CardSlotChanged {
                    card_type_id: ItemTypeId::try_from(card_type)
                        .map_err(|_| EconomyError::CorruptData)?,
                    card: stack(returned, card_type, 1)?,
                    tool: Some(tool),
                }
            }
        };
        sqlx::query(
            "INSERT INTO card_slot_operations \
             (operation_id, account_id, command, character_id, slot, card_type_id, \
              card_inventory_id, card_quantity_after, tool_inventory_id, tool_type_id, \
              tool_quantity_after) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(command)
        .bind(request.character_id.get())
        .bind(i16::from(request.slot))
        .bind(i64::from(result.card_type_id.get()))
        .bind(result.card.inventory_id.get())
        .bind(i64::from(result.card.quantity))
        .bind(result.tool.map(|tool| tool.inventory_id.get()))
        .bind(result.tool.map(|tool| i64::from(tool.item_type_id.get())))
        .bind(result.tool.map(|tool| i64::from(tool.quantity)))
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(EconomyCommit::Committed(result))
    }
}

/// Uses up one unit of a locked inventory row, deleting it at zero.
async fn use_one(
    transaction: &mut Transaction<'_, Postgres>,
    inventory_id: i64,
    type_id: ItemTypeId,
) -> Result<CardStack, EconomyError> {
    let quantity: i64 = sqlx::query_scalar("SELECT quantity FROM inventory_items WHERE id = $1")
        .bind(inventory_id)
        .fetch_one(&mut **transaction)
        .await
        .map_err(economy_db_error)?;
    if quantity < 1 {
        return Err(EconomyError::Depleted);
    }
    let after = quantity - 1;
    if after == 0 {
        sqlx::query("DELETE FROM inventory_items WHERE id = $1")
            .bind(inventory_id)
            .execute(&mut **transaction)
            .await
            .map_err(economy_db_error)?;
    } else {
        sqlx::query("UPDATE inventory_items SET quantity = $2, updated_at = now() WHERE id = $1")
            .bind(inventory_id)
            .bind(after)
            .execute(&mut **transaction)
            .await
            .map_err(economy_db_error)?;
    }
    stack(inventory_id, i64::from(type_id.get()), after)
}
