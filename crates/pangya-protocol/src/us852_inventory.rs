//! Reference-derived U.S. 852 inventory lifecycle packets: discard, rentals, item buffs and comet
//! refills.
//!
//! PacketDoc documents none of these opcodes. Layouts and status bytes come from the two server
//! references that answer them: SuperSS-Dev (`Game Server/GAME/channel.cpp`) and K4T
//! (`Py_Game/Functions/RentalCoreSystem.cs`, `CometRefillCoreSystem.cs`). Where the two agree on a
//! body it is used as is; where they disagree the disagreement is noted on the type.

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

fn finish(reader: &PacketReader<'_>, what: &'static str) -> Result<(), PacketDecodeError> {
    if reader.remaining() == 0 {
        Ok(())
    } else {
        Err(reader.invalid(what))
    }
}

/// Client item discard, opcode `0x0064`: catalog id then quantity.
///
/// SuperSS-Dev reads `typeid:u32, qntd:u32` (`channel.cpp:9643-9644`); K4T reads the same two
/// fields (`RentalCoreSystem.cs:126-127`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailItemDiscard {
    /// Catalog id of the stack to discard from.
    pub item_type_id: u32,
    /// Units to discard.
    pub quantity: u32,
}

impl DecodePacket for RetailItemDiscard {
    const OPCODE: u16 = 0x0064;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let value = Self {
            item_type_id: reader.u32_le()?,
            quantity: reader.u32_le()?,
        };
        finish(reader, "item discard has trailing bytes")?;
        Ok(value)
    }
}

impl EncodePacket for RetailItemDiscard {
    const OPCODE: u16 = 0x0064;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.item_type_id);
        writer.u32_le(self.quantity);
        Ok(())
    }
}

/// Item discard result, server opcode `0x00C5`.
///
/// Success is `1:u8, typeid:u32, qntd:u32, id:u32` in both references (SuperSS-Dev
/// `channel.cpp:9693-9699`, K4T `RentalCoreSystem.cs:144-147`). SuperSS-Dev answers a refusal
/// with the single byte `-1` (`channel.cpp:9707-9709`); K4T sends nothing, which leaves the
/// client's dialog waiting, so SuperSS-Dev's refusal is used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailItemDiscardResult {
    /// The units were removed.
    Discarded {
        /// Catalog id.
        item_type_id: u32,
        /// Units removed.
        quantity: u32,
        /// Inventory row id.
        item_id: u32,
    },
    /// Nothing changed.
    Refused,
}

impl EncodePacket for RetailItemDiscardResult {
    const OPCODE: u16 = 0x00c5;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match *self {
            Self::Discarded {
                item_type_id,
                quantity,
                item_id,
            } => {
                writer.u8(1);
                writer.u32_le(item_type_id);
                writer.u32_le(quantity);
                writer.u32_le(item_id);
            }
            Self::Refused => writer.u8(0xff),
        }
        Ok(())
    }
}

/// Client rental request carrying one inventory row id: `0x00E6` (extend) and `0x00E7` (delete).
///
/// Both references read a single `u32` item id (SuperSS-Dev `channel.cpp:6685`, `6783`; K4T
/// `RentalCoreSystem.cs:22`, `83`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRentalRequest {
    /// Inventory row id.
    pub item_id: u32,
}

impl RetailRentalRequest {
    fn decode_body(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let item_id = reader.u32_le()?;
        finish(reader, "rental request has trailing bytes")?;
        Ok(Self { item_id })
    }
}

/// Client `0x00E6`: extend a rental.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRentalExtend(pub RetailRentalRequest);

impl DecodePacket for RetailRentalExtend {
    const OPCODE: u16 = 0x00e6;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        RetailRentalRequest::decode_body(reader, profile).map(Self)
    }
}

impl EncodePacket for RetailRentalExtend {
    const OPCODE: u16 = 0x00e6;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.0.item_id);
        Ok(())
    }
}

/// Client `0x00E7`: delete a rental.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRentalDelete(pub RetailRentalRequest);

impl DecodePacket for RetailRentalDelete {
    const OPCODE: u16 = 0x00e7;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        RetailRentalRequest::decode_body(reader, profile).map(Self)
    }
}

