//! Card Holic inventory changes (issue #5).

use pangya_domain::{
    ActiveSpecialCard, CardExchange, CardExchanged, CardPackOpen, CardPackOpened, CardSlotChange,
    CardSlotChangeKind, CardSlotChanged, CardStack, EconomyCommit, EconomyError, MatchCardBonus,
    MatchCardBonusGranted, SpecialCardEffect, SpecialCardUse, SpecialCardUsed,
};

use super::*;
use crate::economy::{
    economy_db_error, lock_economy_account, lock_operation, lock_profile_pang,
    validate_operation_id,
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

impl PgRepository {
    /// Exchanges three owned cards and the fee for one new card (client `0x0155`), or replays
    /// the committed result for the same operation key.
    ///
    /// SuperSS checks each card only for a quantity of one, so three copies of one id pass
    /// with a single card owned (`GAME/channel.cpp:12900-12919`); here each input is a distinct
    /// row. It also charges the Pang after the cards moved (`:12983`); here an unaffordable fee
    /// refuses before anything changes.
    pub(crate) async fn exchange_cards_economy(
        &self,
        request: CardExchange,
    ) -> Result<EconomyCommit<CardExchanged>, EconomyError> {
        validate_operation_id(request.operation_id)?;
        let cost = i64::try_from(request.pang_cost).map_err(|_| EconomyError::Invalid)?;
        if cost <= 0 {
            return Err(EconomyError::Invalid);
        }
        let input_types: Vec<i64> = request
            .cards
            .iter()
            .map(|card| i64::from(card.get()))
            .collect();
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        lock_operation(&mut transaction, request.operation_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT account_id, input_type_ids, input_inventory_ids, pang_cost, \
                    result_pang_balance, result_type_id, result_inventory_id \
             FROM card_exchange_operations WHERE operation_id = $1",
        )
        .bind(request.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        {
            let get = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
            let stored_types: Vec<i64> = row.try_get("input_type_ids").map_err(economy_db_error)?;
            let stored_ids: Vec<i64> = row
                .try_get("input_inventory_ids")
                .map_err(economy_db_error)?;
            if get("account_id")? != request.account_id.get()
                || stored_types != input_types
                || get("pang_cost")? != cost
            {
                return Err(EconomyError::IdempotencyDrift);
            }
            let removed = exchange_removed(&stored_ids, &stored_types)?;
            let result = CardExchanged {
                removed,
                granted: stack(get("result_inventory_id")?, get("result_type_id")?, 1)?,
                pang_cost: request.pang_cost,
                pang_balance: u64::try_from(get("result_pang_balance")?)
                    .map_err(|_| EconomyError::CorruptData)?,
            };
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(EconomyCommit::Replayed(result));
        }
        lock_economy_account(&mut transaction, request.account_id).await?;
        let pang = lock_profile_pang(&mut transaction, request.account_id).await?;
        let mut taken: Vec<i64> = Vec::with_capacity(3);
        for type_id in &input_types {
            let id: i64 = sqlx::query_scalar(
                "SELECT id FROM inventory_items \
                 WHERE account_id = $1 AND item_type_id = $2 AND inventory_class = 'card' \
                   AND NOT (id = ANY($3)) \
                 ORDER BY id LIMIT 1 FOR UPDATE",
            )
            .bind(request.account_id.get())
            .bind(type_id)
            .bind(&taken)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(economy_db_error)?
            .ok_or(EconomyError::NotOwned)?;
            taken.push(id);
        }
        if pang < cost {
            return Err(EconomyError::InsufficientPang);
        }
        let balance = pang - cost;
        sqlx::query("DELETE FROM inventory_items WHERE id = ANY($1)")
            .bind(&taken)
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
        sqlx::query("UPDATE profiles SET pang = $2, updated_at = now() WHERE account_id = $1")
            .bind(request.account_id.get())
            .bind(balance)
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
        let key = format!("card.{}.x", request.operation_id.get());
        let granted: i64 = sqlx::query_scalar(
            "INSERT INTO inventory_items \
             (account_id, item_type_id, starter_key, quantity, inventory_class) \
             VALUES ($1, $2, $3, 1, 'card') RETURNING id",
        )
        .bind(request.account_id.get())
        .bind(i64::from(request.result.get()))
        .bind(&key)
        .fetch_one(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        sqlx::query(
            "INSERT INTO card_exchange_operations \
             (operation_id, account_id, input_type_ids, input_inventory_ids, pang_cost, \
              result_pang_balance, result_type_id, result_inventory_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(&input_types)
        .bind(&taken)
        .bind(cost)
        .bind(balance)
        .bind(i64::from(request.result.get()))
        .bind(granted)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(EconomyCommit::Committed(CardExchanged {
            removed: exchange_removed(&taken, &input_types)?,
            granted: stack(granted, i64::from(request.result.get()), 1)?,
            pang_cost: request.pang_cost,
            pang_balance: u64::try_from(balance).map_err(|_| EconomyError::CorruptData)?,
        }))
    }
}

fn exchange_removed(ids: &[i64], types: &[i64]) -> Result<[CardStack; 3], EconomyError> {
    let [a, b, c] = ids else {
        return Err(EconomyError::CorruptData);
    };
    let [ta, tb, tc] = types else {
        return Err(EconomyError::CorruptData);
    };
    Ok([stack(*a, *ta, 0)?, stack(*b, *tb, 0)?, stack(*c, *tc, 0)?])
}

/// Uses up one unit of a locked inventory row, deleting it at zero.
impl PgRepository {
    /// Uses one owned special card for client `0x00BD`, or replays the committed result for the
    /// same operation key.
    ///
    /// Follows SuperSS `channel::requestUseCardSpecial` (`GAME/channel.cpp:13054-13320`): one
    /// card of that type leaves the inventory; experience and Pang are paid at once; a timed
    /// card extends a running effect of the same card from its end, and otherwise starts its
    /// effect now, replacing whatever card held that effect type.
    pub(crate) async fn use_special_card_economy(
        &self,
        request: SpecialCardUse,
    ) -> Result<EconomyCommit<SpecialCardUsed>, EconomyError> {
        validate_operation_id(request.operation_id)?;
        if let SpecialCardEffect::Timed { minutes: 0, .. } = request.effect {
            return Err(EconomyError::Invalid);
        }
        let card_type = i64::from(request.card_type_id.get());
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        lock_operation(&mut transaction, request.operation_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT account_id, card_inventory_id, card_type_id, card_quantity_after, effect, \
                    amount, started_at, expires_at, pang_after, experience_after \
             FROM special_card_uses WHERE operation_id = $1",
        )
        .bind(request.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        {
            let get_i64 = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
            if get_i64("account_id")? != request.account_id.get()
                || get_i64("card_type_id")? != card_type
            {
                return Err(EconomyError::IdempotencyDrift);
            }
            let effect: Option<i32> = row.try_get("effect").map_err(economy_db_error)?;
            let amount: Option<i32> = row.try_get("amount").map_err(economy_db_error)?;
            let started: Option<DateTime<Utc>> =
                row.try_get("started_at").map_err(economy_db_error)?;
            let expires: Option<DateTime<Utc>> =
                row.try_get("expires_at").map_err(economy_db_error)?;
            let timed = match (effect, amount, started, expires) {
                (Some(effect), Some(amount), Some(started), Some(expires)) => {
                    Some(active_card(card_type, effect, amount, started, expires)?)
                }
                _ => None,
            };
            let result = SpecialCardUsed {
                card: stack(
                    get_i64("card_inventory_id")?,
                    card_type,
                    get_i64("card_quantity_after")?,
                )?,
                timed,
                pang: balance(get_i64("pang_after")?)?,
                experience: balance(get_i64("experience_after")?)?,
            };
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(EconomyCommit::Replayed(result));
        }
        lock_economy_account(&mut transaction, request.account_id).await?;
        let card_id: i64 = sqlx::query_scalar(
            "SELECT id FROM inventory_items \
             WHERE account_id = $1 AND item_type_id = $2 AND inventory_class = 'card' \
             ORDER BY id LIMIT 1 FOR UPDATE",
        )
        .bind(request.account_id.get())
        .bind(card_type)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        .ok_or(EconomyError::NotOwned)?;
        let card = use_one(&mut transaction, card_id, request.card_type_id).await?;
        let profile =
            sqlx::query("SELECT pang, experience FROM profiles WHERE account_id = $1 FOR UPDATE")
                .bind(request.account_id.get())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(economy_db_error)?
                .ok_or(EconomyError::CorruptData)?;
        let mut pang: i64 = profile.try_get("pang").map_err(economy_db_error)?;
        let mut experience: i64 = profile.try_get("experience").map_err(economy_db_error)?;
        let mut timed = None;
        match request.effect {
            SpecialCardEffect::Experience(amount) => {
                experience = experience
                    .checked_add(i64::from(amount))
                    .ok_or(EconomyError::Invalid)?;
            }
            SpecialCardEffect::Pang(amount) => {
                pang = pang
                    .checked_add(i64::from(amount))
                    .ok_or(EconomyError::Invalid)?;
            }
            SpecialCardEffect::Timed {
                effect,
                amount,
                minutes,
            } => {
                let running = sqlx::query(
                    "SELECT card_type_id, started_at, expires_at FROM special_card_effects \
                     WHERE account_id = $1 AND effect = $2 AND expires_at > now() FOR UPDATE",
                )
                .bind(request.account_id.get())
                .bind(i32::from(effect))
                .fetch_optional(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
                let extend = match &running {
                    Some(row) => {
                        let running_type: i64 =
                            row.try_get("card_type_id").map_err(economy_db_error)?;
                        if running_type == card_type {
                            let started: DateTime<Utc> =
                                row.try_get("started_at").map_err(economy_db_error)?;
                            let expires: DateTime<Utc> =
                                row.try_get("expires_at").map_err(economy_db_error)?;
                            Some((started, expires))
                        } else {
                            None
                        }
                    }
                    None => None,
                };
                let row = sqlx::query(
                    "INSERT INTO special_card_effects \
                     (account_id, effect, card_type_id, amount, started_at, expires_at) \
                     VALUES ($1, $2, $3, $4, COALESCE($5, now()), \
                             COALESCE($6, now()) + make_interval(mins => $7)) \
                     ON CONFLICT (account_id, effect) DO UPDATE SET \
                       card_type_id = EXCLUDED.card_type_id, amount = EXCLUDED.amount, \
                       started_at = EXCLUDED.started_at, expires_at = EXCLUDED.expires_at \
                     RETURNING started_at, expires_at",
                )
                .bind(request.account_id.get())
                .bind(i32::from(effect))
                .bind(card_type)
                .bind(i32::from(amount))
                .bind(extend.map(|(started, _)| started))
                .bind(extend.map(|(_, expires)| expires))
                .bind(i32::from(minutes))
                .fetch_one(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
                let started: DateTime<Utc> = row.try_get("started_at").map_err(economy_db_error)?;
                let expires: DateTime<Utc> = row.try_get("expires_at").map_err(economy_db_error)?;
                timed = Some(active_card(
                    card_type,
                    i32::from(effect),
                    i32::from(amount),
                    started,
                    expires,
                )?);
            }
        }
        sqlx::query(
            "UPDATE profiles SET pang = $2, experience = $3, rank = $4, updated_at = now() \
             WHERE account_id = $1",
        )
        .bind(request.account_id.get())
        .bind(pang)
        .bind(experience)
        .bind(persisted_level(experience))
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        let window = timed.map(|card| {
            (
                DateTime::<Utc>::from_timestamp(card.started_at, 0),
                DateTime::<Utc>::from_timestamp(card.expires_at, 0),
            )
        });
        sqlx::query(
            "INSERT INTO special_card_uses \
             (operation_id, account_id, card_inventory_id, card_type_id, card_quantity_after, \
              effect, amount, started_at, expires_at, pang_after, experience_after) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(card.inventory_id.get())
        .bind(card_type)
        .bind(i64::from(card.quantity))
        .bind(timed.map(|card| i32::from(card.effect)))
        .bind(timed.map(|card| i32::from(card.amount)))
        .bind(window.and_then(|(started, _)| started))
        .bind(window.and_then(|(_, expires)| expires))
        .bind(pang)
        .bind(experience)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(EconomyCommit::Committed(SpecialCardUsed {
            card,
            timed,
            pang: balance(pang)?,
            experience: balance(experience)?,
        }))
    }

    /// The account's special-card effects that have not run out.
    pub(crate) async fn active_special_cards_economy(
        &self,
        account_id: AccountId,
    ) -> Result<Vec<ActiveSpecialCard>, EconomyError> {
        let rows = sqlx::query(
            "SELECT effect, card_type_id, amount, started_at, expires_at \
             FROM special_card_effects WHERE account_id = $1 AND expires_at > now() \
             ORDER BY effect",
        )
        .bind(account_id.get())
        .fetch_all(&self.pool)
        .await
        .map_err(economy_db_error)?;
        rows.iter()
            .map(|row| {
                active_card(
                    row.try_get("card_type_id").map_err(economy_db_error)?,
                    row.try_get("effect").map_err(economy_db_error)?,
                    row.try_get("amount").map_err(economy_db_error)?,
                    row.try_get("started_at").map_err(economy_db_error)?,
                    row.try_get("expires_at").map_err(economy_db_error)?,
                )
            })
            .collect()
    }
}

impl PgRepository {
    /// Pays one match card bonus on top of a settled match, or returns the one already paid for
    /// that match and player. The profile row is locked first, so two settlements of one match
    /// pay once.
    pub(crate) async fn grant_match_card_bonus_economy(
        &self,
        request: MatchCardBonus,
    ) -> Result<Option<MatchCardBonusGranted>, EconomyError> {
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        let profile =
            sqlx::query("SELECT pang, experience FROM profiles WHERE account_id = $1 FOR UPDATE")
                .bind(request.account_id.get())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(economy_db_error)?
                .ok_or(EconomyError::NotOwned)?;
        if let Some(row) = sqlx::query(
            "SELECT pang_bonus, experience_bonus, pang_after, experience_after \
             FROM match_card_bonuses WHERE match_id = $1 AND account_id = $2",
        )
        .bind(request.match_id.get())
        .bind(request.account_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        {
            let get = |name: &str| {
                row.try_get::<i64, _>(name)
                    .map_err(economy_db_error)
                    .and_then(balance)
            };
            let granted = MatchCardBonusGranted {
                pang: get("pang_bonus")?,
                experience: get("experience_bonus")?,
                pang_balance: get("pang_after")?,
                experience_balance: get("experience_after")?,
            };
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(Some(granted));
        }
        if request.pang == 0 && request.experience == 0 {
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(None);
        }
        let pang_bonus = i64::try_from(request.pang).map_err(|_| EconomyError::Invalid)?;
        let experience_bonus =
            i64::try_from(request.experience).map_err(|_| EconomyError::Invalid)?;
        let pang: i64 = profile.try_get("pang").map_err(economy_db_error)?;
        let experience: i64 = profile.try_get("experience").map_err(economy_db_error)?;
        let pang = pang.checked_add(pang_bonus).ok_or(EconomyError::Invalid)?;
        let experience = experience
            .checked_add(experience_bonus)
            .ok_or(EconomyError::Invalid)?;
        sqlx::query(
            "UPDATE profiles SET pang = $2, experience = $3, rank = $4, updated_at = now() \
             WHERE account_id = $1",
        )
        .bind(request.account_id.get())
        .bind(pang)
        .bind(experience)
        .bind(persisted_level(experience))
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        sqlx::query(
            "INSERT INTO match_card_bonuses \
             (match_id, account_id, pang_bonus, experience_bonus, pang_after, experience_after) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(request.match_id.get())
        .bind(request.account_id.get())
        .bind(pang_bonus)
        .bind(experience_bonus)
        .bind(pang)
        .bind(experience)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(Some(MatchCardBonusGranted {
            pang: request.pang,
            experience: request.experience,
            pang_balance: balance(pang)?,
            experience_balance: balance(experience)?,
        }))
    }
}

fn balance(value: i64) -> Result<u64, EconomyError> {
    u64::try_from(value).map_err(|_| EconomyError::CorruptData)
}

fn active_card(
    card_type: i64,
    effect: i32,
    amount: i32,
    started: DateTime<Utc>,
    expires: DateTime<Utc>,
) -> Result<ActiveSpecialCard, EconomyError> {
    Ok(ActiveSpecialCard {
        card_type_id: ItemTypeId::try_from(card_type).map_err(|_| EconomyError::CorruptData)?,
        effect: u16::try_from(effect).map_err(|_| EconomyError::CorruptData)?,
        amount: u16::try_from(amount).map_err(|_| EconomyError::CorruptData)?,
        started_at: started.timestamp(),
        expires_at: expires.timestamp(),
    })
}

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
