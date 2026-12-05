//! Reference-derived U.S. 852 club set packets (issue #18).
//!
//! PacketDoc documents none of these. Layouts and replies are SuperSS-Dev's
//! (`Game Server/GAME/channel.cpp:8406-8505`); hsreina, K4T and alter name client `0x004B`
//! `PLAYER_UPGRADE_CLUB_SLOT`.

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

/// Client `0x004B`: change one club set stat. Options `1` (upgrade) and `3` (downgrade) touch a
/// club set; `0` and `2` are the reference's past-season character stats, which it ignores.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailClubStatRequest {
    /// `1` upgrade, `3` downgrade.
    pub option: u8,
    /// Stat index, power through curve.
    pub stat: u8,
    /// Club set inventory id.
    pub item_id: u32,
}

impl DecodePacket for RetailClubStatRequest {
    const OPCODE: u16 = 0x004B;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let option = reader.u8()?;
        let stat = reader.u8()?;
        let item_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("club stat request has trailing bytes"));
        }
        Ok(Self {
            option,
            stat,
            item_id,
        })
    }
}

/// Server `0x00A5`, the stat change result: `1|2 (up|down), 1 (club set), stat, item id,
/// pang cost:u64`, or `0` alone for a refusal (`channel.cpp:8450-8505`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailClubStatResult {
    /// Applied.
    Changed {
        /// Upgrade or downgrade.
        upgrade: bool,
        /// Stat index.
        stat: u8,
        /// Club set inventory id.
        item_id: u32,
        /// Pang charged.
        pang_cost: u64,
    },
    /// Nothing changed.
    Refused,
}

impl EncodePacket for RetailClubStatResult {
    const OPCODE: u16 = 0x00A5;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Changed {
                upgrade,
                stat,
                item_id,
                pang_cost,
            } => {
                writer.u8(if *upgrade { 1 } else { 2 });
                writer.u8(1);
                writer.u8(*stat);
                writer.u32_le(*item_id);
                writer.u64_le(*pang_cost);
            }
            Self::Refused => writer.u8(0),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Direction, ServiceKind, encode_packet_payload};

    #[test]
    fn stat_request_reads_option_stat_and_item() {
        let payload = [1, 2, 0x2a, 0, 0, 0];
        let mut reader = PacketReader::new(
            &payload,
            Direction::ClientToServer,
            ServiceKind::Game,
            Some(0x004B),
        );
        assert_eq!(
            RetailClubStatRequest::decode(&mut reader, &CompatibilityProfile::US_852)
                .expect("decodes"),
            RetailClubStatRequest {
                option: 1,
                stat: 2,
                item_id: 42
            }
        );
    }

    #[test]
    fn stat_result_matches_the_reference_layout() {
        let body = |packet| {
            encode_packet_payload(&packet, &CompatibilityProfile::US_852)
                .expect("encodes")
                .to_vec()
        };
        let mut expected = vec![1, 1, 2, 42, 0, 0, 0];
        expected.extend_from_slice(&2400_u64.to_le_bytes());
        assert_eq!(
            body(RetailClubStatResult::Changed {
                upgrade: true,
                stat: 2,
                item_id: 42,
                pang_cost: 2400
            }),
            expected
        );
        assert_eq!(body(RetailClubStatResult::Refused), vec![0]);
    }
}
