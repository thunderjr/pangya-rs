//! U.S. 852 Scratchy: the scratch-card machine.
//!
//! SuperSS-Dev never handles these client opcodes (`0x0070`/`0x0071`/`0x012A` appear only in its
//! server table, `Server Lib/Game Server/Game Server/game_server.cpp:533-534,622`), so behaviour
//! follows K4T, written for the U.S. client (`Py_Game/Functions/MiniGames/ScratchCardCoreSystem.cs`),
//! cross-checked with hsreina (`src/Server/Game/ScratchyCard/ScratchyCard.pas`). Layouts are
//! PacketDoc's (`src/packets/gameservice/{client,server}/`).

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

fn check_encode_profile(profile: &CompatibilityProfile) -> Result<(), PacketEncodeError> {
    profile.require_us852().map_err(Into::into)
}

fn decode_empty(
    reader: &mut PacketReader<'_>,
    profile: &CompatibilityProfile,
    what: &'static str,
) -> Result<(), PacketDecodeError> {
    profile
        .require_us852()
        .map_err(|error| reader.invalid(error.to_string()))?;
    if reader.remaining() != 0 {
        return Err(reader.invalid(what));
    }
    Ok(())
}

/// Open the Scratchy menu, client opcode `0x012A`. No body (PacketDoc `client/012a.ksy`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailScratchyOpen;

impl DecodePacket for RetailScratchyOpen {
    const OPCODE: u16 = 0x012a;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        decode_empty(reader, profile, "scratchy open has a body").map(|()| Self)
    }
}

/// Scratchy menu opened, server opcode `0x01EB`: five zero bytes in every PacketDoc example
/// (`server/01eb.ksy`), as K4T (`ScratchCardCoreSystem.cs:75-78`) and hsreina
/// (`ScratchyCard.pas:37`) send them. pangbox alone sends a status of 1 (`game/server/conn.go:874-878`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailScratchyOpened;

impl EncodePacket for RetailScratchyOpened {
    const OPCODE: u16 = 0x01eb;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(0);
        writer.u8(0);
        Ok(())
    }
}

/// Scratch one card, client opcode `0x0070`. No body (PacketDoc `client/0070.ksy`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailScratchyPlay;

impl DecodePacket for RetailScratchyPlay {
    const OPCODE: u16 = 0x0070;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        decode_empty(reader, profile, "scratchy play has a body").map(|()| Self)
    }
}

/// One prize revealed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailScratchyPrize {
    /// Catalog id.
    pub item_type_id: u32,
    /// Inventory row the prize landed in.
    pub inventory_id: u32,
    /// Units won.
    pub quantity: u32,
}

/// Scratchy result, server opcode `0x00DD` (PacketDoc `server/00dd.ksy`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetailScratchyPlayed {
    /// Status 0, the prize count, then per prize `{0, id, inventory id, quantity, 1}`
    /// (K4T `ScratchCardCoreSystem.cs:162-197`).
    Won(Vec<RetailScratchyPrize>),
    /// A refusal code alone (K4T `:149,185`).
    Failed(u32),
}

impl EncodePacket for RetailScratchyPlayed {
    const OPCODE: u16 = 0x00dd;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match self {
            Self::Won(prizes) => {
                let count = u32::try_from(prizes.len()).map_err(|_| PacketEncodeError::Limit {
                    field: "scratchy prizes",
                    actual: prizes.len(),
                    maximum: u32::MAX as usize,
                })?;
                writer.u32_le(0);
                writer.u32_le(count);
                for prize in prizes {
                    writer.u32_le(0);
                    writer.u32_le(prize.item_type_id);
                    writer.u32_le(prize.inventory_id);
                    writer.u32_le(prize.quantity);
                    // K4T writes a constant 1 here, commented "rare item?" (`:196`).
                    writer.u32_le(1);
                }
            }
            Self::Failed(status) => writer.u32_le(*status),
        }
        Ok(())
    }
}

/// Redeem a Scratchy serial, client opcode `0x0071`: a `u32` length then that many bytes
/// (K4T `ScratchCardCoreSystem.cs:83-91`; hsreina `ScratchyCard.pas:99-114`). PacketDoc has no
/// file for it. The serial is not kept: no reference grants anything for one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailScratchySerial;

/// Longest serial accepted; retail serials are 13 characters.
const MAX_SERIAL: usize = 64;

impl DecodePacket for RetailScratchySerial {
    const OPCODE: u16 = 0x0071;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let length = reader.u32_le()? as usize;
        if length > MAX_SERIAL || reader.remaining() != length {
            return Err(reader.invalid("scratchy serial length mismatch"));
        }
        let _serial = reader.unknown_tail();
        Ok(Self)
    }
}

/// Serial refused, server opcode `0x00DE`. K4T and hsreina answer every serial with code
/// 2500118, noting the original server did the same (K4T `:98-109`; hsreina `:121-123`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailScratchySerialRefused;

/// The code K4T and hsreina send for any serial.
pub const SCRATCHY_SERIAL_REFUSED: u32 = 2_500_118;

impl EncodePacket for RetailScratchySerialRefused {
    const OPCODE: u16 = 0x00de;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(SCRATCHY_SERIAL_REFUSED);
        Ok(())
    }
}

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
    fn a_win_lists_twenty_byte_prizes_after_status_and_count() {
        let body = encode(&RetailScratchyPlayed::Won(vec![RetailScratchyPrize {
            item_type_id: 0x1800_000b,
            inventory_id: 40,
            quantity: 1,
        }]));
        let mut expected = Vec::new();
        for word in [0_u32, 1, 0, 0x1800_000b, 40, 1, 1] {
            expected.extend_from_slice(&word.to_le_bytes());
        }
        assert_eq!(body, expected);
    }

    #[test]
    fn replies_with_fixed_bodies_match_the_references() {
        assert_eq!(encode(&RetailScratchyOpened), [0; 5]);
        assert_eq!(
            encode(&RetailScratchyPlayed::Failed(3_000_036)),
            [0xe4, 0xc6, 0x2d, 0x00]
        );
        assert_eq!(
            encode(&RetailScratchySerialRefused),
            [0x16, 0x26, 0x26, 0x00]
        );
    }

    #[test]
    fn a_serial_must_fill_its_stated_length() {
        let mut body = 13_u32.to_le_bytes().to_vec();
        body.extend_from_slice(b"ABCDEFGHIJKLM");
        assert!(decode::<RetailScratchySerial>(&body).is_ok());
        assert!(decode::<RetailScratchySerial>(&body[..10]).is_err());
        assert!(decode::<RetailScratchyPlay>(&[0]).is_err());
        assert!(decode::<RetailScratchyOpen>(&[]).is_ok());
    }
}
