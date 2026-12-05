//! Reference-derived U.S. 852 character stat ("character mastery screen") packets.
//!
//! Layouts are PacketDoc's (`gameservice/client/0187.ksy`-`018a.ksy`,
//! `gameservice/server/026e.ksy`-`0271.ksy`, `0216.ksy`); the status codes and the order the
//! responses are sent in are SuperSS-Dev's (`Game Server/GAME/channel.cpp:7261-7700`).
//!
//! PacketDoc and SuperSS-Dev disagree inside the request's character block: PacketDoc places
//! eight unknown bytes between the part catalog ids and the part inventory ids, SuperSS-Dev's
//! `CharacterInfo` (`Projeto IOCP/TYPE/pangya_st.h:389-415`) places none. Both agree on the
//! total width and on everything this server reads — the stat selector, the character catalog
//! id and the character inventory id — so the block's remainder is taken as opaque.

use crate::{
    CHARACTER_BLOCK_BYTES, CHARACTER_STATS, CompatibilityProfile, DecodePacket, EncodePacket,
    PacketDecodeError, PacketEncodeError, PacketReader, PacketWriter,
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

/// Exact wire width of a `0x0188`/`0x0189` request body: the stat selector then one character
/// block.
pub const RETAIL_CHARACTER_STAT_REQUEST_BYTES: usize = 4 + CHARACTER_BLOCK_BYTES;

/// SuperSS-Dev's success status, written first by every response in this family.
pub const RETAIL_CHARACTER_STAT_OK: u32 = 0;

/// SuperSS-Dev `0x0188` refusal codes (`channel.cpp:7261-7420`).
pub mod upgrade_status {
    /// Unclassified failure, including a Pang balance that cannot cover the cost
    /// (`PlayerInfo::consomePang` throws outside the channel error space, `channel.cpp:7419`).
    pub const FAILED: u32 = 0x0520_0500;
    /// The character is not owned, or its catalog id does not match (`channel.cpp:7280`).
    pub const NOT_OWNED: u32 = 0x0520_0501;
    /// The stat selector is past curve (`channel.cpp:7303`).
    pub const INVALID_STAT: u32 = 0x0520_0502;
    /// Every slot the worn parts open for this stat is already used (`channel.cpp:7340`).
    pub const NO_SLOT: u32 = 0x0520_0503;
    /// No `Enchant.iff` row prices the next level (`channel.cpp:7349`).
    pub const NO_ENCHANT: u32 = 0x0520_0504;
}

/// SuperSS-Dev `0x0189` refusal codes (`channel.cpp:7424-7520`).
pub mod downgrade_status {
    /// Unclassified failure (`channel.cpp:7520`).
    pub const FAILED: u32 = 0x0520_0550;
    /// The character is not owned, or its catalog id does not match (`channel.cpp:7443`).
    pub const NOT_OWNED: u32 = 0x0520_0551;
    /// The stat selector is past curve (`channel.cpp:7455`).
    pub const INVALID_STAT: u32 = 0x0520_0552;
    /// The stat is already at level zero (`channel.cpp:7459`).
    pub const AT_ZERO: u32 = 0x0520_0553;
}

/// SuperSS-Dev `0x0187` refusal: the server holds no `CharacterMastery.iff` row for the
/// character (`channel.cpp:7553`). The U.S. 851 client ships no such table.
pub const RETAIL_MASTERY_EXPAND_NO_TABLE: u32 = 0x0520_0652;

/// SuperSS-Dev's generic `0x0187` refusal (`channel.cpp:7693`).
pub const RETAIL_MASTERY_EXPAND_FAILED: u32 = 0x0520_0650;

/// SuperSS-Dev's generic `0x018A` refusal (`channel.cpp:7930`).
pub const RETAIL_MASTERY_CARD_FAILED: u32 = 0x0520_0750;

/// Which way a `0x0188`/`0x0189` request moves a stat.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailCharacterStatAction {
    /// Client `0x0188`, answered by `0x026F`.
    Upgrade,
    /// Client `0x0189`, answered by `0x0270`.
    Downgrade,
}