impl EncodePacket for RetailRentalDelete {
    const OPCODE: u16 = 0x00e7;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.0.item_id);
        Ok(())
    }
}

/// Which rental request a [`RetailRentalResult`] answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailRentalAction {
    /// `0x00E6`, answered by `0x018F`.
    Extend,
    /// `0x00E7`, answered by `0x0190`.
    Delete,
}

/// Rental result, server opcodes `0x018F` (extend) and `0x0190` (delete).
///
/// Success is `0:u8, typeid:u32, id:u32` in both references (SuperSS-Dev `channel.cpp:6755-6760`,
/// `6827-6832`; K4T `RentalCoreSystem.cs:69-71`, `111-113`). A refusal is one status byte: SuperSS-Dev
/// always writes `1` (`channel.cpp:6768-6770`); K4T writes `3`, `4` or `5` by cause. SuperSS-Dev's `1` is used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRentalResult {
    /// Which request this answers.
    pub action: RetailRentalAction,
    /// `Some((typeid, id))` on success, `None` on refusal.
    pub item: Option<(u32, u32)>,
}

impl RetailRentalResult {
    /// SuperSS-Dev's refusal status byte.
    pub const REFUSED: u8 = 1;

    /// Server opcode for this result.
    #[must_use]
    pub const fn opcode(&self) -> u16 {
        match self.action {
            RetailRentalAction::Extend => 0x018f,
            RetailRentalAction::Delete => 0x0190,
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
        match self.item {
            Some((item_type_id, item_id)) => {
                writer.u8(0);
                writer.u32_le(item_type_id);
                writer.u32_le(item_id);
            }
            None => writer.u8(Self::REFUSED),
        }
        Ok(())
    }
}

/// Client item buff use, opcode `0x00D8`: the catalog id of the buff item (SuperSS-Dev
/// `channel.cpp:13334`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailItemBuffUse {
    /// Catalog id of the buff item.
    pub item_type_id: u32,
}

impl DecodePacket for RetailItemBuffUse {
    const OPCODE: u16 = 0x00d8;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let item_type_id = reader.u32_le()?;
        finish(reader, "item buff use has trailing bytes")?;
        Ok(Self { item_type_id })
    }
}

impl EncodePacket for RetailItemBuffUse {
    const OPCODE: u16 = 0x00d8;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.item_type_id);
        Ok(())
    }
}

/// SuperSS-Dev's `0x0181` refusal when the item has no `TimeLimitItem.iff` buff row
/// (`channel.cpp:13365-13366`).
pub const RETAIL_ITEM_BUFF_NO_TABLE: u32 = 0x0550_0404;

/// Item buff refusal, server opcode `0x0181`: one status `u32` (SuperSS-Dev
/// `channel.cpp:13477-13479`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailItemBuffRefusal {
    /// Refusal code.
    pub status: u32,
}

impl EncodePacket for RetailItemBuffRefusal {
    const OPCODE: u16 = 0x0181;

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

/// Client comet refill ("Aztec box"), opcode `0x00EC`: refill item catalog id then ball catalog
/// id (SuperSS-Dev `channel.cpp:13493-13494`; K4T `CometRefillCoreSystem.cs:22-27`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCometRefill {
    /// Refill item catalog id.
    pub item_type_id: u32,
    /// Ball catalog id.
    pub ball_type_id: u32,
}

impl DecodePacket for RetailCometRefill {
    const OPCODE: u16 = 0x00ec;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let value = Self {
            item_type_id: reader.u32_le()?,
            ball_type_id: reader.u32_le()?,
        };
        finish(reader, "comet refill has trailing bytes")?;
        Ok(value)
    }
}

impl EncodePacket for RetailCometRefill {
    const OPCODE: u16 = 0x00ec;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.item_type_id);
        writer.u32_le(self.ball_type_id);
        Ok(())
    }
}

/// Comet refill refusal, server opcode `0x0197`: status `0` then ten zero bytes, SuperSS-Dev's
/// refusal (`channel.cpp:13596-13600`). Its success body is `1:u8, item:u32, ball:u32` then the
/// new ball count, which SuperSS-Dev writes as `u16` and K4T as `u32`; only the refusal is sent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailCometRefillRefusal;

