//! Reference-derived U.S. 852 caddie lifecycle packets (issue #19).
//!
//! PacketDoc documents neither request; the layouts are SuperSS-Dev's
//! (`Game Server/GAME/channel.cpp:5675-5830`): client `0x0039` pays a caddie's monthly fee and
//! is answered by `0x0093`; client `0x006B` sets the "tell me before the holiday" flag and has no
//! reply. K4T names `0x006B` `PLAYER_REQUEST_CADDIE_RENEW`
//! (`Src/Py_Game/Py_Game/Defines/PangyaEnums.cs:746`).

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

/// Client `0x0039`: pay a caddie's monthly fee so it returns from (or never takes) its holiday.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCaddieHolidayPay {
    /// Caddie inventory id.
    pub caddie_id: u32,
}

impl DecodePacket for RetailCaddieHolidayPay {
    const OPCODE: u16 = 0x0039;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let caddie_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("caddie holiday payment has trailing bytes"));
        }
        Ok(Self { caddie_id })
    }
}

/// Client `0x006B`: turn the caddie's holiday notice on or off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCaddieHolidayNotice {
    /// Caddie inventory id.
    pub caddie_id: u32,
    /// Notice wanted.
    pub notice: bool,
}

impl DecodePacket for RetailCaddieHolidayNotice {
    const OPCODE: u16 = 0x006B;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let caddie_id = reader.u32_le()?;
        let notice = reader.u8()? != 0;
        if reader.remaining() != 0 {
            return Err(reader.invalid("caddie holiday notice has trailing bytes"));
        }
        Ok(Self { caddie_id, notice })
    }
}

/// Server `0x0093`, the fee payment result: `2:u8, caddie id:u32, pang:u64` when paid, `1:u8`
/// when refused (`channel.cpp:5761-5776`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailCaddieHolidayPaid {
    /// Paid; the caddie is employed for another thirty days.
    Paid {
        /// Caddie inventory id.
        caddie_id: u32,
        /// Pang balance after the fee.
        pang: u64,
    },
    /// Nothing changed.
    Refused,
}

impl EncodePacket for RetailCaddieHolidayPaid {
    const OPCODE: u16 = 0x0093;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Paid { caddie_id, pang } => {
                writer.u8(2);
                writer.u32_le(*caddie_id);
                writer.u64_le(*pang);
            }
            Self::Refused => writer.u8(1),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Direction, ServiceKind, encode_packet_payload};

    fn reader(payload: &[u8], opcode: u16) -> PacketReader<'_> {
        PacketReader::new(
            payload,
            Direction::ClientToServer,
            ServiceKind::Game,
            Some(opcode),
        )
    }

    #[test]
    fn holiday_payment_reads_the_caddie_id() {
        let request = RetailCaddieHolidayPay::decode(
            &mut reader(&7_u32.to_le_bytes(), 0x0039),
            &CompatibilityProfile::US_852,
        )
        .expect("decodes");
        assert_eq!(request.caddie_id, 7);
    }

    #[test]
    fn holiday_notice_reads_the_id_and_flag() {
        let request = RetailCaddieHolidayNotice::decode(
            &mut reader(&[9, 0, 0, 0, 1], 0x006B),
            &CompatibilityProfile::US_852,
        )
        .expect("decodes");
        assert_eq!((request.caddie_id, request.notice), (9, true));
        assert!(
            RetailCaddieHolidayNotice::decode(
                &mut reader(&[9, 0, 0, 0], 0x006B),
                &CompatibilityProfile::US_852
            )
            .is_err()
        );
    }

    #[test]
    fn payment_result_matches_the_reference_layout() {
        let paid = encode_packet_payload(
            &RetailCaddieHolidayPaid::Paid {
                caddie_id: 7,
                pang: 1000,
            },
            &CompatibilityProfile::US_852,
        )
        .expect("encodes")
        .to_vec();
        let mut expected = vec![2, 7, 0, 0, 0];
        expected.extend_from_slice(&1000_u64.to_le_bytes());
        assert_eq!(paid, expected);
        let refused = encode_packet_payload(
            &RetailCaddieHolidayPaid::Refused,
            &CompatibilityProfile::US_852,
        )
        .expect("encodes")
        .to_vec();
        assert_eq!(refused, vec![1]);
    }
}
