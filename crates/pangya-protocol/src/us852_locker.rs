//! U.S. 852 locker (the Dolfini item and Pang storage): status, password lifecycle and Pang.
//!
//! SuperSS-Dev is the only reference that implements the whole locker (`Server Lib/Game Server/
//! GAME/channel.cpp:14227-14897`, dispatched at `Game Server/game_server.cpp:407-416`); K4T, written
//! for the U.S. client, reads every request the same way (`Py_Game/Functions/
//! DolfineLockerCoreSystem.cs`). Passwords are `u16`-length strings (PacketDoc `common/pstring.ksy`;
//! SuperSS `packet::readString`). Each reply's status is SuperSS's: `0` for success, otherwise the
//! low 16 bits of its channel error code or its raw fallback code.

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

/// Longest password the locker accepts (SuperSS rejects more than four bytes,
/// `channel.cpp:14243-14246`; it stores `char pass[7]`, `TYPE/pangya_game_st.h:1811`).
pub const LOCKER_PASSWORD_MAX: usize = 4;

/// Longest password string decoded; longer ones are protocol errors, shorter over-long ones
/// get SuperSS's "too long" status.
const DECODE_MAX: usize = 64;

fn check_encode_profile(profile: &CompatibilityProfile) -> Result<(), PacketEncodeError> {
    profile.require_us852().map_err(Into::into)
}

fn check_decode_profile(
    profile: &CompatibilityProfile,
    reader: &PacketReader<'_>,
) -> Result<(), PacketDecodeError> {
    profile
        .require_us852()
        .map_err(|error| reader.invalid(error.to_string()))
}

fn finish(reader: &PacketReader<'_>) -> Result<(), PacketDecodeError> {
    if reader.remaining() == 0 {
        Ok(())
    } else {
        Err(reader.invalid("trailing bytes"))
    }
}

/// A status-only reply.
macro_rules! status_reply {
    ($(#[$meta:meta])* $name:ident = $opcode:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct $name {
            /// `0` on success, otherwise a refusal code.
            pub status: u32,
        }

        impl EncodePacket for $name {
            const OPCODE: u16 = $opcode;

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
    };
}

/// An empty request.
macro_rules! empty_request {
    ($(#[$meta:meta])* $name:ident = $opcode:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
        pub struct $name;

        impl DecodePacket for $name {
            const OPCODE: u16 = $opcode;

            fn decode(
                reader: &mut PacketReader<'_>,
                profile: &CompatibilityProfile,
            ) -> Result<Self, PacketDecodeError> {
                check_decode_profile(profile, reader)?;
                finish(reader)?;
                Ok(Self)
            }
        }
    };
}

empty_request!(
    /// Locker status, client opcode `0x00D3`: no body (PacketDoc `client/00d3.ksy:16`). The client
    /// sends it when the locker is first opened and before every combination attempt.
    RetailLockerInventoryRequest = 0x00d3
);

/// Locker status, server opcode `0x0170`: `u32 0`, then `2` when no password is set (the client
/// offers to create one) or `76` when one is (the client asks for it) (SuperSS
/// `packet_func_sv.cpp:2727-2738`, `TYPE/pangya_game_st.h:1794-1802`; K4T
/// `DolfineLockerCoreSystem.cs:27-39`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailLockerInventoryResponse {
    /// Whether a password is set.
    pub has_password: bool,
}

impl EncodePacket for RetailLockerInventoryResponse {
    const OPCODE: u16 = 0x0170;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(0);
        writer.u32_le(if self.has_password { 76 } else { 2 });
        Ok(())
    }
}

/// Create the locker password, client opcode `0x00D0`: one string (SuperSS `channel.cpp:14234`;
/// K4T `:49`). PacketDoc has no file for it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailLockerPasswordCreate {
    /// The new password, as sent.
    pub password: Vec<u8>,
}

impl DecodePacket for RetailLockerPasswordCreate {
    const OPCODE: u16 = 0x00d0;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let password = reader.pstring(DECODE_MAX)?.to_vec();
        finish(reader)?;
        Ok(Self { password })
    }
}

status_reply!(
    /// Password created, server opcode `0x0176` (SuperSS `channel.cpp:14256-14270`).
    RetailLockerPasswordCreated = 0x0176
);

