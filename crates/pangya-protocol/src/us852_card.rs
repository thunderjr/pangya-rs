//! U.S. 852 Card Holic: the card inventory sent at login and card pack opening.
//!
//! Layouts come from PacketDoc first (`pangbox--packetdoc/src/packets/gameservice/`); where
//! PacketDoc leaves bytes unnamed, SuperSS-Dev's packed `CardInfo` and `CardEquipInfo`
//! (`Server Lib/Game Server/TYPE/pangya_game_st.h:1371-1412`) name them, and both agree byte for
//! byte with what K4T writes for the U.S. client (`Py_Game/Data/PlayerCardData.cs:41-53`).

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

fn check_encode_profile(profile: &CompatibilityProfile) -> Result<(), PacketEncodeError> {
    profile.require_us852().map_err(Into::into)
}

/// Most entries one `u16`-counted card list can carry.
pub const MAX_RETAIL_CARD_ENTRIES: usize = u16::MAX as usize;

/// One owned card stack.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCard {
    /// Inventory id of the stack.
    pub inventory_id: u32,
    /// Catalog id, from `Card.iff`.
    pub card_type_id: u32,
    /// Units held after the change being reported.
    pub quantity: u32,
}

impl RetailCard {
    /// The 58-byte `CardInfo` record: id, type id, `slot`/`efeito`/`efeito_qntd` (all zero for an
    /// owned stack), quantity, the two `SYSTEMTIME`s (zero), `type = 1`, `use_yn = 0`.
    fn encode_info(self, writer: &mut PacketWriter) {
        writer.u32_le(self.inventory_id);
        writer.u32_le(self.card_type_id);
        writer.bytes(&[0; 12]);
        writer.u32_le(self.quantity);
        writer.bytes(&[0; 32]);
        writer.u8(1);
        writer.u8(0);
    }
}

/// Card Holic inventory, server opcode `0x0138`.
///
/// # Provenance
///
/// PacketDoc `server/0138.ksy`: four zero bytes, `u16` count, then per card `u32` inventory id,
/// `u32` card id, 12 zero bytes, `u32` quantity, 32 zero bytes and `u16` 1. SuperSS `pacote138`
/// (`PACKET/packet_func_sv.cpp:5413-5428`) writes the same as a `u32` option and `CardInfo`
/// records. Both send it during login, after the lobby list (`GAME/login_task.cpp:164-171`,
/// K4T `Functions/LoginCoreSystem.cs:183-189`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailCardInventory {
    /// Every owned card stack.
    pub cards: Vec<RetailCard>,
}

impl EncodePacket for RetailCardInventory {
    const OPCODE: u16 = 0x0138;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        let count = u16::try_from(self.cards.len()).map_err(|_| PacketEncodeError::Limit {
            field: "card inventory",
            actual: self.cards.len(),
            maximum: MAX_RETAIL_CARD_ENTRIES,
        })?;
        writer.u32_le(0);
        writer.u16_le(count);
        for card in &self.cards {
            card.encode_info(writer);
        }
        Ok(())
    }
}

/// Empty marker between the card inventory and the equipped cards, server opcode `0x0136`.
///
/// # Provenance
///
/// SuperSS `pacote136` writes the opcode alone (`PACKET/packet_func_sv.cpp:5390-5395`); K4T sends
/// the same two bytes (`Functions/LoginCoreSystem.cs:185`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailCardMarker;

impl EncodePacket for RetailCardMarker {
    const OPCODE: u16 = 0x0136;

    fn encode(
        &self,
        _writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)
    }
}

/// Equipped and timed cards, server opcode `0x0137`.
///
/// Only the empty list is sent until card equipping lands: a `u16` count of zero. Each entry
/// would be SuperSS's 65-byte `CardEquipInfo` (`pangya_game_st.h:1388-1403`, `pacote137` at
/// `PACKET/packet_func_sv.cpp:5397-5411`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailEquippedCards;

impl EncodePacket for RetailEquippedCards {
    const OPCODE: u16 = 0x0137;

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

/// Open a card pack, client opcode `0x00CA`.
///
/// # Provenance
///
/// PacketDoc `client/00ca.ksy`: `u32` pack item id, then an id PacketDoc guesses is an inventory
/// id. SuperSS reads exactly that pair as type id and card inventory id
/// (`GAME/channel.cpp:12661-12662`), as does K4T (`Functions/CardCoreSystem.cs:273-283`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCardPackOpen {
    /// Catalog id of the pack.
    pub pack_type_id: u32,
    /// Inventory id of the pack stack.
    pub pack_inventory_id: u32,
}

impl DecodePacket for RetailCardPackOpen {
    const OPCODE: u16 = 0x00ca;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let pack_type_id = reader.u32_le()?;
        let pack_inventory_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("card pack open has trailing bytes"));
        }
        Ok(Self {
            pack_type_id,
            pack_inventory_id,
        })
    }
}

