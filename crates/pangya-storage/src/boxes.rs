//! Box openings (issue #13, client `0x00EF`).
//!
//! SuperSS's `channel::requestOpenBoxMail` (`Game Server/GAME/channel.cpp:11671-12203`) spends
//! the box (and the Spinning Cube's key), files what the opening itself gives, and mails the
//! drawn prize. Here every step commits together or not at all; SuperSS rolls nothing back when a
//! later step fails.

use pangya_domain::{BoxOpen, BoxOpened, EconomyCommit, EconomyError, MailClaimedItem};

use super::*;
use crate::economy::{
    economy_db_error, lock_economy_account, lock_operation, lock_profile_pang,
    validate_operation_id,
};
use crate::mail::grant_claimed_item;

/// Most items one opening files besides the mailed prize.
const MAX_GRANTS: usize = 4;

fn claimed(
    inventory_id: i64,
    type_id: i64,
    before: i64,
    after: i64,
) -> Result<MailClaimedItem, EconomyError> {
    Ok(MailClaimedItem {
        inventory_id: InventoryItemId::new(inventory_id).map_err(|_| EconomyError::CorruptData)?,
        item_type_id: ItemTypeId::try_from(type_id).map_err(|_| EconomyError::CorruptData)?,
        quantity_before: u32::try_from(before).map_err(|_| EconomyError::CorruptData)?,
        quantity_after: u32::try_from(after).map_err(|_| EconomyError::CorruptData)?,
    })
}

fn to_u64(value: i64) -> Result<u64, EconomyError> {
    u64::try_from(value).map_err(|_| EconomyError::CorruptData)
}