/// Unlock the locker, client opcode `0x00CC`: the combination as one string (PacketDoc
/// `client/00cc.ksy:21-24`; SuperSS `channel.cpp:14284`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailLockerCombinationAttempt {
    /// The combination, as sent.
    pub password: Vec<u8>,
}

impl DecodePacket for RetailLockerCombinationAttempt {
    const OPCODE: u16 = 0x00cc;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let password = reader.pstring(DECODE_MAX)?.to_vec();
        finish(reader)?;
        Ok(Self { password })
    }
}

status_reply!(
    /// Combination result, server opcode `0x016C`: `0` correct, `0x75` wrong (PacketDoc
    /// `server/016c.ksy:17-25`; SuperSS `channel.cpp:14298-14312`).
    RetailLockerCombinationResponse = 0x016c
);

/// Change the password, client opcode `0x00D1`: the old then the new password (SuperSS
/// `channel.cpp:14333-14334`; K4T `:80-81`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailLockerPasswordChange {
    /// The current password, as sent.
    pub old_password: Vec<u8>,
    /// The new password, as sent.
    pub new_password: Vec<u8>,
}

impl DecodePacket for RetailLockerPasswordChange {
    const OPCODE: u16 = 0x00d1;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let old_password = reader.pstring(DECODE_MAX)?.to_vec();
        let new_password = reader.pstring(DECODE_MAX)?.to_vec();
        finish(reader)?;
        Ok(Self {
            old_password,
            new_password,
        })
    }
}

status_reply!(
    /// Password changed, server opcode `0x0174`: `0`, or `1` for a wrong old password (SuperSS
    /// `channel.cpp:14348-14360`).
    RetailLockerPasswordChanged = 0x0174
);

/// Change the entry mode, client opcode `0x00D2`: `u8` mode then the password (SuperSS
/// `channel.cpp:14390-14391`; no other reference handles it).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailLockerEntryMode {
    /// Whether the locker asks for the password on every opening (SuperSS
    /// `TYPE/pangya_game_st.h:1813`).
    pub mode: u8,
    /// The password, as sent.
    pub password: Vec<u8>,
}

impl DecodePacket for RetailLockerEntryMode {
    const OPCODE: u16 = 0x00d2;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let mode = reader.u8()?;
        let password = reader.pstring(DECODE_MAX)?.to_vec();
        finish(reader)?;
        Ok(Self { mode, password })
    }
}

status_reply!(
    /// Entry mode changed, server opcode `0x0173`: `0`, or `1` for a wrong password (SuperSS
    /// `channel.cpp:14405-14418`).
    RetailLockerEntryModeResult = 0x0173
);

/// One page of stored items, client opcode `0x00CD`: `u32` option, `u16` page (PacketDoc
/// `client/00cd.ksy:21-26`; SuperSS `channel.cpp:14447-14448`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailLockerPageRequest {
    /// Unknown; SuperSS reads and ignores it.
    pub option: u32,
    /// One-based page.
    pub page: u16,
}

impl DecodePacket for RetailLockerPageRequest {
    const OPCODE: u16 = 0x00cd;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let option = reader.u32_le()?;
        let page = reader.u16_le()?;
        finish(reader)?;
        Ok(Self { option, page })
    }
}

/// Width of SuperSS's `TradeItem` (`TYPE/pangya_game_st.h:1316-1341`, packed).
pub const LOCKER_TRADE_ITEM_BYTES: usize = 168;
/// Width of SuperSS's `DolfiniLockerItem`: a `u64` locker index then a `TradeItem`
/// (`pangya_game_st.h:1344-1348`; PacketDoc `server/016d.ksy`, 176 bytes).
pub const LOCKER_ITEM_BYTES: usize = 8 + LOCKER_TRADE_ITEM_BYTES;
/// Most items one deposit or withdrawal request may carry.
pub const LOCKER_MAX_ITEMS_PER_MOVE: usize = 64;

/// The part of a `TradeItem` this server fills: catalog id, inventory id and quantity, then
/// 156 zero bytes (upgrade cost, stats, design and card fields, which locker parts never carry
/// here).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailLockerTradeItem {
    /// Catalog id.
    pub item_type_id: u32,
    /// Inventory id.
    pub inventory_id: u32,
    /// Units.
    pub quantity: u32,
}

