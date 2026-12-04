//! U.S. 852 mailbox packets (issue #7).
//!
//! Layout authority, in order: PacketDoc `gameservice/client/0143-0147.ksy` and
//! `gameservice/server/0210-0215.ksy`; SuperSS `packet_func::pacote210`-`pacote216`
//! (`Game Server/PACKET/packet_func_sv.cpp:5680-5802`) and its `MailBox` / `EmailInfo::item`
//! structs (`Game Server/TYPE/pangya_game_st.h:2662-2731`); K4T (US source)
//! `Functions/MailBoxCoreSystem.cs`. Where PacketDoc disagrees with both servers, the servers
//! are followed and the disagreement is noted on the type.

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

fn check_decode_profile(
    profile: &CompatibilityProfile,
    reader: &PacketReader<'_>,
) -> Result<(), PacketDecodeError> {
    profile
        .require_us852()
        .map_err(|error| reader.invalid(error.to_string()))
}

fn check_encode_profile(profile: &CompatibilityProfile) -> Result<(), PacketEncodeError> {
    profile.require_us852().map_err(Into::into)
}

/// Writes `value` into a NUL-padded field, truncated to leave a terminator.
fn fixed_truncated(
    writer: &mut PacketWriter,
    value: &[u8],
    width: usize,
) -> Result<(), PacketEncodeError> {
    let end = value
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(value.len())
        .min(width.saturating_sub(1));
    writer.fixed_nul(&value[..end], width)
}

/// Bytes of one encoded attachment (`EmailInfo::item`).
pub const RETAIL_MAIL_ITEM_BYTES: usize = 55;
/// Bytes of one encoded mailbox row (`MailBox`).
pub const RETAIL_MAIL_RECORD_BYTES: usize = 137 + 4 + RETAIL_MAIL_ITEM_BYTES;
/// Most mails one delete request may name.
pub const MAX_RETAIL_MAIL_DELETES: usize = 100;
/// Longest mail body accepted from `0x0145`.
pub const MAX_RETAIL_MAIL_MESSAGE_BYTES: usize = 512;
/// Most attachments one `0x0145` may carry (SuperSS `channel.cpp:13772`).
pub const MAX_RETAIL_MAIL_SEND_ITEMS: usize = 4;

/// One attachment on the wire (`EmailInfo::item`, 55 bytes).
///
/// # Provenance
///
/// SuperSS `EmailInfo::item` (`pangya_game_st.h:2687-2701`): `i32` id, `u32` type id, `u8` time
/// flag, `i32` quantity, `i32` time, `u64` pang, `u64` cookie, `i32` GM id, `i32` gift flag,
/// 9-byte UCC index, 3 bytes, `i16` type. K4T writes the same 55 bytes with `-1` for the id and
/// GM id (`MailBoxCoreSystem.cs:58-67`, `:136-145`); PacketDoc agrees on the width and on the
/// type id and quantity offsets (`server/0212.ksy:37-50`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailMailItem {
    /// Catalog type id.
    pub item_type_id: u32,
    /// Quantity.
    pub quantity: u32,
}

impl RetailMailItem {
    fn encode_body(self, writer: &mut PacketWriter) {
        writer.i32_le(-1);
        writer.u32_le(self.item_type_id);
        writer.u8(0);
        writer.u32_le(self.quantity);
        writer.u32_le(0);
        writer.u64_le(0);
        writer.u64_le(0);
        writer.i32_le(-1);
        writer.i32_le(0);
        writer.bytes(&[0; 14]);
    }

    fn decode(reader: &mut PacketReader<'_>) -> Result<(u32, Self), PacketDecodeError> {
        let inventory_id = reader.u32_le()?;
        let item_type_id = reader.u32_le()?;
        let _time_flag = reader.u8()?;
        let quantity = reader.u32_le()?;
        let _rest = reader.array::<{ RETAIL_MAIL_ITEM_BYTES - 13 }>()?;
        Ok((
            inventory_id,
            Self {
                item_type_id,
                quantity,
            },
        ))
    }
}

/// One mailbox row (`MailBox`, 196 bytes).
///
/// # Provenance
///
/// SuperSS `MailBox` (`pangya_game_st.h:2719-2731`): `i32` id, sender (30), message preview (80),
/// 18 unknown bytes, `i32` visit count, `u8` read flag, `i32` attachment count, then one
/// attachment, always present. K4T writes the identical 196 bytes for both `0x0210` and `0x0211`
/// (`MailBoxCoreSystem.cs:51-67`, `:291-306`). PacketDoc's `0x0211` gives the sender 135 bytes and
/// makes the attachment conditional (`server/0211.ksy:28-38`); both servers disagree, so the
/// fixed record is used.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetailMailRecord {
    /// Mail id.
    pub mail_id: i32,
    /// Sender display name.
    pub sender: Vec<u8>,
    /// Message bytes; the first 79 are shown.
    pub message: Vec<u8>,
    /// Times opened.
    pub visit_count: i32,
    /// Opened at least once.
    pub read: bool,
    /// Unclaimed attachments.
    pub attachment_count: u32,
    /// First unclaimed attachment, zeroed when there is none.
    pub first_attachment: Option<RetailMailItem>,
}

