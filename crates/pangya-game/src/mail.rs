//! Retail mailbox and shop gifting (issue #7).
//!
//! A mailbox request never closes the session: a body that does not decode, a storage failure
//! and a refusal are all answered with the error code SuperSS sends for that request, which is
//! how the issue's behavioural reference keeps the client's mailbox dialog alive
//! (`Game Server/GAME/channel.cpp:13606-14230`).

use super::*;
use pangya_domain::{
    MailAttachment, MailDetail, MailEscrow, MailKind, MailSend, MailSummary, RepositoryError,
};
use pangya_protocol::{
    RetailItemStatusChange, RetailItemStatusUpdate, RetailMailClaimRequest, RetailMailClaimResult,
    RetailMailDeleteRequest, RetailMailItem, RetailMailRead, RetailMailReadRequest,
    RetailMailRecord, RetailMailSendRequest, RetailMailSendResult, RetailMailbox,
    RetailMailboxAfterDelete, RetailMailboxPage, RetailMailboxRequest, RetailUnreadMail,
};

/// Client mailbox opcodes, `0x0143..=0x0147` (PacketDoc `gameservice/client/0143-0147.ksy`).
pub(crate) const RETAIL_MAIL_OPCODES: std::ops::RangeInclusive<u16> = 0x0143..=0x0147;

/// SuperSS's default codes for a failed request that is not a channel error.
const MAILBOX_FAILED: u32 = 0x0550_0200;
const MAIL_READ_FAILED: u32 = 0x0550_0250;
const MAIL_DELETE_FAILED: u32 = 0x0550_0150;
/// `0x790002 & 0xffff`: SuperSS's invalid-page refusal (`channel.cpp:13619-13622`,
/// `:14157-14160`).
const MAIL_INVALID_PAGE: u32 = 2;
/// `STDA_MAKE_ERROR(CHANNEL, 0x5500251, 1)`: the mail does not exist (`channel.cpp:13713`).
const MAIL_NOT_FOUND: u32 = 1;
/// Cost of a letter without attachments (SuperSS `channel.cpp:13917-13921`; PacketDoc
/// `client/0145.ksy:12-14`).
const LETTER_PANG_COST: u64 = 100;
/// Pang per attached item (SuperSS `GAME/channel.cpp:13764-13900`).
const LETTER_ITEM_PANG_COST: u64 = 500;
/// Most units of a consumable one attachment may carry (SuperSS `channel.cpp:13764-13900`).
const LETTER_MAX_CONSUMABLE_UNITS: u32 = 99;

/// Gift statuses from SuperSS `channel::requestGiftItemShop`.
mod gift_status {
    /// Item could not be initialised (`channel.cpp:6355`).
    pub const INVALID_ITEM: u32 = 1;
    /// Item is not giftable (`:6499`).
    pub const NOT_GIFTABLE: u32 = 6;
    /// Balance cannot cover the gift (`:6519`).
    pub const INSUFFICIENT: u32 = 7;
    /// Mailbox delivery failed (`:6579`).
    pub const DELIVERY_FAILED: u32 = 8;
    /// The request carried no item (`:6654`).
    pub const EMPTY: u32 = 9;
    /// Any other failure (the outer handler's default).
    pub const FAILED: u32 = 10;
}

fn mail_item(attachment: MailAttachment) -> RetailMailItem {
    RetailMailItem {
        item_type_id: attachment.item_type_id.get(),
        quantity: attachment.quantity,
    }
}

fn mail_record(summary: &MailSummary) -> Option<RetailMailRecord> {
    Some(RetailMailRecord {
        mail_id: i32::try_from(summary.id).ok()?,
        sender: summary.sender_name.as_bytes().to_vec(),
        message: summary.message.clone(),
        visit_count: i32::try_from(summary.visit_count).unwrap_or(i32::MAX),
        read: summary.read,
        attachment_count: summary.attachment_count,
        first_attachment: summary.first_attachment.map(mail_item),
    })
}

fn mail_date(detail: &MailDetail) -> Vec<u8> {
    chrono::DateTime::<chrono::Utc>::from(detail.sent_at)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
        .into_bytes()
}

fn unix_now() -> u32 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u32::try_from(elapsed.as_secs()).unwrap_or(u32::MAX)
        })
}