impl RetailLockerTradeItem {
    fn encode_body(self, writer: &mut PacketWriter) {
        writer.u32_le(self.item_type_id);
        writer.u32_le(self.inventory_id);
        writer.u32_le(self.quantity);
        writer.bytes(&[0; LOCKER_TRADE_ITEM_BYTES - 12]);
    }

    fn decode_body(reader: &mut PacketReader<'_>) -> Result<Self, PacketDecodeError> {
        let item = Self {
            item_type_id: reader.u32_le()?,
            inventory_id: reader.u32_le()?,
            quantity: reader.u32_le()?,
        };
        reader.array::<{ LOCKER_TRADE_ITEM_BYTES - 12 }>()?;
        Ok(item)
    }
}

/// One stored item as the client sees it: the locker index then the trade item.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailLockerItem {
    /// Locker row.
    pub index: u64,
    /// The item.
    pub item: RetailLockerTradeItem,
}

impl RetailLockerItem {
    fn encode_body(self, writer: &mut PacketWriter) {
        writer.u64_le(self.index);
        self.item.encode_body(writer);
    }

    fn decode_list(reader: &mut PacketReader<'_>) -> Result<Vec<Self>, PacketDecodeError> {
        let count = usize::from(reader.u8()?);
        if count == 0 || count > LOCKER_MAX_ITEMS_PER_MOVE {
            return Err(reader.invalid("locker item count out of range"));
        }
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let index = reader.u64_le()?;
            items.push(Self {
                index,
                item: RetailLockerTradeItem::decode_body(reader)?,
            });
        }
        finish(reader)?;
        Ok(items)
    }
}

/// A page of stored items, server opcode `0x016D`: `u16` total pages, `u16` current page (`0`
/// when the locker is empty), `u8` count, then the items (SuperSS `channel.cpp:14472-14491`;
/// PacketDoc `server/016d.ksy`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetailLockerPage {
    /// Pages the locker holds.
    pub total_pages: u16,
    /// This page, one-based; `0` when the locker is empty.
    pub page: u16,
    /// Up to twenty items.
    pub items: Vec<RetailLockerItem>,
}

impl EncodePacket for RetailLockerPage {
    const OPCODE: u16 = 0x016d;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        let count = u8::try_from(self.items.len()).map_err(|_| PacketEncodeError::Limit {
            field: "locker page items",
            actual: self.items.len(),
            maximum: u8::MAX as usize,
        })?;
        writer.u16_le(self.total_pages);
        writer.u16_le(self.page);
        writer.u8(count);
        for item in &self.items {
            item.encode_body(writer);
        }
        Ok(())
    }
}

/// Store items, client opcode `0x00CE`: `u8` count then that many 176-byte items (SuperSS
/// `channel.cpp:14612-14615`; PacketDoc `client/00ce.ksy:23-36`). The server reads the inventory
/// id of each.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailLockerDeposit {
    /// Items to store.
    pub items: Vec<RetailLockerItem>,
}

impl DecodePacket for RetailLockerDeposit {
    const OPCODE: u16 = 0x00ce;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        Ok(Self {
            items: RetailLockerItem::decode_list(reader)?,
        })
    }
}

/// Take items out, client opcode `0x00CF`, laid out as `0x00CE` (SuperSS `channel.cpp:14784-14788`;
/// PacketDoc `client/00cf.ksy:22-39`). The server reads the locker index of each.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailLockerWithdraw {
    /// Items to take out.
    pub items: Vec<RetailLockerItem>,
}

impl DecodePacket for RetailLockerWithdraw {
    const OPCODE: u16 = 0x00cf;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        Ok(Self {
            items: RetailLockerItem::decode_list(reader)?,
        })
    }
}

/// Deposit accepted, server opcode `0x0139`: `u16 0` (SuperSS `channel.cpp:14719-14723`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailLockerDepositAccepted;

impl EncodePacket for RetailLockerDepositAccepted {
    const OPCODE: u16 = 0x0139;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u16_le(0);
        Ok(())
    }
}