impl RetailMailRecord {
    fn encode_body(&self, writer: &mut PacketWriter) -> Result<(), PacketEncodeError> {
        let start = writer.as_slice().len();
        writer.i32_le(self.mail_id);
        // SuperSS copies its 22-byte `EmailInfo::from_id` into this 30-byte field.
        let sender = &self.sender[..self.sender.len().min(21)];
        fixed_truncated(writer, sender, 30)?;
        fixed_truncated(writer, &self.message, 80)?;
        writer.bytes(&[0; 18]);
        writer.i32_le(self.visit_count);
        writer.u8(u8::from(self.read));
        writer.u32_le(self.attachment_count);
        match self.first_attachment {
            Some(item) => item.encode_body(writer),
            None => writer.bytes(&[0; RETAIL_MAIL_ITEM_BYTES]),
        }
        debug_assert_eq!(writer.as_slice().len() - start, RETAIL_MAIL_RECORD_BYTES);
        Ok(())
    }
}

fn encode_records(
    writer: &mut PacketWriter,
    records: &[RetailMailRecord],
) -> Result<(), PacketEncodeError> {
    writer.u32_le(
        u32::try_from(records.len()).map_err(|_| PacketEncodeError::Limit {
            field: "mail records",
            actual: records.len(),
            maximum: u32::MAX as usize,
        })?,
    );
    for record in records {
        record.encode_body(writer)?;
    }
    Ok(())
}

/// Unread mail list, server opcode `0x0210`, pushed at login and when mail arrives.
///
/// # Provenance
///
/// SuperSS `pacote210` (`packet_func_sv.cpp:5680-5692`): `i32` option, `u32` count, rows; sent at
/// login (`GAME/login_manager.cpp:1116-1127`) and on arrival
/// (`Game Server/game_server.cpp:3769-3776`, `u32 0`, `u32` count). K4T writes the same
/// (`MailBoxCoreSystem.cs:283-306`). PacketDoc reads the count as `u2` (`server/0210.ksy:16-23`);
/// both servers write four bytes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetailUnreadMail {
    /// Unread mails, newest first.
    pub mails: Vec<RetailMailRecord>,
}

impl EncodePacket for RetailUnreadMail {
    const OPCODE: u16 = 0x0210;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(0);
        encode_records(writer, &self.mails)
    }
}

/// Mailbox page request, client opcode `0x0143`.
///
/// # Provenance
///
/// One `u4` page counting from one: PacketDoc `client/0143.ksy:21-24`; SuperSS reads an `i32`
/// and refuses `<= 0` (`GAME/channel.cpp:13617-13620`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailMailboxRequest {
    /// Requested page.
    pub page: i32,
}

impl DecodePacket for RetailMailboxRequest {
    const OPCODE: u16 = 0x0143;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        Ok(Self {
            page: reader.i32_le()?,
        })
    }
}

/// A mailbox page, or the error code SuperSS sends in its place.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetailMailboxPage {
    /// The page.
    Page {
        /// Requested page.
        page: i32,
        /// Total pages, at least one.
        total_pages: i32,
        /// Rows, newest first.
        mails: Vec<RetailMailRecord>,
    },
    /// A non-zero error code alone.
    Error(u32),
}

impl RetailMailboxPage {
    fn encode_body(&self, writer: &mut PacketWriter) -> Result<(), PacketEncodeError> {
        match self {
            Self::Page {
                page,
                total_pages,
                mails,
            } => {
                writer.u32_le(0);
                writer.i32_le(*page);
                writer.i32_le(*total_pages);
                encode_records(writer, mails)
            }
            Self::Error(code) => {
                writer.u32_le(*code);
                Ok(())
            }
        }
    }
}

/// Mailbox page, server opcode `0x0211`.
///
/// # Provenance
///
/// SuperSS `pacote211` (`packet_func_sv.cpp:5694-5710`): `i32` error, then on success `i32` page,
/// `i32` total pages, `u32` count and rows. K4T matches (`MailBoxCoreSystem.cs:35-69`). Errors
/// carry the code alone (`GAME/channel.cpp:13671-13677`, default `0x5500200` at `:13675`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailMailbox(pub RetailMailboxPage);

impl EncodePacket for RetailMailbox {
    const OPCODE: u16 = 0x0211;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        self.0.encode_body(writer)
    }
}

