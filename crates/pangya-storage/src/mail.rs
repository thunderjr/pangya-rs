//! PostgreSQL mailbox: letters, shop gifts and attachment claims (issue #7).
//!
//! Behaviour follows SuperSS, the issue's behavioural reference: pages of
//! [`MAILS_PER_PAGE`] newest first (`Game Server/GAME/player_mail_box.cpp:208-262`), the unread
//! list capped at [`MAX_UNREAD_MAILS`] (`:265-307`), opening a mail marks it read and counts the
//! visit (`:372-419`), and a claim removes the attachments from the mail as it adds them to the
//! inventory (`Game Server/GAME/channel.cpp:13960-14134`).

use super::*;
use pangya_domain::{
    ItemDefinition, MAILS_PER_PAGE, MAX_MAIL_ATTACHMENTS, MAX_MAIL_MESSAGE_BYTES, MAX_UNREAD_MAILS,
    MailAttachment, MailClaim, MailClaimedItem, MailDetail, MailKind, MailSend, MailSendCommit,
    MailSummary, MailboxPage, PANG_POUCH, SystemMail,
};

const fn mail_kind_text(kind: MailKind) -> &'static str {
    match kind {
        MailKind::Letter => "letter",
        MailKind::Gift => "gift",
        MailKind::System => "system",
    }
}

fn attachment_from_row(type_id: i64, quantity: i32) -> Result<MailAttachment, RepositoryError> {
    Ok(MailAttachment {
        item_type_id: ItemTypeId::new(
            u32::try_from(type_id).map_err(|_| RepositoryError::CorruptData)?,
        ),
        quantity: u32::try_from(quantity).map_err(|_| RepositoryError::CorruptData)?,
    })
}

/// The inventory class a claimed definition is filed under; mirrors the economy purchase path.
fn claim_inventory_class(kind: ItemKind) -> Result<&'static str, RepositoryError> {
    match kind {
        ItemKind::ClubSet => Ok("club_set"),
        ItemKind::Ball => Ok("ball"),
        ItemKind::Consumable => Ok("consumable"),
        ItemKind::CharacterPart => Ok("character_part"),
        ItemKind::Caddie => Ok("caddie"),
        ItemKind::CaddieItem => Ok("caddie_item"),
        ItemKind::Mascot => Ok("mascot"),
        ItemKind::Card => Ok("card"),
        ItemKind::Furniture => Ok("furniture"),
        ItemKind::Skin => Ok("skin"),
        ItemKind::HairStyle => Ok("hair_style"),
        ItemKind::SetItem => Ok("set_item"),
        ItemKind::AuxPart => Ok("aux_part"),
        // Owned characters are not inventory rows (SHOP-001); nothing can deliver one.
        ItemKind::Character => Err(RepositoryError::CorruptData),
    }
}

const SUMMARY_SELECT: &str = "SELECT m.id, m.sender_name, m.message, m.visit_count, \
     (m.read_at IS NOT NULL) AS is_read, \
     (SELECT count(*) FROM mail_attachments a WHERE a.mail_id = m.id AND a.claimed_at IS NULL) \
        AS attachment_count, \
     f.item_type_id AS first_type_id, f.quantity AS first_quantity \
     FROM mails m \
     LEFT JOIN LATERAL (SELECT a.item_type_id, a.quantity FROM mail_attachments a \
        WHERE a.mail_id = m.id AND a.claimed_at IS NULL ORDER BY a.slot LIMIT 1) f ON true";