/// Inventory change after a locker move, server opcode `0x00EC` (PacketDoc `server/00ec.ksy`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetailLockerInventoryChange {
    /// Items left the inventory: `u32 count, u8 1, u64 0, u32 0`, then each trade item (SuperSS
    /// `channel.cpp:14725-14738`).
    Stored(Vec<RetailLockerTradeItem>),
    /// Items came back: `u32 count, u8 0, u64 wallet Pang, u32 0`, then each trade item, `u8 3`
    /// and its 196-byte inventory row (SuperSS `channel.cpp:14844-14863`).
    Returned {
        /// Wallet Pang.
        pang: u64,
        /// Each item and its encoded `0x0073` inventory row.
        items: Vec<(RetailLockerTradeItem, crate::RetailInventoryItem)>,
    },
}

impl EncodePacket for RetailLockerInventoryChange {
    const OPCODE: u16 = 0x00ec;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        let count = match self {
            Self::Stored(items) => items.len(),
            Self::Returned { items, .. } => items.len(),
        };
        let count = u32::try_from(count).map_err(|_| PacketEncodeError::Limit {
            field: "locker moved items",
            actual: count,
            maximum: u32::MAX as usize,
        })?;
        writer.u32_le(count);
        match self {
            Self::Stored(items) => {
                writer.u8(1);
                writer.u64_le(0);
                writer.u32_le(0);
                for item in items {
                    item.encode_body(writer);
                }
            }
            Self::Returned { pang, items } => {
                writer.u8(0);
                writer.u64_le(*pang);
                writer.u32_le(0);
                for (item, row) in items {
                    item.encode_body(writer);
                    writer.u8(3);
                    row.encode_body(writer);
                }
            }
        }
        Ok(())
    }
}

/// One item stored, server opcode `0x016E`: `u32 0, u64 0` (SuperSS deliberately sends no index)
/// then the trade item; or a refusal code alone (SuperSS `channel.cpp:14740-14763`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailLockerDeposited {
    /// Stored.
    Stored(RetailLockerTradeItem),
    /// Refused.
    Failed(u32),
}

impl EncodePacket for RetailLockerDeposited {
    const OPCODE: u16 = 0x016e;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match *self {
            Self::Stored(item) => {
                writer.u32_le(0);
                writer.u64_le(0);
                item.encode_body(writer);
            }
            Self::Failed(status) => writer.u32_le(status),
        }
        Ok(())
    }
}

/// One item taken out, server opcode `0x016F`: `u32 0` then the stored item; or a refusal code
/// alone (SuperSS `channel.cpp:14865-14889`; PacketDoc `server/016f.ksy`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailLockerWithdrawn {
    /// Taken out.
    Taken(RetailLockerItem),
    /// Refused.
    Failed(u32),
}

impl EncodePacket for RetailLockerWithdrawn {
    const OPCODE: u16 = 0x016f;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match *self {
            Self::Taken(item) => {
                writer.u32_le(0);
                item.encode_body(writer);
            }
            Self::Failed(status) => writer.u32_le(status),
        }
        Ok(())
    }
}

empty_request!(
    /// Stored Pang, client opcode `0x00D5`: no body (PacketDoc `client/00d5.ksy:15`).
    RetailLockerPangRequest = 0x00d5
);

/// Stored Pang, server opcode `0x0172`: `u64` (SuperSS `channel.cpp:14503-14512`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailLockerPang {
    /// Pang in the locker.
    pub pang: u64,
}

impl EncodePacket for RetailLockerPang {
    const OPCODE: u16 = 0x0172;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u64_le(self.pang);
        Ok(())
    }
}

/// Move Pang in or out, client opcode `0x00D4`: `u8` direction (`1` deposit, `0` withdraw) then
/// `u64` amount (SuperSS `channel.cpp:14531-14532`; PacketDoc `client/00d4.ksy:24-39`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailLockerPangMove {
    /// `1` deposit, `0` withdraw; anything else is refused.
    pub direction: u8,
    /// Pang moved.
    pub amount: u64,
}

impl DecodePacket for RetailLockerPangMove {
    const OPCODE: u16 = 0x00d4;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let direction = reader.u8()?;
        let amount = reader.u64_le()?;
        finish(reader)?;
        Ok(Self { direction, amount })
    }
}

