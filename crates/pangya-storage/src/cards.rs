//! Card Holic inventory changes (issue #5).

use pangya_domain::{CardPackOpen, CardPackOpened, CardStack, EconomyCommit, EconomyError};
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
}