fn summary_from_row(row: &sqlx::postgres::PgRow) -> Result<MailSummary, RepositoryError> {
    let first_type: Option<i64> = row.try_get("first_type_id").map_err(repository_db_error)?;
    let first_quantity: Option<i32> = row.try_get("first_quantity").map_err(repository_db_error)?;
    let first_attachment = match (first_type, first_quantity) {
        (Some(type_id), Some(quantity)) => Some(attachment_from_row(type_id, quantity)?),
        (None, None) => None,
        _ => return Err(RepositoryError::CorruptData),
    };
    Ok(MailSummary {
        id: row.try_get("id").map_err(repository_db_error)?,
        sender_name: row.try_get("sender_name").map_err(repository_db_error)?,
        message: row.try_get("message").map_err(repository_db_error)?,
        visit_count: u32::try_from(
            row.try_get::<i32, _>("visit_count")
                .map_err(repository_db_error)?,
        )
        .map_err(|_| RepositoryError::CorruptData)?,
        read: row.try_get("is_read").map_err(repository_db_error)?,
        attachment_count: u32::try_from(
            row.try_get::<i64, _>("attachment_count")
                .map_err(repository_db_error)?,
        )
        .map_err(|_| RepositoryError::CorruptData)?,
        first_attachment,
    })
}