/// Card pack opening result, server opcode `0x0154`.
///
/// # Provenance
///
/// PacketDoc `server/0154.ksy` covers one card: four bytes, the pack's inventory and item ids,
/// 51 bytes, a card's two ids, 54 bytes. SuperSS fills those spans (`GAME/channel.cpp:12797-12820`):
/// `u32 0`, then one `CardInfo`-shaped record per entry — the pack first, then one per drawn card
/// — where the pack's record ends in a `u8` card count and each card's in `u32 1`; the 51 and 54
/// bytes are exactly that record tail. A failure is `u32 1` alone (`:12837-12843`), the one code
/// the comment there says the client accepts. K4T writes the same (`CardCoreSystem.cs:332-366`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetailCardPackOpened {
    /// The pack was opened.
    Opened {
        /// The pack stack after one was used; its quantity is the reference's constant 1.
        pack: RetailCard,
        /// Each drawn card's stack after the draw, in draw order.
        cards: Vec<RetailCard>,
    },
    /// Nothing changed.
    Failed,
}

impl EncodePacket for RetailCardPackOpened {
    const OPCODE: u16 = 0x0154;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match self {
            Self::Failed => writer.u32_le(1),
            Self::Opened { pack, cards } => {
                let count = u8::try_from(cards.len()).map_err(|_| PacketEncodeError::Limit {
                    field: "drawn cards",
                    actual: cards.len(),
                    maximum: usize::from(u8::MAX),
                })?;
                writer.u32_le(0);
                // SuperSS writes 1, not the remaining quantity, for the pack record.
                RetailCard {
                    quantity: 1,
                    ..*pack
                }
                .encode_info(writer);
                writer.u8(count);
                for card in cards {
                    card.encode_info(writer);
                    writer.u32_le(1);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceKind, decode_packet_payload};

    fn encode(packet: &impl EncodePacket) -> Vec<u8> {
        let mut writer = PacketWriter::default();
        packet
            .encode(&mut writer, &CompatibilityProfile::US_852)
            .expect("encode");
        writer.into_inner()
    }

    #[test]
    fn inventory_entries_are_packetdoc_sized_and_placed() {
        let body = encode(&RetailCardInventory {
            cards: vec![RetailCard {
                inventory_id: 9,
                card_type_id: 0x7c00_0001,
                quantity: 3,
            }],
        });
        assert_eq!(body.len(), 4 + 2 + 58);
        assert_eq!(&body[..6], &[0, 0, 0, 0, 1, 0]);
        assert_eq!(&body[6..10], &9_u32.to_le_bytes());
        assert_eq!(&body[10..14], &0x7c00_0001_u32.to_le_bytes());
        assert_eq!(&body[26..30], &3_u32.to_le_bytes());
        assert_eq!(&body[62..64], &[1, 0], "PacketDoc's trailing u16 1");
    }

    #[test]
    fn an_opened_pack_matches_packetdoc_for_one_card_and_extends_per_card() {
        let pack = RetailCard {
            inventory_id: 40,
            card_type_id: 0x7cc0_0000,
            quantity: 0,
        };
        let card = |id| RetailCard {
            inventory_id: id,
            card_type_id: 0x7c00_0000 + id,
            quantity: 2,
        };
        let one = encode(&RetailCardPackOpened::Opened {
            pack,
            cards: vec![card(5)],
        });
        // PacketDoc: 4, pack ids 8, 51, card ids 8, 54.
        assert_eq!(one.len(), 4 + 8 + 51 + 8 + 54);
        assert_eq!(&one[4..8], &40_u32.to_le_bytes());
        assert_eq!(&one[8..12], &0x7cc0_0000_u32.to_le_bytes());
        assert_eq!(one[4 + 58], 1, "card count after the pack record");
        assert_eq!(&one[63..67], &5_u32.to_le_bytes());
        assert_eq!(&one[67..71], &0x7c00_0005_u32.to_le_bytes());
        let three = encode(&RetailCardPackOpened::Opened {
            pack,
            cards: vec![card(5), card(6), card(7)],
        });
        assert_eq!(three.len(), 4 + 59 + 3 * 62);
        assert_eq!(encode(&RetailCardPackOpened::Failed), 1_u32.to_le_bytes());
    }

    #[test]
    fn open_requests_are_exactly_two_ids() {
        let mut payload = 0x7cc0_0000_u32.to_le_bytes().to_vec();
        payload.extend_from_slice(&12_u32.to_le_bytes());
        let request: RetailCardPackOpen =
            decode_packet_payload(&payload, &CompatibilityProfile::US_852, ServiceKind::Game)
                .expect("decode");
        assert_eq!(
            request,
            RetailCardPackOpen {
                pack_type_id: 0x7cc0_0000,
                pack_inventory_id: 12,
            }
        );
        payload.push(0);
        assert!(
            decode_packet_payload::<RetailCardPackOpen>(
                &payload,
                &CompatibilityProfile::US_852,
                ServiceKind::Game
            )
            .is_err()
        );
    }
}
