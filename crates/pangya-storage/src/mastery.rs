//! PostgreSQL persistence for character mastery slot unlocks (issue #17, client `0x0187`).
//!
//! SuperSS-Dev `channel::requestCharacterMasteryExpand` (`Game Server/GAME/channel.cpp:7526-7697`)
//! hands in the `CharacterMastery.iff` step's items and raises the character's mastery by one.
//! Here that is one transaction under the account lock, checked against the mastery the step was
//! validated at, and recorded under its retail operation id so a replay returns the stored result.

use super::club_sets::{quantity_change, spend_units};
use super::*;
use pangya_domain::{CharacterMasteryExpansion, CharacterMasteryOutcome, InventoryQuantityChange};

type StoredExpansion = (i64, i32, Vec<i64>, Vec<i64>, Vec<i64>, Vec<i64>);

impl PgRepository {
    pub(crate) async fn expand_character_mastery_inner(
        &self,
        expansion: CharacterMasteryExpansion,
    ) -> Result<CharacterMasteryOutcome, RepositoryError> {
        let account = expansion.account_id.get();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, expansion.account_id).await?;
        let stored: Option<StoredExpansion> = sqlx::query_as(
            "SELECT account_id, mastery_after, consumed_item_ids, consumed_type_ids, \
                    quantities_before, quantities_after \
             FROM character_mastery_expansions WHERE operation_id = $1",
        )
        .bind(expansion.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if let Some((owner, mastery, items, types, before, after)) = stored {
            if owner != account {
                return Ok(CharacterMasteryOutcome::Refused);
            }
            transaction.commit().await.map_err(repository_db_error)?;
            let consumed = items
                .into_iter()
                .zip(types)
                .zip(before.into_iter().zip(after))
                .map(|((item, type_id), (before, after))| {
                    quantity_change(item, type_id, before, after)
                })
                .collect::<Result<Vec<InventoryQuantityChange>, _>>()?;
            return Ok(CharacterMasteryOutcome::Expanded {
                consumed,
                mastery: u32::try_from(mastery).map_err(|_| RepositoryError::CorruptData)?,
            });
        }
        let expected =
            i32::try_from(expansion.expected_mastery).map_err(|_| RepositoryError::CorruptData)?;
        let mastery: Option<i32> = sqlx::query_scalar(
            "UPDATE characters SET mastery = mastery + 1 \
             WHERE account_id = $1 AND id = $2 AND mastery = $3 RETURNING mastery",
        )
        .bind(account)
        .bind(expansion.character_id.get())
        .bind(expected)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let Some(mastery) = mastery else {
            return Ok(CharacterMasteryOutcome::Refused);
        };
        let mut consumed = Vec::with_capacity(expansion.items.len());
        for (type_id, quantity) in &expansion.items {
            let Ok(units) = u16::try_from(*quantity) else {
                return Ok(CharacterMasteryOutcome::Refused);
            };
            let Some((item, before, after)) =
                spend_units(&mut transaction, account, *type_id, units).await?
            else {
                return Ok(CharacterMasteryOutcome::Refused);
            };
            consumed.push(quantity_change(item, i64::from(*type_id), before, after)?);
        }
        let column = |pick: fn(&InventoryQuantityChange) -> i64| -> Vec<i64> {
            consumed.iter().map(pick).collect()
        };
        sqlx::query(
            "INSERT INTO character_mastery_expansions \
             (operation_id, account_id, character_id, mastery_after, consumed_item_ids, \
              consumed_type_ids, quantities_before, quantities_after) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(expansion.operation_id.get())
        .bind(account)
        .bind(expansion.character_id.get())
        .bind(mastery)
        .bind(column(|row| row.inventory_id.get()))
        .bind(column(|row| i64::from(row.type_id)))
        .bind(column(|row| i64::from(row.before)))
        .bind(column(|row| i64::from(row.after)))
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(CharacterMasteryOutcome::Expanded {
            consumed,
            mastery: u32::try_from(mastery).map_err(|_| RepositoryError::CorruptData)?,
        })
    }
}
