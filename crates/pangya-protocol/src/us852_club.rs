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

/// Client `0x0164`: spend an item or cards on a workshop level-up of a club set
/// (`channel.cpp:10050-10062`: `item_typeid:u32, qntd:u16, clubset_id:i32`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailWorkshopLevelUp {
    /// The item or card spent.
    pub item_type_id: u32,
    /// How many; with cards, also which stat they favour.
    pub quantity: u16,
    /// Club set inventory id.
    pub club_id: u32,
}

impl DecodePacket for RetailWorkshopLevelUp {
    const OPCODE: u16 = 0x0164;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let item_type_id = reader.u32_le()?;
        let quantity = reader.u16_le()?;
        let club_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("workshop level-up has trailing bytes"));
        }
        Ok(Self {
            item_type_id,
            quantity,
            club_id,
        })
    }
}

/// SuperSS-Dev's default refusal codes for the workshop level-up cycle
/// (`channel.cpp:10240`, `:10336`, `:10439`).
pub mod workshop_refusal {
    /// `0x023D`: the level-up failed.
    pub const LEVEL_UP: u32 = 0x0530_0200;
    /// `0x023E`: the confirm failed.
    pub const CONFIRM: u32 = 0x0530_0300;
    /// `0x023F`: the cancel failed.
    pub const CANCEL: u32 = 0x0530_0250;
}

/// Server `0x023D`: the stat a workshop level-up drew (`channel.cpp:10225-10230`), or an error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailWorkshopLevelDrawn {
    /// `0:u32, stat:u32`.
    Drawn {
        /// Stat index.
        stat: u32,
    },
    /// Error code alone.
    Refused(u32),
}

impl EncodePacket for RetailWorkshopLevelDrawn {
    const OPCODE: u16 = 0x023D;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Drawn { stat } => {
                writer.u32_le(0);
                writer.u32_le(*stat);
            }
            Self::Refused(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

/// Server `0x023E`: a drawn workshop point is kept (`channel.cpp:10312-10318`), or an error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailWorkshopLevelKept {
    /// `0:u32, stat:u32, clubset_id:i32`.
    Kept {
        /// Stat index.
        stat: u32,
        /// Club set inventory id.
        club_id: u32,
    },
    /// Error code alone.
    Refused(u32),
}

impl EncodePacket for RetailWorkshopLevelKept {
    const OPCODE: u16 = 0x023E;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Kept { stat, club_id } => {
                writer.u32_le(0);
                writer.u32_le(*stat);
                writer.u32_le(*club_id);
            }
            Self::Refused(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

/// Server `0x023F`: a drawn workshop point is given back for a recovery point
/// (`channel.cpp:10418-10423`), or an error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailWorkshopLevelUndone {
    /// `0:u32, clubset_id:i32`.
    Undone {
        /// Club set inventory id.
        club_id: u32,
    },
    /// Error code alone.
    Refused(u32),
}

impl EncodePacket for RetailWorkshopLevelUndone {
    const OPCODE: u16 = 0x023F;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Undone { club_id } => {
                writer.u32_le(0);
                writer.u32_le(*club_id);
            }
            Self::Refused(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

/// Server `0x0216` with one subtype-`0xCC` entry: a club set's workshop state after a change.
/// The entry is the subtype-`0x02` shape (typeid, id, flag, before, after, delta, 25 bytes)
/// followed by `c[5]:u16, mastery:u32, level:u8, rank:u32, recovery:u32`
/// (SuperSS-Dev `stItemEx::ClubSetWorkshop`, `channel.cpp:10285-10310`; PacketDoc
/// `server/0216.ksy` sizes the entry at 72 bytes).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailClubWorkshopStatus {
    /// UTC Unix time.
    pub status_date_unix_time: u32,
    /// Club set catalog id.
    pub type_id: u32,
    /// Club set inventory id.
    pub club_id: u32,
    /// Workshop stat points.
    pub stats: [u16; 5],
    /// Mastery points.
    pub mastery: u32,
    /// Workshop level.
    pub level: u8,
    /// Workshop rank.
    pub rank: u32,
    /// Recovery points used.
    pub recovery: u32,
}

impl EncodePacket for RetailClubWorkshopStatus {
    const OPCODE: u16 = 0x0216;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(self.status_date_unix_time);
        writer.u32_le(1);
        writer.u8(0xCC);
        writer.u32_le(self.type_id);
        writer.u32_le(self.club_id);
        writer.u32_le(0); // flag
        writer.u32_le(0); // before
        writer.u32_le(0); // after
        writer.u32_le(0); // delta
        writer.bytes(&[0; 25]);
        for stat in self.stats {
            writer.u16_le(stat);
        }
        writer.u32_le(self.mastery);
        writer.u8(self.level);
        writer.u32_le(self.rank);
        writer.u32_le(self.recovery);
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

