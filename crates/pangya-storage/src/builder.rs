//! PostgreSQL persistence for the operator character builder.
//!
//! Each write is one transaction under the account lock, on the same tables and constraints
//! the in-game paths use: stat levels keep `ck_characters_stats_wire_range`, card slots keep
//! `ck_character_card_slots_slot`, and a card moves between a slot and the card inventory the
//! way client `0x018A`/`0x018C` moves it. Nothing here moves Pang or writes the in-game
//! operation ledgers, which record what a player did; the admin audit row records this.

use super::admin::admin_db_error;
use super::club_sets::{ProgressRow, progress};
use super::*;
use pangya_domain::{
    AdminCardSlotsResult, AdminCardSlotsUpdate, AdminCharacterProgressUpdate,
    AdminClubProgressUpdate, AdminMutationError, CHARACTER_CARD_SLOTS, ClubSetProgress,
};

/// Locks the account row the way an operator grant does.
async fn lock_account(
    transaction: &mut Transaction<'_, Postgres>,
    account_id: AccountId,
) -> Result<(), AdminMutationError> {
    sqlx::query_scalar::<_, i64>("SELECT id FROM accounts WHERE id = $1 FOR NO KEY UPDATE")
        .bind(account_id.get())
        .fetch_optional(&mut **transaction)
        .await
        .map_err(admin_db_error)?
        .ok_or(AdminMutationError::NotFound)?;
    Ok(())
}

/// Locks one owned character, refusing a character of another account.
async fn lock_character(
    transaction: &mut Transaction<'_, Postgres>,
    account_id: AccountId,
    character_id: CharacterId,
) -> Result<(), AdminMutationError> {
    let owner =
        sqlx::query_scalar::<_, i64>("SELECT account_id FROM characters WHERE id = $1 FOR UPDATE")
            .bind(character_id.get())
            .fetch_optional(&mut **transaction)
            .await
            .map_err(admin_db_error)?
            .ok_or(AdminMutationError::NotFound)?;
    if owner != account_id.get() {
        return Err(AdminMutationError::NotOwned);
    }
    Ok(())
}

impl PgRepository {
    pub(crate) async fn set_character_progress_inner(
        &self,
        request: AdminCharacterProgressUpdate,
    ) -> Result<Character, AdminMutationError> {
        let mastery =
            i32::try_from(request.mastery).map_err(|_| AdminMutationError::InvalidShape)?;
        let mut transaction = self.pool.begin().await.map_err(admin_db_error)?;
        lock_account(&mut transaction, request.account_id).await?;
        lock_character(&mut transaction, request.account_id, request.character_id).await?;
        let [power, control, accuracy, spin, curve] = request.stats.map(i16::from);
        let row: (i64, i64, i64, String, i32, i16, i16, i16, i16, i16, i16) = sqlx::query_as(
            "UPDATE characters SET stat_power = $3, stat_control = $4, stat_accuracy = $5, \
                    stat_spin = $6, stat_curve = $7, mastery = $8 \
             WHERE account_id = $1 AND id = $2 \
             RETURNING id, account_id, item_type_id, starter_key, mastery, stat_power, \
                       stat_control, stat_accuracy, stat_spin, stat_curve, hair_color",
        )
        .bind(request.account_id.get())
        .bind(request.character_id.get())
        .bind(power)
        .bind(control)
        .bind(accuracy)
        .bind(spin)
        .bind(curve)
        .bind(mastery)
        .fetch_one(&mut *transaction)
        .await
        .map_err(admin_db_error)?;
        transaction.commit().await.map_err(admin_db_error)?;
        let (id, account, type_id, key, mastery, power, control, accuracy, spin, curve, hair) = row;
        Ok(Character {
            id: CharacterId::new(id).map_err(|_| AdminMutationError::CorruptData)?,
            account_id: AccountId::new(account).map_err(|_| AdminMutationError::CorruptData)?,
            item_type_id: ItemTypeId::try_from(type_id)
                .map_err(|_| AdminMutationError::CorruptData)?,
            starter_key: StarterKey::parse(&key).map_err(|_| AdminMutationError::CorruptData)?,
            progress: character_progress_from_columns(
                mastery,
                [power, control, accuracy, spin, curve],
                hair,
            )
            .map_err(|_| AdminMutationError::CorruptData)?,
        })
    }