status_reply!(
    /// Pang moved, server opcode `0x0171`; on success SuperSS follows it with `0x00C8` and
    /// `0x0172` (`channel.cpp:14568-14590`).
    RetailLockerPangMoved = 0x0171
);

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(packet: &impl EncodePacket) -> Vec<u8> {
        let mut writer = PacketWriter::default();
        packet
            .encode(&mut writer, &CompatibilityProfile::US_852)
            .expect("encode");
        writer.into_inner()
    }

    fn decode<T: DecodePacket>(body: &[u8]) -> Result<T, PacketDecodeError> {
        T::decode(
            &mut PacketReader::new(
                body,
                crate::Direction::ClientToServer,
                crate::ServiceKind::Game,
                Some(T::OPCODE),
            ),
            &CompatibilityProfile::US_852,
        )
    }

    #[test]
    fn status_tells_whether_a_password_is_set() {
        let status = |has_password| encode(&RetailLockerInventoryResponse { has_password });
        assert_eq!(status(false), [0, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(status(true), [0, 0, 0, 0, 76, 0, 0, 0]);
    }

    #[test]
    fn passwords_are_length_prefixed_strings() {
        assert_eq!(
            decode::<RetailLockerCombinationAttempt>(&[4, 0, b'1', b'2', b'3', b'4'])
                .expect("attempt")
                .password,
            b"1234"
        );
        let change =
            decode::<RetailLockerPasswordChange>(&[1, 0, b'a', 2, 0, b'b', b'c']).expect("change");
        assert_eq!(
            (change.old_password, change.new_password),
            (b"a".to_vec(), b"bc".to_vec())
        );
        let mode = decode::<RetailLockerEntryMode>(&[1, 1, 0, b'z']).expect("mode");
        assert_eq!((mode.mode, mode.password), (1, b"z".to_vec()));
        assert!(decode::<RetailLockerPasswordCreate>(&[3, 0, b'1']).is_err());
    }

    #[test]
    fn pang_moves_carry_a_direction_and_an_amount() {
        let mut body = vec![1];
        body.extend_from_slice(&500_u64.to_le_bytes());
        assert_eq!(
            decode::<RetailLockerPangMove>(&body).expect("move"),
            RetailLockerPangMove {
                direction: 1,
                amount: 500
            }
        );
        assert_eq!(encode(&RetailLockerPang { pang: 7 }), 7_u64.to_le_bytes());
        assert_eq!(
            encode(&RetailLockerPangMoved { status: 0xd340 }),
            [0x40, 0xd3, 0, 0]
        );
        assert_eq!(encode(&RetailLockerPage::default()), [0; 5]);
        let mut page = 0_u32.to_le_bytes().to_vec();
        page.extend_from_slice(&1_u16.to_le_bytes());
        assert_eq!(
            decode::<RetailLockerPageRequest>(&page).expect("page").page,
            1
        );
    }

    #[test]
    fn locker_items_are_176_bytes_and_moves_carry_a_count() {
        let item = RetailLockerItem {
            index: 7,
            item: RetailLockerTradeItem {
                item_type_id: 0x0800_0001,
                inventory_id: 42,
                quantity: 1,
            },
        };
        let page = encode(&RetailLockerPage {
            total_pages: 1,
            page: 1,
            items: vec![item],
        });
        assert_eq!(page.len(), 5 + LOCKER_ITEM_BYTES);
        assert_eq!(&page[5..13], &7_u64.to_le_bytes());
        assert_eq!(&page[17..21], &42_u32.to_le_bytes());
        let mut body = vec![1_u8];
        body.extend_from_slice(&page[5..]);
        assert_eq!(
            decode::<RetailLockerDeposit>(&body).expect("deposit").items,
            vec![item]
        );
        assert_eq!(
            decode::<RetailLockerWithdraw>(&body)
                .expect("withdraw")
                .items,
            vec![item]
        );
        assert!(decode::<RetailLockerDeposit>(&[0]).is_err(), "no items");
        assert!(
            decode::<RetailLockerDeposit>(&body[..100]).is_err(),
            "truncated"
        );
        let stored = encode(&RetailLockerInventoryChange::Stored(vec![item.item]));
        assert_eq!(stored.len(), 17 + LOCKER_TRADE_ITEM_BYTES);
        assert_eq!(stored[4], 1);
        let deposited = encode(&RetailLockerDeposited::Stored(item.item));
        assert_eq!(deposited.len(), 12 + LOCKER_TRADE_ITEM_BYTES);
        assert_eq!(
            encode(&RetailLockerWithdrawn::Taken(item)).len(),
            4 + LOCKER_ITEM_BYTES
        );
        assert_eq!(encode(&RetailLockerDepositAccepted), [0, 0]);
    }
}