    #[test]
    fn workshop_level_up_reads_item_quantity_and_club() {
        let mut payload = 0x7c80_0001_u32.to_le_bytes().to_vec();
        payload.extend_from_slice(&3_u16.to_le_bytes());
        payload.extend_from_slice(&9_u32.to_le_bytes());
        let mut reader = PacketReader::new(
            &payload,
            Direction::ClientToServer,
            ServiceKind::Game,
            Some(0x0164),
        );
        assert_eq!(
            RetailWorkshopLevelUp::decode(&mut reader, &CompatibilityProfile::US_852)
                .expect("decodes"),
            RetailWorkshopLevelUp {
                item_type_id: 0x7c80_0001,
                quantity: 3,
                club_id: 9
            }
        );
    }

    #[test]
    fn workshop_status_entry_is_seventy_two_bytes_after_its_subtype() {
        let body = encode_packet_payload(
            &RetailClubWorkshopStatus {
                status_date_unix_time: 1,
                type_id: 0x1000_0001,
                club_id: 9,
                stats: [1, 0, 0, 0, 0],
                mastery: 50,
                level: 1,
                rank: 0,
                recovery: 2,
            },
            &CompatibilityProfile::US_852,
        )
        .expect("encodes");
        assert_eq!(body.len(), 8 + 1 + 72);
        assert_eq!(body[8], 0xCC);
        assert_eq!(&body[9..13], &0x1000_0001_u32.to_le_bytes());
        assert_eq!(
            &body[58..60],
            &1_u16.to_le_bytes(),
            "c[0] after the 25 padding bytes"
        );
        assert_eq!(&body[body.len() - 4..], &2_u32.to_le_bytes());
    }

    #[test]
    fn workshop_results_have_their_bodies() {
        let body = |payload: zeroize::Zeroizing<Vec<u8>>| payload.to_vec();
        let words = |values: &[u32]| {
            values
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<_>>()
        };
        let profile = CompatibilityProfile::US_852;
        assert_eq!(
            body(
                encode_packet_payload(&RetailWorkshopLevelDrawn::Drawn { stat: 3 }, &profile)
                    .expect("encodes")
            ),
            words(&[0, 3])
        );
        assert_eq!(
            body(
                encode_packet_payload(
                    &RetailWorkshopLevelKept::Kept {
                        stat: 3,
                        club_id: 9
                    },
                    &profile
                )
                .expect("encodes")
            ),
            words(&[0, 3, 9])
        );
        assert_eq!(
            body(
                encode_packet_payload(&RetailWorkshopLevelUndone::Undone { club_id: 9 }, &profile)
                    .expect("encodes")
            ),
            words(&[0, 9])
        );
        assert_eq!(
            body(
                encode_packet_payload(
                    &RetailWorkshopLevelDrawn::Refused(workshop_refusal::LEVEL_UP),
                    &profile
                )
                .expect("encodes")
            ),
            words(&[0x0530_0200])
        );
    }
}