/// Mailbox page after a delete, server opcode `0x0215`; the same body as `0x0211`.
///
/// # Provenance
///
/// SuperSS `pacote215` via `requestDeleteMail` (`GAME/channel.cpp:14203`), K4T
/// `PlayerGetMailList(IsDel: true)` (`MailBoxCoreSystem.cs:37-40`), PacketDoc `server/0215.ksy`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailMailboxAfterDelete(pub RetailMailboxPage);

impl EncodePacket for RetailMailboxAfterDelete {
    const OPCODE: u16 = 0x0215;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        self.0.encode_body(writer)
    }
}

/// Mail read request, client opcode `0x0144`: one `u4` mail id (PacketDoc `client/0144.ksy`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailMailReadRequest {
    /// Mail id from a mailbox row.
    pub mail_id: i32,
}

impl DecodePacket for RetailMailReadRequest {
    const OPCODE: u16 = 0x0144;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        Ok(Self {
            mail_id: reader.i32_le()?,
        })
    }
}

/// An opened mail, server opcode `0x0212`.
///
/// # Provenance
///
/// SuperSS `pacote212` (`packet_func_sv.cpp:5712-5732`): `i32` error, then `i32` id, pstring
/// sender, pstring date (`YYYY-MM-DD hh:mm:ss`, PacketDoc `server/0212.ksy:26-29`), pstring body,
/// `u8` show-items flag, `u32` count, attachments. K4T always sets the flag to 1
/// (`MailBoxCoreSystem.cs:128-133`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetailMailRead {
    /// The mail.
    Mail {
        /// Mail id.
        mail_id: i32,
        /// Sender display name.
        sender: Vec<u8>,
        /// Sent date, `YYYY-MM-DD hh:mm:ss`.
        date: Vec<u8>,
        /// Body.
        message: Vec<u8>,
        /// Unclaimed attachments.
        attachments: Vec<RetailMailItem>,
    },
    /// A non-zero error code alone.
    Error(u32),
}

impl EncodePacket for RetailMailRead {
    const OPCODE: u16 = 0x0212;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match self {
            Self::Mail {
                mail_id,
                sender,
                date,
                message,
                attachments,
            } => {
                writer.u32_le(0);
                writer.i32_le(*mail_id);
                writer.pstring(sender, 64)?;
                writer.pstring(date, 32)?;
                writer.pstring(message, MAX_RETAIL_MAIL_MESSAGE_BYTES)?;
                writer.u8(1);
                writer.u32_le(u32::try_from(attachments.len()).unwrap_or(u32::MAX));
                for item in attachments {
                    item.encode_body(writer);
                }
            }
            Self::Error(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

/// One item a `0x0145` letter tries to attach.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailMailSendItem {
    /// Sender's inventory id.
    pub inventory_id: u32,
    /// Catalog type id.
    pub item_type_id: u32,
    /// Quantity.
    pub quantity: u32,
}

/// Mail send, client opcode `0x0145`.
///
/// # Provenance
///
/// SuperSS `requestSendMail` (`GAME/channel.cpp:13754-13760`, items at `:13784`): `u32` sender
/// uid, `u32` recipient uid, pstring recipient name, `u16`, pstring body, `u64` Pang cost, `u8`
/// item count, then 55-byte `EmailInfo::item` rows. PacketDoc agrees field for field, reading
/// the cost as `u4` + 4 bytes and the count as one unknown byte (`client/0145.ksy:21-48`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailMailSendRequest {
    /// Sender uid the client claims.
    pub sender_uid: u32,
    /// Recipient account id.
    pub recipient_uid: u32,
    /// Body.
    pub message: Vec<u8>,
    /// Pang cost the client computed.
    pub pang_cost: u64,
    /// Attached items.
    pub items: Vec<RetailMailSendItem>,
}

impl DecodePacket for RetailMailSendRequest {
    const OPCODE: u16 = 0x0145;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let sender_uid = reader.u32_le()?;
        let recipient_uid = reader.u32_le()?;
        let _recipient_name = reader.pstring(64)?;
        let _unknown = reader.u16_le()?;
        let message = reader.pstring(MAX_RETAIL_MAIL_MESSAGE_BYTES)?.to_vec();
        let pang_cost = reader.u64_le()?;
        let count = usize::from(reader.u8()?);
        if count > MAX_RETAIL_MAIL_SEND_ITEMS {
            return Err(reader.invalid("mail carries too many items"));
        }
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let (inventory_id, item) = RetailMailItem::decode(reader)?;
            items.push(RetailMailSendItem {
                inventory_id,
                item_type_id: item.item_type_id,
                quantity: item.quantity,
            });
        }
        Ok(Self {
            sender_uid,
            recipient_uid,
            message,
            pang_cost,
            items,
        })
    }
}