impl EncodePacket for RetailCometRefillRefusal {
    const OPCODE: u16 = 0x0197;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u8(0);
        writer.bytes(&[0; 10]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceKind, decode_packet_payload, encode_packet_payload};

    const PROFILE: CompatibilityProfile = CompatibilityProfile::US_852;

    #[test]
    fn discard_request_is_typeid_then_quantity() {
        let request = RetailItemDiscard {
            item_type_id: 0x1800_0001,
            quantity: 3,
        };
        let bytes = encode_packet_payload(&request, &PROFILE).expect("encode");
        assert_eq!(bytes.len(), 8);
        assert_eq!(
            decode_packet_payload::<RetailItemDiscard>(&bytes, &PROFILE, ServiceKind::Game)
                .expect("decode"),
            request
        );
        assert!(
            decode_packet_payload::<RetailItemDiscard>(&bytes[..7], &PROFILE, ServiceKind::Game)
                .is_err()
        );
    }

    #[test]
    fn discard_result_success_and_refusal_layouts() {
        let ok = encode_packet_payload(
            &RetailItemDiscardResult::Discarded {
                item_type_id: 0x1800_0001,
                quantity: 2,
                item_id: 9,
            },
            &PROFILE,
        )
        .expect("ok");
        assert_eq!(
            ok.to_vec(),
            [1, 1, 0, 0, 0x18, 2, 0, 0, 0, 9, 0, 0, 0].to_vec()
        );
        let refused =
            encode_packet_payload(&RetailItemDiscardResult::Refused, &PROFILE).expect("refused");
        assert_eq!(refused.to_vec(), vec![0xff]);
    }

    #[test]
    fn rental_result_selects_the_opcode_and_status() {
        let mut writer = PacketWriter::default();
        let ok = RetailRentalResult {
            action: RetailRentalAction::Delete,
            item: Some((0x0800_0001, 7)),
        };
        ok.encode_body(&mut writer, &PROFILE).expect("ok");
        assert_eq!(ok.opcode(), 0x0190);
        assert_eq!(writer.into_inner(), vec![0, 1, 0, 0, 8, 7, 0, 0, 0]);
        let mut writer = PacketWriter::default();
        let refused = RetailRentalResult {
            action: RetailRentalAction::Extend,
            item: None,
        };
        refused.encode_body(&mut writer, &PROFILE).expect("refused");
        assert_eq!(refused.opcode(), 0x018f);
        assert_eq!(writer.into_inner(), vec![1]);
    }

    #[test]
    fn fixed_requests_round_trip_and_refusals_have_reference_widths() {
        for bytes in [
            encode_packet_payload(
                &RetailRentalExtend(RetailRentalRequest { item_id: 5 }),
                &PROFILE,
            ),
            encode_packet_payload(
                &RetailRentalDelete(RetailRentalRequest { item_id: 5 }),
                &PROFILE,
            ),
            encode_packet_payload(&RetailItemBuffUse { item_type_id: 5 }, &PROFILE),
        ] {
            assert_eq!(bytes.expect("encode").to_vec(), vec![5, 0, 0, 0]);
        }
        let refill = RetailCometRefill {
            item_type_id: 0x1a00_0005,
            ball_type_id: 0x1400_0000,
        };
        let bytes = encode_packet_payload(&refill, &PROFILE).expect("refill");
        assert_eq!(
            decode_packet_payload::<RetailCometRefill>(&bytes, &PROFILE, ServiceKind::Game)
                .expect("decode"),
            refill
        );
        assert_eq!(
            encode_packet_payload(&RetailCometRefillRefusal, &PROFILE)
                .expect("refill refusal")
                .len(),
            11
        );
        assert_eq!(
            encode_packet_payload(
                &RetailItemBuffRefusal {
                    status: RETAIL_ITEM_BUFF_NO_TABLE
                },
                &PROFILE
            )
            .expect("buff refusal")
            .to_vec(),
            0x0550_0404_u32.to_le_bytes().to_vec()
        );
    }
}
