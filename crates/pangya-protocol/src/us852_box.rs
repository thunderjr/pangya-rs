//! U.S. 852 box opening (lucky pouches, the Spinning Cube, event boxes).
//!
//! The client sends `0x00EF` with the box's catalog id; the answer is SuperSS-Dev's
//! (`Server Lib/Game Server/GAME/channel.cpp:11671-12203`): `0x00A7` with the spent box (and key),
//! `0x00AA` with the balances and any item the opening adds, then `0x019D` naming the prize, which
//! goes to the mailbox. PacketDoc documents the same frames
//! (`src/packets/gameservice/client/00ef.ksy`, `server/00a7.ksy`, `server/019d.ksy`).

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter, RetailInventorySlotAssign,
};

fn check_encode_profile(profile: &CompatibilityProfile) -> Result<(), PacketEncodeError> {
    profile.require_us852().map_err(Into::into)
}

/// Open a box, client opcode `0x00EF`: the box's catalog id (PacketDoc `client/00ef.ksy`;
/// SuperSS `channel.cpp:11681`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailBoxOpen {
    /// The box's catalog id.
    pub box_type_id: u32,
}

impl DecodePacket for RetailBoxOpen {
    const OPCODE: u16 = 0x00ef;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let box_type_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("box open has trailing bytes"));
        }
        Ok(Self { box_type_id })
    }
}

/// One stack an opening spent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailBoxSpent {
    /// Catalog id.
    pub item_type_id: u32,
    /// Inventory row.
    pub inventory_id: u32,
    /// Units left.
    pub quantity_after: u16,
}

/// Stacks spent, server opcode `0x00A7`: `u8` count then `{u32 id, i32 inventory id, u16 left}`
/// (PacketDoc `server/00a7.ksy`; SuperSS `channel.cpp:11872-11882`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailBoxSpentItems {
    /// The box, then its key when one was spent.
    pub items: Vec<RetailBoxSpent>,
}

impl EncodePacket for RetailBoxSpentItems {
    const OPCODE: u16 = 0x00a7;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        let count = u8::try_from(self.items.len()).map_err(|_| PacketEncodeError::Limit {
            field: "box spent items",
            actual: self.items.len(),
            maximum: u8::MAX as usize,
        })?;
        writer.u8(count);
        for item in &self.items {
            writer.u32_le(item.item_type_id);
            writer.u32_le(item.inventory_id);
            writer.u16_le(item.quantity_after);
        }
        Ok(())
    }
}

/// `0x00AA` after an opening: the balances, with the items the opening added when there are any
/// (the Papel Box's keys). SuperSS sends it with a count of zero for every other box
/// (`channel.cpp:11885-11892`) and PacketDoc calls it sent "even if unnecessary".
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailBoxBalances(pub RetailInventorySlotAssign);

impl EncodePacket for RetailBoxBalances {
    const OPCODE: u16 = 0x00aa;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        if !self.0.items.is_empty() {
            return self.0.encode(writer, profile);
        }
        check_encode_profile(profile)?;
        writer.u16_le(0);
        writer.u64_le(self.0.pang);
        writer.u64_le(self.0.cookie);
        Ok(())
    }
}

/// Box opening result, server opcode `0x019D` (PacketDoc `server/019d.ksy`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailBoxOpened {
    /// Status 0, the box, the prize and its quantity (SuperSS `channel.cpp:11895-11903`).
    Opened {
        /// The box's catalog id.
        box_type_id: u32,
        /// The prize's catalog id.
        prize_type_id: u32,
        /// Units of the prize.
        quantity: u32,
    },
    /// A refusal code alone (SuperSS `channel.cpp:12192-12200`).
    Failed(u32),
}

impl EncodePacket for RetailBoxOpened {
    const OPCODE: u16 = 0x019d;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match *self {
            Self::Opened {
                box_type_id,
                prize_type_id,
                quantity,
            } => {
                writer.u32_le(0);
                writer.u32_le(box_type_id);
                writer.u32_le(prize_type_id);
                writer.u32_le(quantity);
            }
            Self::Failed(status) => writer.u32_le(status),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RetailSlotAssignItem;

    fn encode(packet: &impl EncodePacket) -> Vec<u8> {
        let mut writer = PacketWriter::default();
        packet
            .encode(&mut writer, &CompatibilityProfile::US_852)
            .expect("encode");
        writer.into_inner()
    }

    #[test]
    fn spent_items_are_ten_bytes_after_a_one_byte_count() {
        let body = encode(&RetailBoxSpentItems {
            items: vec![RetailBoxSpent {
                item_type_id: 0x1a00_015b,
                inventory_id: 7,
                quantity_after: 2,
            }],
        });
        assert_eq!(body, [1, 0x5b, 0x01, 0, 0x1a, 7, 0, 0, 0, 2, 0]);
    }

    #[test]
    fn balances_alone_carry_a_zero_count() {
        let assign = RetailInventorySlotAssign {
            items: Vec::new(),
            pang: 5,
            cookie: 6,
        };
        let body = encode(&RetailBoxBalances(assign.clone()));
        assert_eq!(body.len(), 2 + 16);
        assert_eq!(&body[..2], &[0, 0]);
        let with_keys = RetailInventorySlotAssign {
            items: vec![RetailSlotAssignItem {
                item_type_id: 0x1a00_015c,
                inventory_slot: 9,
                quantity_after: 30,
                rental_days: 0,
                time_flag: 0,
                ends_at: None,
            }],
            ..assign
        };
        assert_eq!(
            encode(&RetailBoxBalances(with_keys.clone())),
            encode(&with_keys)
        );
    }

    #[test]
    fn the_result_names_box_prize_and_quantity_or_a_code() {
        let body = encode(&RetailBoxOpened::Opened {
            box_type_id: 1,
            prize_type_id: 2,
            quantity: 3,
        });
        assert_eq!(body, [0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0]);
        assert_eq!(encode(&RetailBoxOpened::Failed(0x0102)), [2, 1, 0, 0]);
    }
}