/// Client character stat change, opcodes `0x0188` (upgrade) and `0x0189` (downgrade).
///
/// Both opcodes carry the same body: a `u32` stat selector, then the client's copy of the whole
/// character block. Only the selector and the block's catalog and inventory ids are read; the
/// stat levels the client echoes are its own view and never trusted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCharacterStatRequest {
    /// Raw stat selector, `0` power through `4` curve; validated by the caller.
    pub stat: u32,
    /// Character catalog id.
    pub character_iff_id: u32,
    /// Character inventory id.
    pub character_uid: u32,
}

impl RetailCharacterStatRequest {
    fn decode_body(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let stat = reader.u32_le()?;
        let character_iff_id = reader.u32_le()?;
        let character_uid = reader.u32_le()?;
        let _opaque_block_rest = reader.array::<{ CHARACTER_BLOCK_BYTES - 8 }>()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("character stat request has trailing bytes"));
        }
        Ok(Self {
            stat,
            character_iff_id,
            character_uid,
        })
    }

    fn encode_body(&self, writer: &mut PacketWriter) {
        writer.u32_le(self.stat);
        writer.u32_le(self.character_iff_id);
        writer.u32_le(self.character_uid);
        writer.bytes(&[0; CHARACTER_BLOCK_BYTES - 8]);
    }
}

/// Client `0x0188` request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCharacterStatUpgrade(pub RetailCharacterStatRequest);

impl DecodePacket for RetailCharacterStatUpgrade {
    const OPCODE: u16 = 0x0188;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        RetailCharacterStatRequest::decode_body(reader, profile).map(Self)
    }
}

impl EncodePacket for RetailCharacterStatUpgrade {
    const OPCODE: u16 = 0x0188;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        self.0.encode_body(writer);
        Ok(())
    }
}

/// Client `0x0189` request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCharacterStatDowngrade(pub RetailCharacterStatRequest);

impl DecodePacket for RetailCharacterStatDowngrade {
    const OPCODE: u16 = 0x0189;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        RetailCharacterStatRequest::decode_body(reader, profile).map(Self)
    }
}

impl EncodePacket for RetailCharacterStatDowngrade {
    const OPCODE: u16 = 0x0189;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        self.0.encode_body(writer);
        Ok(())
    }
}

/// Stat change result, server opcodes `0x026F` (upgrade) and `0x0270` (downgrade).
///
/// PacketDoc's fixed eight-byte body: a status then the stat selector. SuperSS-Dev writes only
/// the status on refusal (`channel.cpp:7417-7419`); this server always writes the documented
/// width and echoes the selector, so a reader of the documented layout never runs short.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCharacterStatResult {
    /// Which request this answers, selecting the opcode.
    pub action: RetailCharacterStatAction,
    /// [`RETAIL_CHARACTER_STAT_OK`] or a refusal code.
    pub status: u32,
    /// Stat selector echoed from the request.
    pub stat: u32,
}

impl RetailCharacterStatResult {
    /// Server opcode for this result.
    #[must_use]
    pub const fn opcode(&self) -> u16 {
        match self.action {
            RetailCharacterStatAction::Upgrade => 0x026f,
            RetailCharacterStatAction::Downgrade => 0x0270,
        }
    }

    /// Encodes the body; the opcode comes from [`Self::opcode`].
    ///
    /// # Errors
    /// Rejects a non-U.S. 852 profile.
    pub fn encode_body(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.status);
        writer.u32_le(self.stat);
        Ok(())
    }
}

/// Character stat status update, server opcode `0x0216` with one `0xC9` change.
///
/// SuperSS-Dev writes it before the `0x026F`/`0x0270` acknowledgement (`channel.cpp:7380-7400`,
/// `7484-7500`): time, a count of one, then type `0xC9`, character catalog id, character
/// inventory id, four zero `u32` (flag time and the three quantities), the five stat levels as
/// `u16`, and fifteen zero bytes. PacketDoc's `status_change_c9_character_mastery` is the same
/// 49-byte entry with the four zero `u32` left unknown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCharacterStatusUpdate {
    /// UTC Unix time truncated to the wire's four-byte field.
    pub status_date_unix_time: u32,
    /// Character catalog id.
    pub character_iff_id: u32,
    /// Character inventory id.
    pub character_uid: u32,
    /// Every stat level after the change.
    pub stats: [u8; CHARACTER_STATS],
}