/// Mail send result, server opcode `0x0213`: one `u32` status, `0` on success
/// (PacketDoc `server/0213.ksy`; SuperSS `GAME/channel.cpp:13936-13958`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailMailSendResult {
    /// Zero on success.
    pub status: u32,
}

impl RetailMailSendResult {
    /// SuperSS's code for any refusal that is not a channel error (`channel.cpp:13954`).
    pub const REFUSED: u32 = 0x0550_0300;
}

impl EncodePacket for RetailMailSendResult {
    const OPCODE: u16 = 0x0213;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.status);
        Ok(())
    }
}

/// Attachment claim, client opcode `0x0146`: one `u4` mail id (PacketDoc `client/0146.ksy`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailMailClaimRequest {
    /// Mail id.
    pub mail_id: i32,
}

impl DecodePacket for RetailMailClaimRequest {
    const OPCODE: u16 = 0x0146;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        Ok(Self {
            mail_id: reader.i32_le()?,
        })
    }
}

/// Attachment claim result, server opcode `0x0214`: one `u32` status.
///
/// # Provenance
///
/// SuperSS `pacote214` (`packet_func_sv.cpp:5734-5741`); statuses from `requestTakeItemFomMail`
/// (`GAME/channel.cpp:13960-14134`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailMailClaimResult {
    /// Zero on success.
    pub status: u32,
}

impl RetailMailClaimResult {
    /// The mail has no attachment to take.
    pub const NO_ITEMS: u32 = 1;
    /// The items could not be added to the inventory.
    pub const ADD_FAILED: u32 = 2;
    /// Any other failure.
    pub const FAILED: u32 = 0x0550_0100;
}

impl EncodePacket for RetailMailClaimResult {
    const OPCODE: u16 = 0x0214;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.status);
        Ok(())
    }
}

/// Mail delete, client opcode `0x0147`.
///
/// # Provenance
///
/// SuperSS `requestDeleteMail` (`GAME/channel.cpp:14148-14155`) and K4T
/// (`MailBoxCoreSystem.cs:78-91`): `u32` count, that many `i32` ids, then the `u32` page to
/// redisplay. PacketDoc's three words (`1`, id, `1`) are this with one id on page one
/// (`client/0147.ksy:21-31`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailMailDeleteRequest {
    /// Mails to delete.
    pub mail_ids: Vec<i32>,
    /// Page to show afterwards.
    pub page: i32,
}

impl DecodePacket for RetailMailDeleteRequest {
    const OPCODE: u16 = 0x0147;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let count = usize::try_from(reader.u32_le()?).unwrap_or(usize::MAX);
        if count > MAX_RETAIL_MAIL_DELETES {
            return Err(reader.invalid("delete names too many mails"));
        }
        let mut mail_ids = Vec::with_capacity(count);
        for _ in 0..count {
            mail_ids.push(reader.i32_le()?);
        }
        Ok(Self {
            mail_ids,
            page: reader.i32_le()?,
        })
    }
}

/// One item row in an inventory status update.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailItemStatusChange {
    /// Catalog type id.
    pub item_type_id: u32,
    /// Inventory id.
    pub inventory_slot: u32,
    /// Quantity before.
    pub quantity_before: u32,
    /// Quantity after.
    pub quantity_after: u32,
}

/// Inventory status update for several items, server opcode `0x0216`.
///
/// # Provenance
///
/// SuperSS `pacote216` (`packet_func_sv.cpp:5761-5802`): `i32` Unix time, `u32` count, then per
/// item `u8` type, `u32` type id, `u32` id, `u32` time flag, `u32` before, `u32` after, `u32`
/// quantity, 10 bytes, and for type 2 a UCC block (empty pstring, `i32`, `i32`, 5 bytes). This is
/// the multi-item form of [`crate::RetailLoginBonusItemGrant`], byte for byte per row. SuperSS
/// sends it for claimed mail attachments before `0x0214` (`GAME/channel.cpp:14100-14104`), as
/// PacketDoc's `client/0146.ksy` lists.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailItemStatusUpdate {
    /// UTC Unix time.
    pub unix_time: u32,
    /// Changed items.
    pub items: Vec<RetailItemStatusChange>,
}

impl EncodePacket for RetailItemStatusUpdate {
    const OPCODE: u16 = 0x0216;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.unix_time);
        writer.u32_le(u32::try_from(self.items.len()).unwrap_or(u32::MAX));
        for item in &self.items {
            writer.u8(0x02);
            writer.u32_le(item.item_type_id);
            writer.u32_le(item.inventory_slot);
            writer.u32_le(0);
            writer.u32_le(item.quantity_before);
            writer.u32_le(item.quantity_after);
            writer.u32_le(item.quantity_after.saturating_sub(item.quantity_before));
            writer.bytes(&[0; 25]);
        }
        Ok(())
    }
}