/// Derives the operation key of one mail-producing frame, as the purchase path does.
fn mail_operation_id(
    tag: &[u8],
    account_id: AccountId,
    scope: uuid::Uuid,
    sequence: u64,
    payload: &[u8],
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(tag);
    hasher.update(scope.as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(sequence.to_le_bytes());
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

/// Who a level-up prize comes from, as K4T sends it (`Functions/EXP/EXPCoreSystem.cs:47`).
pub(crate) const LEVEL_UP_PRIZE_SENDER: &str = "@GM";
/// A level-up prize's message, SuperSS-Dev's (`SESSION/player.cpp:173`).
pub(crate) const LEVEL_UP_PRIZE_MESSAGE: &[u8] = b"Level UP! Prize.";

/// The idempotency key of `account_id`'s prize for reaching `level`: one per account and level.
pub(crate) fn level_up_prize_operation_id(account_id: AccountId, level: u8) -> EconomyOperationId {
    mail_operation_id(
        b"level-up-prize",
        account_id,
        uuid::Uuid::nil(),
        u64::from(level),
        &[],
    )
}

/// The attachments of a level's prize mail, from `LevelUpPrizeItem.iff`.
///
/// A Pang Pouch keeps its quantity: it is credited as Pang on claim. Any other prize must be a
/// catalog item, or the claim could never deliver it, and is skipped otherwise. A unique item is
/// one unit: the table's quantity for a timed mascot counts days (SuperSS-Dev turns it into a
/// duration, `item_manager::initItemFromBuyItem`, `GAME/item_manager.cpp:238`), which this inventory does not keep, the same
/// rule Papel and box prizes follow (`boxes.rs`). A stack is capped at its catalog maximum.
pub(crate) fn level_up_prize_attachments(catalog: &Catalog, level: u16) -> Vec<MailAttachment> {
    catalog
        .level_up_prizes(level)
        .into_iter()
        .filter_map(|prize| {
            let item_type_id = ItemTypeId::new(prize.type_id);
            if item_type_id == pangya_domain::PANG_POUCH {
                return Some(MailAttachment {
                    item_type_id,
                    quantity: prize.quantity,
                });
            }
            let Some(definition) = catalog.item_definition(item_type_id) else {
                tracing::warn!(
                    type_id = prize.type_id,
                    level,
                    "level-up prize is not a catalog item"
                );
                return None;
            };
            let quantity = match definition.stacking {
                pangya_domain::ItemStacking::Unique => 1,
                pangya_domain::ItemStacking::Stackable { max_stack } => {
                    prize.quantity.min(max_stack)
                }
            };
            Some(MailAttachment {
                item_type_id,
                quantity,
            })
        })
        .take(pangya_domain::MAX_MAIL_ATTACHMENTS)
        .collect()
}

/// What a mailbox request changed, so the caller can refresh projections.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MailOutcome {
    /// The account's inventory or balance changed.
    pub(crate) durable_change: bool,
    /// A mail was delivered to this account, which should be told.
    pub(crate) delivered_to: Option<AccountId>,
}

impl<R> GameService<R>
where
    R: HandoverRepository + PlayerRepository + MatchRepository + EconomyRepository + 'static,
{
    /// Handles one mailbox request (`0x0143`-`0x0147`).
    pub(crate) async fn handle_retail_mail(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        identity: &RoomIdentity,
        opcode: u16,
        payload: &[u8],
        scope: uuid::Uuid,
        sequence: u64,
    ) -> Result<MailOutcome, GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        let account_id = identity.account_id;
        match opcode {
            RetailMailboxRequest::OPCODE => {
                let page = decode_packet_payload::<RetailMailboxRequest>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map(|request| request.page)
                .unwrap_or(0);
                let response = self.mailbox_page_response(account_id, page).await;
                self.send(framed, &RetailMailbox(response)).await?;
            }
            RetailMailReadRequest::OPCODE => {
                let response = match decode_packet_payload::<RetailMailReadRequest>(
                    payload,
                    profile,
                    ServiceKind::Game,
                ) {
                    Ok(request) => {
                        match self
                            .repository
                            .read_mail(account_id, i64::from(request.mail_id))
                            .await
                        {
                            Ok(Some(detail)) => RetailMailRead::Mail {
                                mail_id: request.mail_id,
                                sender: detail.sender_name.as_bytes().to_vec(),
                                date: mail_date(&detail),
                                message: detail.message.clone(),
                                attachments: detail
                                    .attachments
                                    .iter()
                                    .copied()
                                    .map(mail_item)
                                    .collect(),
                            },
                            Ok(None) => RetailMailRead::Error(MAIL_NOT_FOUND),
                            Err(_) => RetailMailRead::Error(MAIL_READ_FAILED),
                        }
                    }
                    Err(_) => RetailMailRead::Error(MAIL_READ_FAILED),
                };
                self.send(framed, &response).await?;
            }
            RetailMailSendRequest::OPCODE => {
                return self
                    .send_retail_letter(framed, identity, payload, scope, sequence)
                    .await;
            }
            RetailMailClaimRequest::OPCODE => {
                return self.claim_retail_mail(framed, account_id, payload).await;
            }
            RetailMailDeleteRequest::OPCODE => {
                let response = match decode_packet_payload::<RetailMailDeleteRequest>(
                    payload,
                    profile,
                    ServiceKind::Game,
                ) {
                    Ok(request) if request.page <= 0 => RetailMailboxPage::Error(MAIL_INVALID_PAGE),
                    Ok(request) => {
                        let ids = request.mail_ids.iter().copied().map(i64::from).collect();
                        match self.repository.delete_mails(account_id, ids).await {
                            Ok(()) => self.mailbox_page_response(account_id, request.page).await,
                            Err(_) => RetailMailboxPage::Error(MAIL_DELETE_FAILED),
                        }
                    }
                    Err(_) => RetailMailboxPage::Error(MAIL_DELETE_FAILED),
                };
                self.send(framed, &RetailMailboxAfterDelete(response))
                    .await?;
            }
            _ => return Err(GameRuntimeError::Protocol),
        }
        Ok(MailOutcome::default())
    }

    async fn mailbox_page_response(&self, account_id: AccountId, page: i32) -> RetailMailboxPage {
        let Ok(page_number) = u32::try_from(page) else {
            return RetailMailboxPage::Error(MAIL_INVALID_PAGE);
        };
        if page_number == 0 {
            return RetailMailboxPage::Error(MAIL_INVALID_PAGE);
        }
        match self.repository.mailbox_page(account_id, page_number).await {
            Ok(listing) => {
                let mails: Vec<_> = listing.mails.iter().filter_map(mail_record).collect();
                // SuperSS answers an empty page with a page count of one
                // (`channel.cpp:13661-13664`).
                let total_pages = if mails.is_empty() {
                    1
                } else {
                    i32::try_from(listing.total_pages).unwrap_or(i32::MAX)
                };
                RetailMailboxPage::Page {
                    page,
                    total_pages,
                    mails,
                }
            }
            Err(_) => RetailMailboxPage::Error(MAILBOX_FAILED),
        }
    }

    /// Sends the unread list (`0x0210`) when there is anything unread.
    ///
    /// SuperSS sends it at login and whenever mail arrives
    /// (`GAME/login_manager.cpp:1116-1127`, `Game Server/game_server.cpp:3734-3780`). An empty
    /// list is not sent: it would only add a frame to every login.
    pub(crate) async fn push_retail_unread_mail(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
    ) -> Result<(), GameRuntimeError> {
        let unread = self
            .repository
            .unread_mails(account_id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        let mails: Vec<_> = unread.iter().filter_map(mail_record).collect();
        if mails.is_empty() {
            return Ok(());
        }
        self.send(framed, &RetailUnreadMail { mails }).await
    }

    /// Sends a player letter (`0x0145`).
    ///
    /// SuperSS charges 100 Pang for a letter and 500 per attached item
    /// (`GAME/channel.cpp:13764-13921`). Up to four items may go (issue #69): balls, club sets,
    /// consumables and parts the client marks mailable (`can_send_mail_and_personal_shop`,
    /// `channel.cpp:13797-13799`), a consumable at most 99 units; the repository takes them out
    /// of the sender's inventory in the same transaction, refusing equipped or worn rows, and the
    /// sender gets the `0x0216` delta before `0x00c8` and `0x0213 {0}`.
    async fn send_retail_letter(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        identity: &RoomIdentity,
        payload: &[u8],
        scope: uuid::Uuid,
        sequence: u64,
    ) -> Result<MailOutcome, GameRuntimeError> {
        let account_id = identity.account_id;
        let refuse = RetailMailSendResult {
            status: RetailMailSendResult::REFUSED,
        };
        let Ok(request) = decode_packet_payload::<RetailMailSendRequest>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        ) else {
            self.send(framed, &refuse).await?;
            return Ok(MailOutcome::default());
        };
        let own_uid = u32::try_from(account_id.get()).unwrap_or(0);
        let recipient = AccountId::new(i64::from(request.recipient_uid)).ok();
        let cost = LETTER_PANG_COST
            + LETTER_ITEM_PANG_COST * u64::try_from(request.items.len()).unwrap_or(u64::MAX / 2);
        let attachments: Option<Vec<(MailAttachment, MailEscrow)>> = request
            .items
            .iter()
            .map(|item| {
                let type_id = ItemTypeId::new(item.item_type_id);
                let definition = self.catalog.item_definition(type_id)?;
                let quantity = match definition.kind {
                    ItemKind::Consumable => item.quantity,
                    ItemKind::Ball | ItemKind::ClubSet | ItemKind::CharacterPart => 1,
                    _ => return None,
                };
                if !self.catalog.is_mailable(type_id)
                    || !(1..=LETTER_MAX_CONSUMABLE_UNITS).contains(&quantity)
                {
                    return None;
                }
                Some((
                    MailAttachment {
                        item_type_id: type_id,
                        quantity,
                    },
                    MailEscrow {
                        inventory_id: InventoryItemId::new(i64::from(item.inventory_id)).ok()?,
                        quantity,
                    },
                ))
            })
            .collect();
        let valid = request.sender_uid == own_uid
            && attachments.is_some()
            && !request.message.is_empty()
            && request.pang_cost == cost;
        let (attachments, escrow): (Vec<_>, Vec<_>) =
            attachments.unwrap_or_default().into_iter().unzip();
        let (Some(recipient), true) = (recipient, valid) else {
            tracing::debug!(
                items = request.items.len(),
                "retail letter refused before commit"
            );
            self.send(framed, &refuse).await?;
            return Ok(MailOutcome::default());
        };
        let committed = self
            .repository
            .send_mail(MailSend {
                operation_id: mail_operation_id(
                    b"retail-letter",
                    account_id,
                    scope,
                    sequence,
                    payload,
                ),
                sender: account_id,
                sender_name: identity.nickname.display().to_owned(),
                recipient,
                kind: MailKind::Letter,
                message: request.message,
                pang_cost: cost,
                attachments,
                escrow,
            })
            .await;
        match committed {
            Ok(commit) => {
                // SuperSS: the `0x0216` delta, `0x00c8`, then `0x0213 {0}`
                // (`channel.cpp:13900-13942`).
                if !commit.escrowed.is_empty() {
                    let unix_time = SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |elapsed| elapsed.as_secs());
                    self.send(
                        framed,
                        &RetailCardItemsUpdate {
                            unix_time: u32::try_from(unix_time).unwrap_or(u32::MAX),
                            items: commit
                                .escrowed
                                .iter()
                                .map(|item| RetailCardItemChange {
                                    item_type_id: item.item_type_id.get(),
                                    inventory_id: u32::try_from(item.inventory_id.get())
                                        .unwrap_or(0),
                                    quantity_before: item.quantity_before,
                                    quantity_after: item.quantity_after,
                                })
                                .collect(),
                        },
                    )
                    .await?;
                }
                self.send(
                    framed,
                    &RetailPangSpent {
                        remaining: commit.sender_pang,
                        spent: cost,
                    },
                )
                .await?;
                self.send(framed, &RetailMailSendResult { status: 0 })
                    .await?;
                Ok(MailOutcome {
                    durable_change: true,
                    delivered_to: (!commit.replayed).then_some(recipient),
                })
            }
            Err(error) => {
                tracing::debug!(%error, "retail letter refused");
                self.send(framed, &refuse).await?;
                Ok(MailOutcome::default())
            }
        }
    }

    /// Claims a mail's attachments into the inventory (`0x0146`).
    ///
    /// SuperSS sends the item deltas (`0x0216`) and then `0x0214 {0}`
    /// (`GAME/channel.cpp:14100-14104`); PacketDoc's `client/0146.ksy` lists the same pair.
    async fn claim_retail_mail(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        payload: &[u8],
    ) -> Result<MailOutcome, GameRuntimeError> {
        let status = |status| RetailMailClaimResult { status };
        let Ok(request) = decode_packet_payload::<RetailMailClaimRequest>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        ) else {
            self.send(framed, &status(RetailMailClaimResult::FAILED))
                .await?;
            return Ok(MailOutcome::default());
        };
        let mail_id = i64::from(request.mail_id);
        let attachments = match self.repository.mail_attachments(account_id, mail_id).await {
            Ok(Some(attachments)) => attachments,
            Ok(None) | Err(_) => {
                self.send(framed, &status(RetailMailClaimResult::FAILED))
                    .await?;
                return Ok(MailOutcome::default());
            }
        };
        if attachments.is_empty() {
            self.send(framed, &status(RetailMailClaimResult::NO_ITEMS))
                .await?;
            return Ok(MailOutcome::default());
        }
        // A Pang Pouch is credited as Pang and needs no definition.
        let Some(definitions) = attachments
            .iter()
            .filter(|attachment| attachment.item_type_id != pangya_domain::PANG_POUCH)
            .map(|attachment| {
                self.catalog
                    .item_definition(attachment.item_type_id)
                    .copied()
            })
            .collect::<Option<Vec<_>>>()
        else {
            self.send(framed, &status(RetailMailClaimResult::ADD_FAILED))
                .await?;
            return Ok(MailOutcome::default());
        };
        match self
            .repository
            .claim_mail(account_id, mail_id, definitions)
            .await
        {
            Ok(claim) => {
                let items = claim
                    .items
                    .iter()
                    .map(|item| {
                        Ok(RetailItemStatusChange {
                            item_type_id: item.item_type_id.get(),
                            inventory_slot: u32::try_from(item.inventory_id.get())
                                .map_err(|_| GameRuntimeError::Snapshot)?,
                            quantity_before: item.quantity_before,
                            quantity_after: item.quantity_after,
                        })
                    })
                    .collect::<Result<Vec<_>, GameRuntimeError>>()?;
                self.send(
                    framed,
                    &RetailItemStatusUpdate {
                        unix_time: unix_now(),
                        items,
                    },
                )
                .await?;
                if let Some(remaining) = claim.pang_balance {
                    // SuperSS updates the balance with `0x00C8 {pang, 0}` after a pouch
                    // (`Game Server/GAME/match.cpp:1815-1821` uses the same frame for Pang).
                    self.send(
                        framed,
                        &RetailPangSpent {
                            remaining,
                            spent: 0,
                        },
                    )
                    .await?;
                }
                self.send(framed, &status(0)).await?;
                Ok(MailOutcome {
                    durable_change: true,
                    delivered_to: None,
                })
            }
            Err(error) => {
                tracing::debug!(%error, "retail mail claim refused");
                let code = match error {
                    RepositoryError::NotFound => RetailMailClaimResult::NO_ITEMS,
                    RepositoryError::BalanceOverflow | RepositoryError::CorruptData => {
                        RetailMailClaimResult::ADD_FAILED
                    }
                    _ => RetailMailClaimResult::FAILED,
                };
                self.send(framed, &status(code)).await?;
                Ok(MailOutcome::default())
            }
        }
    }

    /// Buys items for another player and delivers them to that player's mailbox (`0x001f`).
    ///
    /// SuperSS `channel::requestGiftItemShop` (`GAME/channel.cpp:6286-6660`): validate every
    /// line, check the balance, debit, put the items in a mail with
    /// `MailBoxManager::sendMessageWithItem` (`:6559`), then send `0x00c8` when Pang was spent
    /// (`:6615-6623`) and `0x006a {0, pang, cookie}` (`:6639-6645`). Prices come from this
    /// server's catalog, exactly as for a purchase; the client's prices are ignored.
    pub(crate) async fn handle_retail_gift(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        identity: &RoomIdentity,
        payload: &[u8],
        scope: uuid::Uuid,
        sequence: u64,
    ) -> Result<MailOutcome, GameRuntimeError> {
        let account_id = identity.account_id;
        let refuse = |status: u32| async move {
            let (pang, cookie) = self.retail_balances(account_id).await?;
            Ok::<_, GameRuntimeError>(RetailGiftPurchaseResponse {
                status,
                pang,
                cookie,
            })
        };
        let Ok(request) = decode_packet_payload::<RetailGiftPurchaseRequest>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        ) else {
            let response = refuse(gift_status::FAILED).await?;
            self.send(framed, &response).await?;
            return Ok(MailOutcome::default());
        };
        let Some(economy) = self.config.economy else {
            let response = refuse(gift_status::FAILED).await?;
            self.send(framed, &response).await?;
            return Ok(MailOutcome::default());
        };
        if request.items.is_empty() {
            let response = refuse(gift_status::EMPTY).await?;
            self.send(framed, &response).await?;
            return Ok(MailOutcome::default());
        }
        let mut attachments = Vec::with_capacity(request.items.len());
        let mut cost = 0_u64;
        for item in &request.items {
            let Some(definition) = self.resolve_offer(ItemTypeId::new(item.item_type_id)) else {
                let response = refuse(gift_status::NOT_GIFTABLE).await?;
                self.send(framed, &response).await?;
                return Ok(MailOutcome::default());
            };
            // The same pack rule as a purchase: a consumable bundle names its units and is
            // charged per pack, and the cap counts packs.
            let Some((packs, pack_units)) =
                crate::retail_packs(self.pack_units(&definition), item.quantity)
            else {
                let response = refuse(gift_status::INVALID_ITEM).await?;
                self.send(framed, &response).await?;
                return Ok(MailOutcome::default());
            };
            // The same package rule as a purchase: a ball pack is one unique ball definition.
            let quantity = match definition.stacking {
                pangya_domain::ItemStacking::Unique
                    if matches!(definition.kind, ItemKind::Ball) =>
                {
                    1
                }
                pangya_domain::ItemStacking::Unique => item.quantity,
                pangya_domain::ItemStacking::Stackable { max_stack }
                    if item.quantity <= max_stack =>
                {
                    item.quantity
                }
                pangya_domain::ItemStacking::Stackable { .. } => 0,
            };
            let valid = matches!(definition.kind, ItemKind::Consumable)
                || matches!(definition.stacking, pangya_domain::ItemStacking::Unique);
            if quantity == 0
                || packs > economy.max_purchase_quantity
                || (matches!(definition.stacking, pangya_domain::ItemStacking::Unique)
                    && quantity != 1)
                || matches!(definition.kind, ItemKind::Character)
                || !valid
            {
                let response = refuse(gift_status::INVALID_ITEM).await?;
                self.send(framed, &response).await?;
                return Ok(MailOutcome::default());
            }
            let Some(price) = definition.pang_price() else {
                let response = refuse(gift_status::NOT_GIFTABLE).await?;
                self.send(framed, &response).await?;
                return Ok(MailOutcome::default());
            };
            // `quantity` is units; a bundle costs its price once per pack.
            let charged = if pack_units > 1 { packs } else { quantity };
            cost = cost.saturating_add(price.saturating_mul(u64::from(charged)));
            attachments.push(MailAttachment {
                item_type_id: definition.type_id,
                quantity,
            });
        }
        if attachments.len() > pangya_domain::MAX_MAIL_ATTACHMENTS {
            let response = refuse(gift_status::INVALID_ITEM).await?;
            self.send(framed, &response).await?;
            return Ok(MailOutcome::default());
        }
        let Ok(recipient) = AccountId::new(i64::from(request.recipient_uid)) else {
            let response = refuse(gift_status::DELIVERY_FAILED).await?;
            self.send(framed, &response).await?;
            return Ok(MailOutcome::default());
        };
        let committed = timeout(
            economy.command_timeout,
            self.repository.send_mail(MailSend {
                operation_id: mail_operation_id(
                    b"retail-gift",
                    account_id,
                    scope,
                    sequence,
                    payload,
                ),
                sender: account_id,
                sender_name: identity.nickname.display().to_owned(),
                recipient,
                kind: MailKind::Gift,
                message: request.message,
                pang_cost: cost,
                attachments,
                escrow: Vec::new(),
            }),
        )
        .await;
        let commit = match committed {
            Ok(Ok(commit)) => commit,
            Ok(Err(error)) => {
                tracing::debug!(%error, "retail gift refused");
                let status = match error {
                    RepositoryError::BalanceInsufficient => gift_status::INSUFFICIENT,
                    RepositoryError::NotFound | RepositoryError::AccountInactive => {
                        gift_status::DELIVERY_FAILED
                    }
                    _ => gift_status::FAILED,
                };
                let response = refuse(status).await?;
                self.send(framed, &response).await?;
                return Ok(MailOutcome::default());
            }
            Err(_) => {
                let response = refuse(gift_status::FAILED).await?;
                self.send(framed, &response).await?;
                return Ok(MailOutcome::default());
            }
        };
        let (_, cookie) = self.retail_balances(account_id).await?;
        if cost > 0 {
            self.send(
                framed,
                &RetailPangSpent {
                    remaining: commit.sender_pang,
                    spent: cost,
                },
            )
            .await?;
        }
        self.send(
            framed,
            &RetailGiftPurchaseResponse {
                status: 0,
                pang: commit.sender_pang,
                cookie,
            },
        )
        .await?;
        Ok(MailOutcome {
            durable_change: true,
            delivered_to: (!commit.replayed).then_some(recipient),
        })
    }
}