impl EncodePacket for RetailCharacterStatusUpdate {
    const OPCODE: u16 = 0x0216;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.status_date_unix_time);
        writer.u32_le(1);
        writer.u8(0xc9);
        writer.u32_le(self.character_iff_id);
        writer.u32_le(self.character_uid);
        writer.bytes(&[0; 16]);
        for stat in self.stats {
            writer.u16_le(u16::from(stat));
        }
        writer.bytes(&[0; 15]);
        Ok(())
    }
}

/// Client mastery slot unlock, opcode `0x0187`: character catalog id and inventory id.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCharacterMasteryExpand {
    /// Character catalog id.
    pub character_iff_id: u32,
    /// Character inventory id.
    pub character_uid: u32,
}

impl DecodePacket for RetailCharacterMasteryExpand {
    const OPCODE: u16 = 0x0187;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let character_iff_id = reader.u32_le()?;
        let character_uid = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("mastery expand request has trailing bytes"));
        }
        Ok(Self {
            character_iff_id,
            character_uid,
        })
    }
}

impl EncodePacket for RetailCharacterMasteryExpand {
    const OPCODE: u16 = 0x0187;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.character_iff_id);
        writer.u32_le(self.character_uid);
        Ok(())
    }
}

/// Mastery slot unlock result, server opcode `0x026E`: one status `u32`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCharacterMasteryExpandResult {
    /// [`RETAIL_CHARACTER_STAT_OK`] or a refusal code.
    pub status: u32,
}

impl EncodePacket for RetailCharacterMasteryExpandResult {
    const OPCODE: u16 = 0x026e;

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

/// Client mastery-screen card apply, opcode `0x018A`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCharacterMasteryCardApply {
    /// Character catalog id.
    pub character_iff_id: u32,
    /// Character inventory id.
    pub character_uid: u32,
    /// Card catalog id.
    pub card_iff_id: u32,
    /// PacketDoc: "Unconfirmed. Cardholic inventory slot for card."
    pub card_uid: u32,
    /// Card slot in the mastery screen.
    pub card_slot: u32,
}

impl DecodePacket for RetailCharacterMasteryCardApply {
    const OPCODE: u16 = 0x018a;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let value = Self {
            character_iff_id: reader.u32_le()?,
            character_uid: reader.u32_le()?,
            card_iff_id: reader.u32_le()?,
            card_uid: reader.u32_le()?,
            card_slot: reader.u32_le()?,
        };
        if reader.remaining() != 0 {
            return Err(reader.invalid("mastery card apply request has trailing bytes"));
        }
        Ok(value)
    }
}

impl EncodePacket for RetailCharacterMasteryCardApply {
    const OPCODE: u16 = 0x018a;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.character_iff_id);
        writer.u32_le(self.character_uid);
        writer.u32_le(self.card_iff_id);
        writer.u32_le(self.card_uid);
        writer.u32_le(self.card_slot);
        Ok(())
    }
}

/// Mastery-screen card apply result, server opcode `0x0271`: status then card catalog id.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCharacterMasteryCardApplyResult {
    /// [`RETAIL_CHARACTER_STAT_OK`] or a refusal code.
    pub status: u32,
    /// Card catalog id echoed from the request.
    pub card_iff_id: u32,
}