    pub(crate) async fn set_character_cards_inner(
        &self,
        request: AdminCardSlotsUpdate,
    ) -> Result<AdminCardSlotsResult, AdminMutationError> {
        let account = request.account_id.get();
        let character = request.character_id.get();
        let mut transaction = self.pool.begin().await.map_err(admin_db_error)?;
        lock_account(&mut transaction, request.account_id).await?;
        lock_character(&mut transaction, request.account_id, request.character_id).await?;
        let rows: Vec<(i16, i64)> = sqlx::query_as(
            "SELECT slot, card_type_id FROM character_card_slots \
             WHERE character_id = $1 ORDER BY slot FOR UPDATE",
        )
        .bind(character)
        .fetch_all(&mut *transaction)
        .await
        .map_err(admin_db_error)?;
        let mut current = [0_u32; CHARACTER_CARD_SLOTS];
        for (slot, type_id) in rows {
            let index = usize::try_from(slot)
                .ok()
                .and_then(|slot| slot.checked_sub(1))
                .filter(|index| *index < CHARACTER_CARD_SLOTS)
                .ok_or(AdminMutationError::CorruptData)?;
            current[index] = u32::try_from(type_id).map_err(|_| AdminMutationError::CorruptData)?;
        }
        let mut result = AdminCardSlotsResult {
            cards: request.cards,
            ..AdminCardSlotsResult::default()
        };
        // Every changed slot is emptied first, so a card moving between two slots is returned
        // and then taken again rather than needing a second copy.
        for (index, (before, after)) in current.iter().zip(request.cards).enumerate() {
            if *before == after || *before == 0 {
                continue;
            }
            let slot = i16::try_from(index + 1).map_err(|_| AdminMutationError::CorruptData)?;
            sqlx::query("DELETE FROM character_card_slots WHERE character_id = $1 AND slot = $2")
                .bind(character)
                .bind(slot)
                .execute(&mut *transaction)
                .await
                .map_err(admin_db_error)?;
            sqlx::query(
                "INSERT INTO inventory_items \
                 (account_id, item_type_id, starter_key, quantity, inventory_class) \
                 VALUES ($1, $2, $3, 1, 'card')",
            )
            .bind(account)
            .bind(i64::from(*before))
            .bind(format!("admin.{}", Uuid::new_v4().simple()))
            .execute(&mut *transaction)
            .await
            .map_err(admin_db_error)?;
            result.returned.push(*before);
        }
        for (index, (before, after)) in current.iter().zip(request.cards).enumerate() {
            if *before == after || after == 0 {
                continue;
            }
            let owned: Option<(i64, i64)> = sqlx::query_as(
                "SELECT id, quantity FROM inventory_items \
                 WHERE account_id = $1 AND item_type_id = $2 AND inventory_class = 'card' \
                 ORDER BY id LIMIT 1 FOR UPDATE",
            )
            .bind(account)
            .bind(i64::from(after))
            .fetch_optional(&mut *transaction)
            .await
            .map_err(admin_db_error)?;
            match owned {
                Some((id, quantity)) if quantity > 1 => {
                    sqlx::query(
                        "UPDATE inventory_items SET quantity = quantity - 1, updated_at = now() \
                         WHERE id = $1",
                    )
                    .bind(id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(admin_db_error)?;
                }
                Some((id, _)) => {
                    sqlx::query("DELETE FROM inventory_items WHERE id = $1")
                        .bind(id)
                        .execute(&mut *transaction)
                        .await
                        .map_err(admin_db_error)?;
                }
                None if request.grant_missing => result.granted.push(after),
                None => return Err(AdminMutationError::NotOwned),
            }
            let slot = i16::try_from(index + 1).map_err(|_| AdminMutationError::CorruptData)?;
            sqlx::query(
                "INSERT INTO character_card_slots (account_id, character_id, slot, card_type_id) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(account)
            .bind(character)
            .bind(slot)
            .bind(i64::from(after))
            .execute(&mut *transaction)
            .await
            .map_err(admin_db_error)?;
        }
        transaction.commit().await.map_err(admin_db_error)?;
        Ok(result)
    }

    pub(crate) async fn set_club_progress_inner(
        &self,
        request: AdminClubProgressUpdate,
    ) -> Result<ClubSetProgress, AdminMutationError> {
        let account = request.account_id.get();
        let item = request.inventory_id.get();
        let mut transaction = self.pool.begin().await.map_err(admin_db_error)?;
        lock_account(&mut transaction, request.account_id).await?;
        let row: (i64, String) = sqlx::query_as(
            "SELECT account_id, inventory_class FROM inventory_items WHERE id = $1 FOR UPDATE",
        )
        .bind(item)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(admin_db_error)?
        .ok_or(AdminMutationError::NotFound)?;
        if row.0 != account {
            return Err(AdminMutationError::NotOwned);
        }
        if !matches!(row.1.as_str(), "club_set" | "legacy") {
            return Err(AdminMutationError::InvalidShape);
        }
        let stats: Vec<i16> = request
            .stats
            .iter()
            .map(|value| i16::from(*value))
            .collect();
        let workshop: Vec<i16> = request.workshop_stats.to_vec();
        let stored: ProgressRow = sqlx::query_as(
            "INSERT INTO club_set_progress \
               (inventory_item_id, account_id, stats, workshop_stats) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (inventory_item_id) DO UPDATE SET \
               stats = EXCLUDED.stats, workshop_stats = EXCLUDED.workshop_stats, \
               updated_at = now() \
             RETURNING inventory_item_id, stats, workshop_flag, workshop_stats, \
                       workshop_mastery, workshop_recovery, workshop_level, workshop_rank",
        )
        .bind(item)
        .bind(account)
        .bind(&stats)
        .bind(&workshop)
        .fetch_one(&mut *transaction)
        .await
        .map_err(admin_db_error)?;
        transaction.commit().await.map_err(admin_db_error)?;
        progress(stored).map_err(|_| AdminMutationError::CorruptData)
    }
}
