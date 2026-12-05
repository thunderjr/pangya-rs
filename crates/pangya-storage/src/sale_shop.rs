//! Player sale shop purchases (issue #14, client `0x007D`).
//!
//! SuperSS charges the buyer, credits the seller the total less 5 percent, and moves the item
//! (`Game Server/GAME/personal_shop.cpp:395-607`, `GAME/item_manager.cpp:4513-4790`): an item
//! stacks onto the buyer's row or makes a new one; a part moves as the same row. Here all of it
//! commits together or not at all.

use pangya_domain::{
    EconomyCommit, EconomyError, ItemStacking, MailClaimedItem, SaleShopPurchase, SaleShopPurchased,
};

use super::*;
use crate::economy::{
    economy_db_error, lock_economy_account, lock_operation, lock_profile_pang,
    validate_operation_id,
};
use crate::mail::grant_claimed_item;

/// The seller's share: the total less SuperSS's 5 percent, rounded (`personal_shop.cpp:483-486`).
fn seller_credit(total: i64) -> Option<i64> {
    total
        .checked_mul(95)?
        .checked_add(50)
        .map(|value| value / 100)
}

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

impl PgRepository {
    pub(crate) async fn buy_from_sale_shop_inner(
        &self,
        request: SaleShopPurchase,
    ) -> Result<EconomyCommit<SaleShopPurchased>, EconomyError> {
        validate_operation_id(request.operation_id)?;
        let quantity = i64::from(request.quantity);
        let unit_price = i64::try_from(request.unit_price).map_err(|_| EconomyError::Invalid)?;
        if request.buyer == request.seller || quantity == 0 || unit_price == 0 {
            return Err(EconomyError::Invalid);
        }
        let total = unit_price
            .checked_mul(quantity)
            .ok_or(EconomyError::ArithmeticOverflow)?;
        let credit = seller_credit(total).ok_or(EconomyError::ArithmeticOverflow)?;
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        lock_operation(&mut transaction, request.operation_id).await?;
        if let Some(row) = sqlx::query(
            "SELECT buyer_account_id, item_type_id, quantity, total, seller_credit, \
                    seller_inventory_id, seller_quantity_before, seller_quantity_after, \
                    buyer_inventory_id, buyer_quantity_before, buyer_quantity_after, \
                    buyer_pang_after \
             FROM sale_shop_purchases WHERE operation_id = $1",
        )
        .bind(request.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        {
            let get = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
            if get("buyer_account_id")? != request.buyer.get() {
                return Err(EconomyError::IdempotencyDrift);
            }
            let type_id = get("item_type_id")?;
            let purchased = SaleShopPurchased {
                seller_item: claimed(
                    get("seller_inventory_id")?,
                    type_id,
                    get("seller_quantity_before")?,
                    get("seller_quantity_after")?,
                )?,
                buyer_item: claimed(
                    get("buyer_inventory_id")?,
                    type_id,
                    get("buyer_quantity_before")?,
                    get("buyer_quantity_after")?,
                )?,
                total: to_u64(get("total")?)?,
                seller_credit: to_u64(get("seller_credit")?)?,
                buyer_pang: to_u64(get("buyer_pang_after")?)?,
            };
            transaction.commit().await.map_err(economy_db_error)?;
            return Ok(EconomyCommit::Replayed(purchased));
        }
        // Both accounts, in id order, so two crossed sales cannot deadlock.
        let (first, second) = if request.buyer.get() < request.seller.get() {
            (request.buyer, request.seller)
        } else {
            (request.seller, request.buyer)
        };
        lock_economy_account(&mut transaction, first).await?;
        lock_economy_account(&mut transaction, second).await?;
        let buyer_pang = lock_profile_pang(&mut transaction, request.buyer).await?;
        let seller_pang = lock_profile_pang(&mut transaction, request.seller).await?;
        if buyer_pang < total {
            return Err(EconomyError::InsufficientPang);
        }
        let type_id = i64::from(request.item.type_id.get());
        let seller_row = sqlx::query(
            "SELECT quantity FROM inventory_items \
             WHERE account_id = $1 AND id = $2 AND item_type_id = $3 FOR UPDATE",
        )
        .bind(request.seller.get())
        .bind(request.seller_inventory_id.get())
        .bind(type_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(economy_db_error)?
        .ok_or(EconomyError::NotOwned)?;
        let seller_before: i64 = seller_row.try_get("quantity").map_err(economy_db_error)?;
        if seller_before < quantity {
            return Err(EconomyError::NotOwned);
        }
        let seller_after = seller_before - quantity;
        let buyer_item = match request.item.stacking {
            ItemStacking::Unique => {
                if quantity != 1 {
                    return Err(EconomyError::Invalid);
                }
                let worn: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM character_part_slots \
                                    WHERE account_id = $1 AND inventory_item_id = $2)",
                )
                .bind(request.seller.get())
                .bind(request.seller_inventory_id.get())
                .fetch_one(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
                if worn {
                    return Err(EconomyError::VersionConflict);
                }
                let owned: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM inventory_items \
                                    WHERE account_id = $1 AND item_type_id = $2)",
                )
                .bind(request.buyer.get())
                .bind(type_id)
                .fetch_one(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
                if owned {
                    return Err(EconomyError::Incompatible);
                }
                // The same row changes hands, as SuperSS moves a part (`CmdTransferPart`).
                sqlx::query(
                    "UPDATE inventory_items SET account_id = $3, starter_key = $4, \
                         updated_at = now() WHERE account_id = $1 AND id = $2",
                )
                .bind(request.seller.get())
                .bind(request.seller_inventory_id.get())
                .bind(request.buyer.get())
                .bind(format!("sale.{}", request.operation_id.get().simple()))
                .execute(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
                claimed(request.seller_inventory_id.get(), type_id, 0, 1)?
            }
            ItemStacking::Stackable { .. } => {
                if seller_after == 0 {
                    sqlx::query("DELETE FROM inventory_items WHERE id = $1")
                        .bind(request.seller_inventory_id.get())
                        .execute(&mut *transaction)
                        .await
                        .map_err(economy_db_error)?;
                } else {
                    sqlx::query(
                        "UPDATE inventory_items SET quantity = $2, updated_at = now() \
                         WHERE id = $1",
                    )
                    .bind(request.seller_inventory_id.get())
                    .bind(seller_after)
                    .execute(&mut *transaction)
                    .await
                    .map_err(economy_db_error)?;
                }
                grant_claimed_item(
                    &mut transaction,
                    request.buyer,
                    request.item,
                    request.quantity,
                    &format!("sale.{}", request.operation_id.get().simple()),
                )
                .await
                .map_err(|error| match error {
                    RepositoryError::BalanceOverflow => EconomyError::StackFull,
                    RepositoryError::CorruptData => EconomyError::Invalid,
                    _ => EconomyError::Storage(StorageFault::Other),
                })?
            }
        };
        let buyer_after = buyer_pang - total;
        let seller_pang_after = seller_pang
            .checked_add(credit)
            .ok_or(EconomyError::ArithmeticOverflow)?;
        for (account, pang) in [
            (request.buyer, buyer_after),
            (request.seller, seller_pang_after),
        ] {
            sqlx::query("UPDATE profiles SET pang = $2, updated_at = now() WHERE account_id = $1")
                .bind(account.get())
                .bind(pang)
                .execute(&mut *transaction)
                .await
                .map_err(economy_db_error)?;
        }
        sqlx::query(
            "INSERT INTO sale_shop_purchases \
             (operation_id, buyer_account_id, seller_account_id, item_type_id, quantity, \
              unit_price, total, seller_credit, seller_inventory_id, seller_quantity_before, \
              seller_quantity_after, buyer_inventory_id, buyer_quantity_before, \
              buyer_quantity_after, buyer_pang_after) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
        )
        .bind(request.operation_id.get())
        .bind(request.buyer.get())
        .bind(request.seller.get())
        .bind(type_id)
        .bind(i32::try_from(request.quantity).map_err(|_| EconomyError::Invalid)?)
        .bind(unit_price)
        .bind(total)
        .bind(credit)
        .bind(request.seller_inventory_id.get())
        .bind(seller_before)
        .bind(seller_after)
        .bind(buyer_item.inventory_id.get())
        .bind(i64::from(buyer_item.quantity_before))
        .bind(i64::from(buyer_item.quantity_after))
        .bind(buyer_after)
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(EconomyCommit::Committed(SaleShopPurchased {
            seller_item: claimed(
                request.seller_inventory_id.get(),
                type_id,
                seller_before,
                seller_after,
            )?,
            buyer_item,
            total: to_u64(total)?,
            seller_credit: to_u64(credit)?,
            buyer_pang: to_u64(buyer_after)?,
        }))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_seller_gets_the_total_less_five_percent_rounded() {
        assert_eq!(super::seller_credit(1_000), Some(950));
        assert_eq!(super::seller_credit(10), Some(10));
        assert_eq!(super::seller_credit(1), Some(1));
        assert_eq!(super::seller_credit(i64::MAX), None);
    }
}