impl EncodePacket for RetailCharacterMasteryCardApplyResult {
    const OPCODE: u16 = 0x0271;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.status);
        writer.u32_le(self.card_iff_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceKind, decode_packet_payload, encode_packet_payload};

    fn profile() -> CompatibilityProfile {
        CompatibilityProfile::US_852
    }

    #[test]
    fn stat_request_is_exactly_the_selector_and_one_character_block() {
        let request = RetailCharacterStatUpgrade(RetailCharacterStatRequest {
            stat: 3,
            character_iff_id: 0x0400_0001,
            character_uid: 77,
        });
        let bytes = encode_packet_payload(&request, &profile()).expect("encode");
        assert_eq!(bytes.len(), RETAIL_CHARACTER_STAT_REQUEST_BYTES);
        let decoded = decode_packet_payload::<RetailCharacterStatUpgrade>(
            &bytes,
            &profile(),
            ServiceKind::Game,
        )
        .expect("decode");
        assert_eq!(decoded, request);
    }

    #[test]
    fn stat_request_refuses_a_short_or_long_body() {
        let bytes = encode_packet_payload(
            &RetailCharacterStatDowngrade(RetailCharacterStatRequest {
                stat: 0,
                character_iff_id: 1,
                character_uid: 2,
            }),
            &profile(),
        )
        .expect("encode");
        let short = &bytes[..bytes.len() - 1];
        let mut long = bytes.clone();
        long.push(0);
        assert!(
            decode_packet_payload::<RetailCharacterStatDowngrade>(
                short,
                &profile(),
                ServiceKind::Game
            )
            .is_err()
        );
        assert!(
            decode_packet_payload::<RetailCharacterStatDowngrade>(
                &long,
                &profile(),
                ServiceKind::Game
            )
            .is_err()
        );
    }

    #[test]
    fn stat_result_writes_status_then_selector_under_the_action_opcode() {
        let result = RetailCharacterStatResult {
            action: RetailCharacterStatAction::Downgrade,
            status: downgrade_status::AT_ZERO,
            stat: 4,
        };
        let mut writer = PacketWriter::default();
        result.encode_body(&mut writer, &profile()).expect("encode");
        assert_eq!(result.opcode(), 0x0270);
        assert_eq!(
            writer.into_inner(),
            [0x53, 0x05, 0x20, 0x05, 4, 0, 0, 0].to_vec()
        );
    }

    #[test]
    fn status_update_is_one_49_byte_c9_entry_with_u16_levels() {
        let bytes = encode_packet_payload(
            &RetailCharacterStatusUpdate {
                status_date_unix_time: 0x0102_0304,
                character_iff_id: 0x0400_0002,
                character_uid: 9,
                stats: [1, 2, 3, 4, 5],
            },
            &profile(),
        )
        .expect("encode");
        assert_eq!(bytes.len(), 8 + 1 + 49);
        assert_eq!(&bytes[4..8], &1_u32.to_le_bytes());
        assert_eq!(bytes[8], 0xc9);
        assert_eq!(&bytes[9..13], &0x0400_0002_u32.to_le_bytes());
        assert_eq!(&bytes[13..17], &9_u32.to_le_bytes());
        assert_eq!(&bytes[17..33], &[0; 16]);
        assert_eq!(&bytes[33..43], &[1, 0, 2, 0, 3, 0, 4, 0, 5, 0]);
        assert_eq!(&bytes[43..], &[0; 15]);
    }

    #[test]
    fn mastery_requests_decode_their_documented_fixed_bodies() {
        let expand = RetailCharacterMasteryExpand {
            character_iff_id: 0x0400_0000,
            character_uid: 5,
        };
        let bytes = encode_packet_payload(&expand, &profile()).expect("encode");
        assert_eq!(bytes.len(), 8);
        assert_eq!(
            decode_packet_payload::<RetailCharacterMasteryExpand>(
                &bytes,
                &profile(),
                ServiceKind::Game
            )
            .expect("decode"),
            expand
        );
        let card = RetailCharacterMasteryCardApply {
            character_iff_id: 0x0400_0000,
            character_uid: 5,
            card_iff_id: 0x7c00_0001,
            card_uid: 6,
            card_slot: 1,
        };
        let bytes = encode_packet_payload(&card, &profile()).expect("encode");
        assert_eq!(bytes.len(), 20);
        assert_eq!(
            decode_packet_payload::<RetailCharacterMasteryCardApply>(
                &bytes,
                &profile(),
                ServiceKind::Game
            )
            .expect("decode"),
            card
        );
    }
}
