//! Treasure Hunter item table, course points and grants (issues #5/#90).

use pangya_domain::{EconomyError, TreasureGrant, TreasureGranted, TreasureItem};

use super::*;
use crate::economy::economy_db_error;
use crate::mail::grant_claimed_item;

fn granted(row: &sqlx::postgres::PgRow) -> Result<TreasureGranted, EconomyError> {
    let get = |name: &str| row.try_get::<i64, _>(name).map_err(economy_db_error);
    Ok(TreasureGranted {
        item_type_id: ItemTypeId::try_from(get("item_type_id")?)
            .map_err(|_| EconomyError::CorruptData)?,
        inventory_id: InventoryItemId::new(get("inventory_id")?)
            .map_err(|_| EconomyError::CorruptData)?,
        quantity: u32::try_from(
            row.try_get::<i32, _>("quantity")
                .map_err(economy_db_error)?,
        )
        .map_err(|_| EconomyError::CorruptData)?,
        quantity_after: u32::try_from(get("quantity_after")?)
            .map_err(|_| EconomyError::CorruptData)?,
    })
}

impl PgRepository {
    pub(crate) async fn treasure_items_inner(&self) -> Result<Vec<TreasureItem>, EconomyError> {
        let rows = sqlx::query(
            "SELECT item_type_id, max_quantity, weight FROM treasure_items \
             WHERE active ORDER BY item_type_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(economy_db_error)?;
        rows.iter()
            .map(|row| {
                let number = |name: &str| {
                    row.try_get::<i32, _>(name)
                        .map_err(economy_db_error)
                        .and_then(|value| {
                            u32::try_from(value).map_err(|_| EconomyError::CorruptData)
                        })
                };
                Ok(TreasureItem {
                    item_type_id: ItemTypeId::try_from(
                        row.try_get::<i64, _>("item_type_id")
                            .map_err(economy_db_error)?,
                    )
                    .map_err(|_| EconomyError::CorruptData)?,
                    max_quantity: number("max_quantity")?,
                    weight: number("weight")?,
                })
            })
            .collect()
    }

    pub(crate) async fn course_treasure_point_inner(
        &self,
        course: u8,
    ) -> Result<u32, EconomyError> {
        let points: Option<i32> =
            sqlx::query_scalar("SELECT points FROM course_treasure_points WHERE course = $1")
                .bind(i16::from(course))
                .fetch_optional(&self.pool)
                .await
                .map_err(economy_db_error)?;
        points.map_or(Ok(1_000), |points| {
            u32::try_from(points).map_err(|_| EconomyError::CorruptData)
        })
    }

    /// Files one player's treasure items once. The grants are keyed by `(match, account)` and
    /// written under the player's profile row lock, so a second settlement finds the first's.
    pub(crate) async fn grant_treasure_inner(
        &self,
        request: TreasureGrant,
    ) -> Result<Vec<TreasureGranted>, EconomyError> {
        let mut transaction = self.pool.begin().await.map_err(economy_db_error)?;
        // One settlement per (match, player) at a time; the profile row is the account's lock.
        sqlx::query("SELECT 1 FROM profiles WHERE account_id = $1 FOR UPDATE")
            .bind(request.account_id.get())
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
        let settled: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM treasure_grant_settlements \
                            WHERE match_id = $1 AND account_id = $2)",
        )
        .bind(request.match_id.get())
        .bind(request.account_id.get())
        .fetch_one(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        if settled {
            let rows = sqlx::query(
                "SELECT item_type_id, inventory_id, quantity, quantity_after FROM treasure_grants \
                 WHERE match_id = $1 AND account_id = $2 ORDER BY ordinal",
            )
            .bind(request.match_id.get())
            .bind(request.account_id.get())
            .fetch_all(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
            transaction.commit().await.map_err(economy_db_error)?;
            return rows.iter().map(granted).collect();
        }
        let mut grants = Vec::with_capacity(request.items.len());
        for (ordinal, (definition, quantity)) in request.items.iter().enumerate() {
            let filed = match grant_claimed_item(
                &mut transaction,
                request.account_id,
                *definition,
                *quantity,
                &format!(
                    "treasure.{}.{}.{ordinal}",
                    request.match_id.get(),
                    request.account_id.get()
                ),
            )
            .await
            {
                Ok(filed) => filed,
                // A full stack keeps its item out, as nothing was changed for it.
                Err(RepositoryError::BalanceOverflow) => continue,
                Err(RepositoryError::CorruptData) => return Err(EconomyError::Invalid),
                Err(_) => return Err(EconomyError::Storage(StorageFault::Other)),
            };
            let ordinal = i16::try_from(grants.len()).map_err(|_| EconomyError::Invalid)?;
            sqlx::query(
                "INSERT INTO treasure_grants \
                 (match_id, account_id, ordinal, item_type_id, quantity, inventory_id, \
                  quantity_after) VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(request.match_id.get())
            .bind(request.account_id.get())
            .bind(ordinal)
            .bind(i64::from(filed.item_type_id.get()))
            .bind(i32::try_from(*quantity).map_err(|_| EconomyError::Invalid)?)
            .bind(filed.inventory_id.get())
            .bind(i64::from(filed.quantity_after))
            .execute(&mut *transaction)
            .await
            .map_err(economy_db_error)?;
            grants.push(TreasureGranted {
                item_type_id: filed.item_type_id,
                inventory_id: filed.inventory_id,
                quantity: *quantity,
                quantity_after: filed.quantity_after,
            });
        }
        sqlx::query(
            "INSERT INTO treasure_grant_settlements (match_id, account_id) VALUES ($1, $2)",
        )
        .bind(request.match_id.get())
        .bind(request.account_id.get())
        .execute(&mut *transaction)
        .await
        .map_err(economy_db_error)?;
        transaction.commit().await.map_err(economy_db_error)?;
        Ok(grants)
    }
}
