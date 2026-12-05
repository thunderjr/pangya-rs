//! Papel Shuffle, Big Papel and Scratchy plays (issue #13).

use pangya_domain::{
    EconomyCommit, EconomyError, MailClaimedItem, PapelPayment, PapelPlay, PapelPlayed,
    PapelPrizeWon,
};

use super::*;
use crate::economy::{
    economy_db_error, lock_economy_account, lock_operation, lock_profile_pang,
    validate_operation_id,
};
use crate::mail::grant_claimed_item;

/// Most prizes one play may grant; Big Papel draws ten (SuperSS `PAPEL_SHOP_BIG_BALL`).
const MAX_PRIZES: usize = 16;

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

impl PgRepository {
    /// Plays Papel once for client `0x014B`/`0x0186`, or replays the committed draw for the same
    /// operation key.
    ///
    /// Like SuperSS (`GAME/channel.cpp:15753-15856`), a coupon pays when one is owned and Pang
    /// otherwise; unlike it, the payment and every prize commit together or not at all.
    pub(crate) async fn play_papel_economy(
        &self,
        request: PapelPlay,
    ) -> Result<EconomyCommit<PapelPlayed>, EconomyError> {
        validate_operation_id(request.operation_id)?;
        if request.prizes.is_empty() || request.prizes.len() > MAX_PRIZES {
            return Err(EconomyError::Invalid);
        }
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        lock_operation(&mut transaction, request.operation_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT account_id, pang_cost, coupon_inventory_id, coupon_type_id, \
                    coupon_quantity_after, pang_balance, points_balance \
             FROM papel_plays WHERE operation_id = $1",
        )
        .bind(request.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        {
            let get = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
            if get("account_id")? != request.account_id.get() {
                return Err(EconomyError::IdempotencyDrift);
            }
            let coupon_id: Option<i64> = row
                .try_get("coupon_inventory_id")
                .map_err(economy_db_error)?;
            let coupon_type: Option<i64> =
                row.try_get("coupon_type_id").map_err(economy_db_error)?;
            let coupon_after: Option<i64> = row
                .try_get("coupon_quantity_after")
                .map_err(economy_db_error)?;
            let coupon = match (coupon_id, coupon_type, coupon_after) {
                (Some(id), Some(type_id), Some(after)) => {
                    Some(claimed(id, type_id, after + 1, after)?)
                }
                _ => None,
            };
            let prizes = sqlx::query(
                "SELECT inventory_id, item_type_id, quantity_before, quantity_after, color, rarity \
                 FROM papel_play_prizes WHERE operation_id = $1 ORDER BY ordinal",
            )
            .bind(request.operation_id.get())
            .fetch_all(&mut *transaction)
            .await
            .map_err(economy_db_error)?
            .iter()
            .map(|prize| {
                let get = |name: &str| prize.try_get::<i64, _>(name).map_err(economy_db_error);
                let small = |name: &str| {
                    prize
                        .try_get::<i16, _>(name)
                        .map_err(economy_db_error)
                        .and_then(|value| {
                            u8::try_from(value).map_err(|_| EconomyError::CorruptData)
                        })
                };
                Ok(PapelPrizeWon {
                    item: claimed(
                        get("inventory_id")?,
                        get("item_type_id")?,
                        get("quantity_before")?,
                        get("quantity_after")?,
                    )?,
                    color: small("color")?,
                    rarity: small("rarity")?,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
            let result = PapelPlayed {
                coupon,
                pang_cost: u64::try_from(get("pang_cost")?)
                    .map_err(|_| EconomyError::CorruptData)?,
                prizes,
                pang_balance: u64::try_from(get("pang_balance")?)
                    .map_err(|_| EconomyError::CorruptData)?,
                points: u64::try_from(get("points_balance")?)
                    .map_err(|_| EconomyError::CorruptData)?,
            };
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(EconomyCommit::Replayed(result));
        }
        lock_economy_account(&mut transaction, request.account_id).await?;
        let pang = lock_profile_pang(&mut transaction, request.account_id).await?;
        // A price of zero means a play item is required.
        let (coupons, price) = match request.payment {
            PapelPayment::Pang(price) => (Vec::new(), price),
            PapelPayment::CouponOrPang { coupons, pang } => (coupons.to_vec(), pang),
            PapelPayment::Item { items } => (items.to_vec(), 0),
        };
        let mut coupon = None;
        for coupon_type in coupons {
            if let Some(row) = sqlx::query(
                "SELECT id, quantity FROM inventory_items \
                 WHERE account_id = $1 AND item_type_id = $2 \
                   AND inventory_class IN ('consumable', 'legacy') AND quantity > 0 \
                 ORDER BY id LIMIT 1 FOR UPDATE",
            )
            .bind(request.account_id.get())
            .bind(i64::from(coupon_type.get()))
            .fetch_optional(&mut *transaction)
            .await
            .map_err(economy_db_error)?
            {
                let id: i64 = row.try_get("id").map_err(economy_db_error)?;
                let quantity: i64 = row.try_get("quantity").map_err(economy_db_error)?;
                coupon = Some((id, i64::from(coupon_type.get()), quantity));
                break;
            }
        }
        let (pang_cost, balance, coupon) = if let Some((id, type_id, quantity)) = coupon {
            let after = quantity - 1;
            if after == 0 {
                sqlx::query("DELETE FROM inventory_items WHERE id = $1")
                    .bind(id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(economy_db_error)?;
            } else {
                sqlx::query(
                    "UPDATE inventory_items SET quantity = $2, updated_at = now() WHERE id = $1",
                )
                .bind(id)
                .bind(after)
                .execute(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
            }
            (0_i64, pang, Some(claimed(id, type_id, quantity, after)?))
        } else if price == 0 {
            return Err(EconomyError::NotOwned);
        } else {
            let cost = i64::try_from(price).map_err(|_| EconomyError::Invalid)?;
            if cost <= 0 {
                return Err(EconomyError::Invalid);
            }
            if pang < cost {
                return Err(EconomyError::InsufficientPang);
            }
            sqlx::query("UPDATE profiles SET pang = $2, updated_at = now() WHERE account_id = $1")
                .bind(request.account_id.get())
                .bind(pang - cost)
                .execute(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
            (cost, pang - cost, None)
        };
        let points: i64 = sqlx::query_scalar("SELECT points FROM profiles WHERE account_id = $1")
            .bind(request.account_id.get())
            .fetch_one(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
        sqlx::query(
            "INSERT INTO papel_plays \
             (operation_id, account_id, pang_cost, coupon_inventory_id, coupon_type_id, \
              coupon_quantity_after, pang_balance, points_balance) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(request.operation_id.get())
        .bind(request.account_id.get())
        .bind(pang_cost)
        .bind(coupon.map(|coupon| coupon.inventory_id.get()))
        .bind(coupon.map(|coupon| i64::from(coupon.item_type_id.get())))
        .bind(coupon.map(|coupon| i64::from(coupon.quantity_after)))
        .bind(balance)
        .bind(points)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        let mut prizes = Vec::with_capacity(request.prizes.len());
        for (ordinal, prize) in request.prizes.iter().enumerate() {
            if prize.color > 2 || prize.rarity > 2 {
                return Err(EconomyError::Invalid);
            }
            let granted = grant_claimed_item(
                &mut transaction,
                request.account_id,
                prize.definition,
                prize.quantity,
                &format!("papel.{}.{ordinal}", request.operation_id.get()),
            )
            .await
            .map_err(|error| match error {
                RepositoryError::BalanceOverflow => EconomyError::StackFull,
                RepositoryError::CorruptData => EconomyError::Invalid,
                _ => EconomyError::Storage(StorageFault::Other),
            })?;
            sqlx::query(
                "INSERT INTO papel_play_prizes \
                 (operation_id, ordinal, inventory_id, item_type_id, quantity_before, \
                  quantity_after, color, rarity) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(request.operation_id.get())
            .bind(i16::try_from(ordinal).map_err(|_| EconomyError::Invalid)?)
            .bind(granted.inventory_id.get())
            .bind(i64::from(granted.item_type_id.get()))
            .bind(i64::from(granted.quantity_before))
            .bind(i64::from(granted.quantity_after))
            .bind(i16::from(prize.color))
            .bind(i16::from(prize.rarity))
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
            prizes.push(PapelPrizeWon {
                item: granted,
                color: prize.color,
                rarity: prize.rarity,
            });
        }
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(EconomyCommit::Committed(PapelPlayed {
            coupon,
            pang_cost: u64::try_from(pang_cost).map_err(|_| EconomyError::CorruptData)?,
            prizes,
            pang_balance: u64::try_from(balance).map_err(|_| EconomyError::CorruptData)?,
            points: u64::try_from(points).map_err(|_| EconomyError::CorruptData)?,
        }))
    }
}