/// Spends one unit of the account's first stack of `type_id`, or `NotOwned`.
async fn spend_one(
    transaction: &mut Transaction<'_, Postgres>,
    account_id: AccountId,
    type_id: ItemTypeId,
) -> Result<MailClaimedItem, EconomyError> {
    let row = sqlx::query(
        "SELECT id, quantity FROM inventory_items \
         WHERE account_id = $1 AND item_type_id = $2 \
           AND inventory_class IN ('consumable', 'legacy') AND quantity > 0 \
         ORDER BY id LIMIT 1 FOR UPDATE",
    )
    .bind(account_id.get())
    .bind(i64::from(type_id.get()))
    .fetch_optional(&mut **transaction)
    .await
    .map_err(economy_db_error)?
    .ok_or(EconomyError::NotOwned)?;
    let id: i64 = row.try_get("id").map_err(economy_db_error)?;
    let quantity: i64 = row.try_get("quantity").map_err(economy_db_error)?;
    let after = quantity - 1;
    if after == 0 {
        sqlx::query("DELETE FROM inventory_items WHERE id = $1")
            .bind(id)
            .execute(&mut **transaction)
            .await
            .map_err(economy_db_error)?;
    } else {
        sqlx::query("UPDATE inventory_items SET quantity = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(after)
            .execute(&mut **transaction)
            .await
            .map_err(economy_db_error)?;
    }
    claimed(id, i64::from(type_id.get()), quantity, after)
}

impl PgRepository {
    /// Opens one box for client `0x00EF`, or replays the committed opening for the same
    /// operation key.
    pub(crate) async fn open_box_economy(
        &self,
        request: BoxOpen,
    ) -> Result<EconomyCommit<BoxOpened>, EconomyError> {
        validate_operation_id(request.operation_id)?;
        if request.grants.len() > MAX_GRANTS
            || request.prize.quantity == 0
            || request.message.len() > pangya_domain::MAX_MAIL_MESSAGE_BYTES
            || request.sender_name.is_empty()
        {
            return Err(EconomyError::Invalid);
        }
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        lock_operation(&mut transaction, request.operation_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT account_id, box_type_id, box_inventory_id, box_quantity_after, key_type_id, \
                    key_inventory_id, key_quantity_after, mail_id, prize_type_id, \
                    prize_quantity, pang_balance, points_balance \
             FROM box_opens WHERE operation_id = $1",
        )
        .bind(request.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        {
            let get = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
            let maybe = |name: &str| {
                row.try_get::<Option<i64>, _>(name)
                    .map_err(economy_db_error)
            };
            if get("account_id")? != request.account_id.get() {
                return Err(EconomyError::IdempotencyDrift);
            }
            let box_after = get("box_quantity_after")?;
            let box_item = claimed(
                get("box_inventory_id")?,
                get("box_type_id")?,
                box_after + 1,
                box_after,
            )?;
            let key = match (
                maybe("key_inventory_id")?,
                maybe("key_type_id")?,
                maybe("key_quantity_after")?,
            ) {
                (Some(id), Some(type_id), Some(after)) => {
                    Some(claimed(id, type_id, after + 1, after)?)
                }
                _ => None,
            };
            let grants = sqlx::query(
                "SELECT inventory_id, item_type_id, quantity_before, quantity_after \
                 FROM box_open_grants WHERE operation_id = $1 ORDER BY ordinal",
            )
            .bind(request.operation_id.get())
            .fetch_all(&mut *transaction)
            .await
            .map_err(economy_db_error)?
            .iter()
            .map(|grant| {
                let get = |name: &str| grant.try_get::<i64, _>(name).map_err(economy_db_error);
                claimed(
                    get("inventory_id")?,
                    get("item_type_id")?,
                    get("quantity_before")?,
                    get("quantity_after")?,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
            let prize_quantity: i32 = row.try_get("prize_quantity").map_err(economy_db_error)?;
            let result = BoxOpened {
                box_item,
                key,
                grants,
                mail_id: get("mail_id")?,
                prize: pangya_domain::MailAttachment {
                    item_type_id: ItemTypeId::try_from(get("prize_type_id")?)
                        .map_err(|_| EconomyError::CorruptData)?,
                    quantity: u32::try_from(prize_quantity)
                        .map_err(|_| EconomyError::CorruptData)?,
                },
                pang_balance: to_u64(get("pang_balance")?)?,
                points: to_u64(get("points_balance")?)?,
            };
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(EconomyCommit::Replayed(result));
        }
        lock_economy_account(&mut transaction, request.account_id).await?;
        let pang = lock_profile_pang(&mut transaction, request.account_id).await?;
        let box_item = spend_one(&mut transaction, request.account_id, request.box_type_id).await?;
        let key = match request.key_type_id {
            Some(key) => Some(spend_one(&mut transaction, request.account_id, key).await?),
            None => None,
        };
        let points: i64 = sqlx::query_scalar("SELECT points FROM profiles WHERE account_id = $1")
            .bind(request.account_id.get())
            .fetch_one(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
        let prize_quantity =
            i32::try_from(request.prize.quantity).map_err(|_| EconomyError::Invalid)?;
        let mail_id: i64 = sqlx::query_scalar(
            "INSERT INTO mails (operation_id, recipient_account_id, sender_account_id, \
                 sender_name, kind, message, pang_cost, sender_pang_after) \
             VALUES ($1, $2, NULL, $3, 'box', $4, 0, $5) RETURNING id",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(&request.sender_name)
        .bind(&request.message)
        .bind(pang)
        .fetch_one(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        sqlx::query(
            "INSERT INTO mail_attachments (mail_id, slot, item_type_id, quantity) \
             VALUES ($1, 0, $2, $3)",
        )
        .bind(mail_id)
        .bind(i64::from(request.prize.item_type_id.get()))
        .bind(prize_quantity)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        sqlx::query(
            "INSERT INTO box_opens \
             (operation_id, account_id, box_type_id, box_inventory_id, box_quantity_after, \
              key_type_id, key_inventory_id, key_quantity_after, mail_id, prize_type_id, \
              prize_quantity, pang_balance, points_balance) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(i64::from(box_item.item_type_id.get()))
        .bind(box_item.inventory_id.get())
        .bind(i64::from(box_item.quantity_after))
        .bind(key.map(|key| i64::from(key.item_type_id.get())))
        .bind(key.map(|key| key.inventory_id.get()))
        .bind(key.map(|key| i64::from(key.quantity_after)))
        .bind(mail_id)
        .bind(i64::from(request.prize.item_type_id.get()))
        .bind(prize_quantity)
        .bind(pang)
        .bind(points)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        let mut grants = Vec::with_capacity(request.grants.len());
        for (ordinal, (definition, quantity)) in request.grants.iter().enumerate() {
            let granted = grant_claimed_item(
                &mut transaction,
                request.account_id,
                *definition,
                *quantity,
                &format!("box.{}.{ordinal}", request.operation_id.get()),
            )
            .await
            .map_err(|error| match error {
                RepositoryError::BalanceOverflow => EconomyError::StackFull,
                RepositoryError::CorruptData => EconomyError::Invalid,
                _ => EconomyError::Storage(StorageFault::Other),
            })?;
            sqlx::query(
                "INSERT INTO box_open_grants \
                 (operation_id, ordinal, inventory_id, item_type_id, quantity_before, \
                  quantity_after) VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(request.operation_id.get())
            .bind(i16::try_from(ordinal).map_err(|_| EconomyError::Invalid)?)
            .bind(granted.inventory_id.get())
            .bind(i64::from(granted.item_type_id.get()))
            .bind(i64::from(granted.quantity_before))
            .bind(i64::from(granted.quantity_after))
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
            grants.push(granted);
        }
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(EconomyCommit::Committed(BoxOpened {
            box_item,
            key,
            grants,
            mail_id,
            prize: request.prize,
            pang_balance: to_u64(pang)?,
            points: to_u64(points)?,
        }))
    }
}