impl PgRepository {
    pub(crate) async fn mailbox_page_inner(
        &self,
        account_id: AccountId,
        page: u32,
    ) -> Result<MailboxPage, RepositoryError> {
        if page == 0 {
            return Err(RepositoryError::NotFound);
        }
        let total: i64 =
            sqlx::query_scalar("SELECT count(*) FROM mails WHERE recipient_account_id = $1")
                .bind(account_id.get())
                .fetch_one(&self.pool)
                .await
                .map_err(repository_db_error)?;
        let total = u32::try_from(total).map_err(|_| RepositoryError::CorruptData)?;
        let total_pages = total.div_ceil(MAILS_PER_PAGE).max(1);
        let offset = i64::from(page - 1) * i64::from(MAILS_PER_PAGE);
        let rows = sqlx::query(&format!(
            "{SUMMARY_SELECT} WHERE m.recipient_account_id = $1 ORDER BY m.id DESC LIMIT $2 OFFSET $3"
        ))
        .bind(account_id.get())
        .bind(i64::from(MAILS_PER_PAGE))
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(repository_db_error)?;
        let mails = rows
            .iter()
            .map(summary_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(MailboxPage { total_pages, mails })
    }

    pub(crate) async fn unread_mails_inner(
        &self,
        account_id: AccountId,
    ) -> Result<Vec<MailSummary>, RepositoryError> {
        let rows = sqlx::query(&format!(
            "{SUMMARY_SELECT} WHERE m.recipient_account_id = $1 AND m.read_at IS NULL \
             ORDER BY m.id DESC LIMIT $2"
        ))
        .bind(account_id.get())
        .bind(i64::from(MAX_UNREAD_MAILS))
        .fetch_all(&self.pool)
        .await
        .map_err(repository_db_error)?;
        rows.iter().map(summary_from_row).collect()
    }

    pub(crate) async fn read_mail_inner(
        &self,
        account_id: AccountId,
        mail_id: i64,
    ) -> Result<Option<MailDetail>, RepositoryError> {
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        let Some(row) = sqlx::query(
            "UPDATE mails SET visit_count = LEAST(visit_count, 2147483646) + 1, \
                 read_at = COALESCE(read_at, now()) \
             WHERE id = $1 AND recipient_account_id = $2 \
             RETURNING id, sender_name, message, created_at",
        )
        .bind(mail_id)
        .bind(account_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?
        else {
            transaction.commit().await.map_err(repository_db_error)?;
            return Ok(None);
        };
        let attachments = sqlx::query(
            "SELECT item_type_id, quantity FROM mail_attachments \
             WHERE mail_id = $1 AND claimed_at IS NULL ORDER BY slot",
        )
        .bind(mail_id)
        .fetch_all(&mut *transaction)
        .await
        .map_err(repository_db_error)?
        .iter()
        .map(|row| {
            attachment_from_row(
                row.try_get("item_type_id").map_err(repository_db_error)?,
                row.try_get("quantity").map_err(repository_db_error)?,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(Some(MailDetail {
            id: row.try_get("id").map_err(repository_db_error)?,
            sender_name: row.try_get("sender_name").map_err(repository_db_error)?,
            sent_at: row
                .try_get::<DateTime<Utc>, _>("created_at")
                .map_err(repository_db_error)?
                .into(),
            message: row.try_get("message").map_err(repository_db_error)?,
            attachments,
        }))
    }

    pub(crate) async fn mail_attachments_inner(
        &self,
        account_id: AccountId,
        mail_id: i64,
    ) -> Result<Option<Vec<MailAttachment>>, RepositoryError> {
        let owned: Option<i64> =
            sqlx::query_scalar("SELECT id FROM mails WHERE id = $1 AND recipient_account_id = $2")
                .bind(mail_id)
                .bind(account_id.get())
                .fetch_optional(&self.pool)
                .await
                .map_err(repository_db_error)?;
        if owned.is_none() {
            return Ok(None);
        }
        let attachments = sqlx::query(
            "SELECT item_type_id, quantity FROM mail_attachments \
             WHERE mail_id = $1 AND claimed_at IS NULL ORDER BY slot",
        )
        .bind(mail_id)
        .fetch_all(&self.pool)
        .await
        .map_err(repository_db_error)?
        .iter()
        .map(|row| {
            attachment_from_row(
                row.try_get("item_type_id").map_err(repository_db_error)?,
                row.try_get("quantity").map_err(repository_db_error)?,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(attachments))
    }

    pub(crate) async fn delete_mails_inner(
        &self,
        account_id: AccountId,
        mail_ids: Vec<i64>,
    ) -> Result<(), RepositoryError> {
        // SuperSS deletes regardless of unclaimed attachments and ignores ids it cannot find
        // (`Game Server/GAME/player_mail_box.cpp:457-512`).
        sqlx::query("DELETE FROM mails WHERE recipient_account_id = $1 AND id = ANY($2)")
            .bind(account_id.get())
            .bind(&mail_ids)
            .execute(&self.pool)
            .await
            .map_err(repository_db_error)?;
        Ok(())
    }

    pub(crate) async fn send_mail_inner(
        &self,
        mail: MailSend,
    ) -> Result<MailSendCommit, RepositoryError> {
        if mail.message.len() > MAX_MAIL_MESSAGE_BYTES
            || mail.attachments.len() > MAX_MAIL_ATTACHMENTS
            || mail.sender_name.is_empty()
            || (mail.kind == MailKind::Letter && mail.escrow.len() != mail.attachments.len())
            || (mail.kind == MailKind::Gift && !mail.escrow.is_empty())
            || mail.kind == MailKind::System
            || mail.attachments.iter().any(|item| item.quantity == 0)
            || mail
                .escrow
                .iter()
                .zip(&mail.attachments)
                .any(|(escrow, item)| escrow.quantity != item.quantity)
        {
            return Err(RepositoryError::CorruptData);
        }
        let cost = i64::try_from(mail.pang_cost).map_err(|_| RepositoryError::BalanceOverflow)?;
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        // Serialize on the operation key so a replay waits for, then returns, the first commit.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 7))")
            .bind(mail.operation_id.get())
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        if let Some(row) = sqlx::query(
            "SELECT id, sender_account_id, sender_pang_after FROM mails WHERE operation_id = $1",
        )
        .bind(mail.operation_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?
        {
            let sender: Option<i64> = row
                .try_get("sender_account_id")
                .map_err(repository_db_error)?;
            if sender != Some(mail.sender.get()) {
                return Err(RepositoryError::CorruptData);
            }
            let commit = MailSendCommit {
                mail_id: row.try_get("id").map_err(repository_db_error)?,
                sender_pang: u64::try_from(
                    row.try_get::<i64, _>("sender_pang_after")
                        .map_err(repository_db_error)?,
                )
                .map_err(|_| RepositoryError::CorruptData)?,
                replayed: true,
                escrowed: Vec::new(),
            };
            transaction.commit().await.map_err(repository_db_error)?;
            return Ok(commit);
        }
        // Lock both accounts in id order so crossed mails cannot deadlock.
        let mut accounts = vec![mail.sender, mail.recipient];
        accounts.sort_by_key(|account| account.get());
        accounts.dedup();
        for account in accounts {
            lock_active_account(&mut transaction, account).await?;
        }
        let pang: i64 =
            sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id = $1 FOR UPDATE")
                .bind(mail.sender.get())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(repository_db_error)?
                .ok_or(RepositoryError::CorruptData)?;
        let balance_after = pang
            .checked_sub(cost)
            .filter(|balance| *balance >= 0)
            .ok_or(RepositoryError::BalanceInsufficient)?;
        let mut escrowed = Vec::with_capacity(mail.escrow.len());
        for (escrow, attachment) in mail.escrow.iter().zip(&mail.attachments) {
            escrowed.push(
                escrow_letter_item(
                    &mut transaction,
                    mail.sender,
                    mail.recipient,
                    *escrow,
                    attachment.item_type_id,
                )
                .await?,
            );
        }
        sqlx::query("UPDATE profiles SET pang = $2, updated_at = now() WHERE account_id = $1")
            .bind(mail.sender.get())
            .bind(balance_after)
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        let mail_id: i64 = sqlx::query_scalar(
            "INSERT INTO mails (operation_id, recipient_account_id, sender_account_id, \
                 sender_name, kind, message, pang_cost, sender_pang_after) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
        )
        .bind(mail.operation_id.get())
        .bind(mail.recipient.get())
        .bind(mail.sender.get())
        .bind(&mail.sender_name)
        .bind(mail_kind_text(mail.kind))
        .bind(&mail.message)
        .bind(cost)
        .bind(balance_after)
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        for (slot, attachment) in mail.attachments.iter().enumerate() {
            sqlx::query(
                "INSERT INTO mail_attachments (mail_id, slot, item_type_id, quantity) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(mail_id)
            .bind(i16::try_from(slot).map_err(|_| RepositoryError::CorruptData)?)
            .bind(i64::from(attachment.item_type_id.get()))
            .bind(i32::try_from(attachment.quantity).map_err(|_| RepositoryError::CorruptData)?)
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        }
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(MailSendCommit {
            mail_id,
            sender_pang: u64::try_from(balance_after).map_err(|_| RepositoryError::CorruptData)?,
            replayed: false,
            escrowed,
        })
    }

    /// Delivers a mail from the server itself (issue #125): no sender, nothing paid. A
    /// replayed `operation_id` returns the original mail rather than sending a second one.
    pub(crate) async fn send_system_mail_inner(
        &self,
        mail: SystemMail,
    ) -> Result<MailSendCommit, RepositoryError> {
        if mail.message.len() > MAX_MAIL_MESSAGE_BYTES
            || mail.attachments.is_empty()
            || mail.attachments.len() > MAX_MAIL_ATTACHMENTS
            || mail.sender_name.is_empty()
            || mail.attachments.iter().any(|item| item.quantity == 0)
        {
            return Err(RepositoryError::CorruptData);
        }
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 7))")
            .bind(mail.operation_id.get())
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        if let Some(row) =
            sqlx::query("SELECT id, recipient_account_id, kind FROM mails WHERE operation_id = $1")
                .bind(mail.operation_id.get())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(repository_db_error)?
        {
            let recipient: i64 = row
                .try_get("recipient_account_id")
                .map_err(repository_db_error)?;
            let kind: String = row.try_get("kind").map_err(repository_db_error)?;
            if recipient != mail.recipient.get() || kind != mail_kind_text(MailKind::System) {
                return Err(RepositoryError::CorruptData);
            }
            let mail_id = row.try_get("id").map_err(repository_db_error)?;
            transaction.commit().await.map_err(repository_db_error)?;
            return Ok(MailSendCommit {
                mail_id,
                sender_pang: 0,
                replayed: true,
                escrowed: Vec::new(),
            });
        }
        lock_active_account(&mut transaction, mail.recipient).await?;
        let mail_id: i64 = sqlx::query_scalar(
            "INSERT INTO mails (operation_id, recipient_account_id, sender_account_id, \
                 sender_name, kind, message, pang_cost, sender_pang_after) \
             VALUES ($1, $2, NULL, $3, $4, $5, 0, 0) RETURNING id",
        )
        .bind(mail.operation_id.get())
        .bind(mail.recipient.get())
        .bind(&mail.sender_name)
        .bind(mail_kind_text(MailKind::System))
        .bind(&mail.message)
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        for (slot, attachment) in mail.attachments.iter().enumerate() {
            sqlx::query(
                "INSERT INTO mail_attachments (mail_id, slot, item_type_id, quantity) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(mail_id)
            .bind(i16::try_from(slot).map_err(|_| RepositoryError::CorruptData)?)
            .bind(i64::from(attachment.item_type_id.get()))
            .bind(i32::try_from(attachment.quantity).map_err(|_| RepositoryError::CorruptData)?)
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        }
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(MailSendCommit {
            mail_id,
            sender_pang: 0,
            replayed: false,
            escrowed: Vec::new(),
        })
    }

    pub(crate) async fn claim_mail_inner(
        &self,
        account_id: AccountId,
        mail_id: i64,
        definitions: Vec<ItemDefinition>,
    ) -> Result<MailClaim, RepositoryError> {
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        let owned: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM mails WHERE id = $1 AND recipient_account_id = $2 FOR UPDATE",
        )
        .bind(mail_id)
        .bind(account_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if owned.is_none() {
            return Err(RepositoryError::NotFound);
        }
        let rows = sqlx::query(
            "SELECT id, item_type_id, quantity FROM mail_attachments \
             WHERE mail_id = $1 AND claimed_at IS NULL ORDER BY slot FOR UPDATE",
        )
        .bind(mail_id)
        .fetch_all(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if rows.is_empty() {
            return Err(RepositoryError::NotFound);
        }
        let mut claimed = Vec::with_capacity(rows.len());
        let mut pang_balance = None;
        for row in &rows {
            let attachment_id: i64 = row.try_get("id").map_err(repository_db_error)?;
            let attachment = attachment_from_row(
                row.try_get("item_type_id").map_err(repository_db_error)?,
                row.try_get("quantity").map_err(repository_db_error)?,
            )?;
            if attachment.item_type_id == PANG_POUCH {
                // A Pang Pouch is Pang, not an item (SuperSS-Dev `item_manager::addItem`,
                // `Game Server/GAME/item_manager.cpp:1597-1617`).
                let balance: i64 = sqlx::query_scalar(
                    "UPDATE profiles SET pang = pang + $2, updated_at = now() \
                     WHERE account_id = $1 RETURNING pang",
                )
                .bind(account_id.get())
                .bind(i64::from(attachment.quantity))
                .fetch_optional(&mut *transaction)
                .await
                .map_err(repository_db_error)?
                .ok_or(RepositoryError::CorruptData)?;
                sqlx::query("UPDATE mail_attachments SET claimed_at = now() WHERE id = $1")
                    .bind(attachment_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(repository_db_error)?;
                pang_balance =
                    Some(u64::try_from(balance).map_err(|_| RepositoryError::CorruptData)?);
                continue;
            }
            let definition = definitions
                .iter()
                .find(|definition| definition.type_id == attachment.item_type_id)
                .copied()
                .ok_or(RepositoryError::CorruptData)?;
            let item = grant_claimed_item(
                &mut transaction,
                account_id,
                definition,
                attachment.quantity,
                &format!("mail.{attachment_id}"),
            )
            .await?;
            sqlx::query(
                "UPDATE mail_attachments SET claimed_at = now(), claimed_inventory_id = $2 \
                 WHERE id = $1",
            )
            .bind(attachment_id)
            .bind(item.inventory_id.get())
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
            claimed.push(item);
        }
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(MailClaim {
            items: claimed,
            pang_balance,
        })
    }
}

/// Takes one letter attachment out of the sender's inventory (issue #69).
///
/// The row must be the sender's, of that catalog id, hold the units, and be neither equipped
/// (club, ball, consumable slot) nor worn (part slot); a unique row also must not carry club
/// workshop progress, which a claim could not restore, and the recipient must not already own
/// one (SuperSS refuses a unique the recipient owns, `GAME/channel.cpp:13764-13900`). A unique row
/// is deleted and re-created on claim; a stack loses the units. Any refusal is `NotFound`.
async fn escrow_letter_item(
    transaction: &mut Transaction<'_, Postgres>,
    sender: AccountId,
    recipient: AccountId,
    escrow: pangya_domain::MailEscrow,
    type_id: ItemTypeId,
) -> Result<MailClaimedItem, RepositoryError> {
    let row = sqlx::query(
        "SELECT quantity, inventory_class FROM inventory_items \
         WHERE account_id = $1 AND id = $2 AND item_type_id = $3 FOR UPDATE",
    )
    .bind(sender.get())
    .bind(escrow.inventory_id.get())
    .bind(i64::from(type_id.get()))
    .fetch_optional(&mut **transaction)
    .await
    .map_err(repository_db_error)?
    .ok_or(RepositoryError::NotFound)?;
    let before: i64 = row.try_get("quantity").map_err(repository_db_error)?;
    let class: String = row
        .try_get("inventory_class")
        .map_err(repository_db_error)?;
    let quantity = i64::from(escrow.quantity);
    if before < quantity {
        return Err(RepositoryError::NotFound);
    }
    let in_use: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM equipment_sets \
                        WHERE account_id = $1 AND (club_item_id = $2 OR ball_item_id = $2)) \
             OR EXISTS (SELECT 1 FROM player_equipment_slots \
                        WHERE account_id = $1 AND inventory_item_id = $2) \
             OR EXISTS (SELECT 1 FROM character_part_slots \
                        WHERE account_id = $1 AND inventory_item_id = $2) \
             OR EXISTS (SELECT 1 FROM club_set_progress \
                        WHERE account_id = $1 AND inventory_item_id = $2)",
    )
    .bind(sender.get())
    .bind(escrow.inventory_id.get())
    .fetch_one(&mut **transaction)
    .await
    .map_err(repository_db_error)?;
    if in_use {
        return Err(RepositoryError::NotFound);
    }
    let after = before - quantity;
    if class == "consumable" {
        if after == 0 {
            sqlx::query("DELETE FROM inventory_items WHERE id = $1")
                .bind(escrow.inventory_id.get())
                .execute(&mut **transaction)
                .await
                .map_err(repository_db_error)?;
        } else {
            sqlx::query(
                "UPDATE inventory_items SET quantity = $2, updated_at = now() WHERE id = $1",
            )
            .bind(escrow.inventory_id.get())
            .bind(after)
            .execute(&mut **transaction)
            .await
            .map_err(repository_db_error)?;
        }
    } else {
        let recipient_owns: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM inventory_items \
                            WHERE account_id = $1 AND item_type_id = $2)",
        )
        .bind(recipient.get())
        .bind(i64::from(type_id.get()))
        .fetch_one(&mut **transaction)
        .await
        .map_err(repository_db_error)?;
        if recipient_owns || after != 0 {
            return Err(RepositoryError::NotFound);
        }
        sqlx::query("DELETE FROM inventory_items WHERE id = $1")
            .bind(escrow.inventory_id.get())
            .execute(&mut **transaction)
            .await
            .map_err(repository_db_error)?;
    }
    Ok(MailClaimedItem {
        inventory_id: escrow.inventory_id,
        item_type_id: type_id,
        quantity_before: u32::try_from(before).map_err(|_| RepositoryError::CorruptData)?,
        quantity_after: u32::try_from(after).map_err(|_| RepositoryError::CorruptData)?,
    })
}

/// Files one granted item exactly as a purchase would: a new row for a unique item, or a stack
/// for a consumable. `acquisition` is the unique row key a new row is filed under.
pub(crate) async fn grant_claimed_item(
    transaction: &mut Transaction<'_, Postgres>,
    account_id: AccountId,
    definition: ItemDefinition,
    quantity: u32,
    acquisition: &str,
) -> Result<MailClaimedItem, RepositoryError> {
    let class = claim_inventory_class(definition.kind)?;
    let type_id = i64::from(definition.type_id.get());
    let quantity_i64 = i64::from(quantity);
    let (inventory_id, before, after) = match definition.stacking {
        ItemStacking::Unique => {
            if quantity != 1 {
                return Err(RepositoryError::CorruptData);
            }
            let durability = match definition.durability {
                ItemDurability::Nondurable => None,
                ItemDurability::Durable { max, .. } if max > 0 => Some(i64::from(max)),
                ItemDurability::Durable { .. } => return Err(RepositoryError::CorruptData),
            };
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO inventory_items \
                 (account_id, item_type_id, starter_key, quantity, durability, inventory_class) \
                 VALUES ($1, $2, $3, 1, $4, $5) RETURNING id",
            )
            .bind(account_id.get())
            .bind(type_id)
            .bind(acquisition)
            .bind(durability)
            .bind(class)
            .fetch_one(&mut **transaction)
            .await
            .map_err(repository_db_error)?;
            (id, 0_i64, 1_i64)
        }
        ItemStacking::Stackable { max_stack } => {
            if !matches!(definition.kind, ItemKind::Consumable) {
                return Err(RepositoryError::CorruptData);
            }
            let existing = sqlx::query(
                "SELECT id, quantity FROM inventory_items \
                 WHERE account_id = $1 AND item_type_id = $2 AND inventory_class = 'consumable' \
                 ORDER BY id FOR UPDATE",
            )
            .bind(account_id.get())
            .bind(type_id)
            .fetch_optional(&mut **transaction)
            .await
            .map_err(repository_db_error)?;
            if let Some(row) = existing {
                let id: i64 = row.try_get("id").map_err(repository_db_error)?;
                let current: i64 = row.try_get("quantity").map_err(repository_db_error)?;
                let after = current
                    .checked_add(quantity_i64)
                    .filter(|after| *after <= i64::from(max_stack))
                    .ok_or(RepositoryError::BalanceOverflow)?;
                sqlx::query(
                    "UPDATE inventory_items SET quantity = $2, updated_at = now() WHERE id = $1",
                )
                .bind(id)
                .bind(after)
                .execute(&mut **transaction)
                .await
                .map_err(repository_db_error)?;
                (id, current, after)
            } else {
                if quantity_i64 > i64::from(max_stack) {
                    return Err(RepositoryError::BalanceOverflow);
                }
                let id: i64 = sqlx::query_scalar(
                    "INSERT INTO inventory_items \
                     (account_id, item_type_id, starter_key, quantity, inventory_class) \
                     VALUES ($1, $2, $3, $4, 'consumable') RETURNING id",
                )
                .bind(account_id.get())
                .bind(type_id)
                .bind(acquisition)
                .bind(quantity_i64)
                .fetch_one(&mut **transaction)
                .await
                .map_err(repository_db_error)?;
                (id, 0, quantity_i64)
            }
        }
    };
    Ok(MailClaimedItem {
        inventory_id: InventoryItemId::new(inventory_id)
            .map_err(|_| RepositoryError::CorruptData)?,
        item_type_id: definition.type_id,
        quantity_before: u32::try_from(before).map_err(|_| RepositoryError::CorruptData)?,
        quantity_after: u32::try_from(after).map_err(|_| RepositoryError::CorruptData)?,
    })
}
