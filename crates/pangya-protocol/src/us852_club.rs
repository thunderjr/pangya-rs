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

impl RetailClubWorkshopStatus {
    /// The 73 bytes of one entry: subtype `0xCC`, then the 72-byte body.
    fn encode_entry(&self, writer: &mut PacketWriter) {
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
    }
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
        self.encode_entry(writer);
        Ok(())
    }
}

/// Client `0x0167`: rank a club set up with its mastery, optionally steering the stat with
/// cards (`channel.cpp:10452-10462`: `item_typeid:u32, qntd:u16, clubset_id:i32`, the same
/// layout as `0x0164`). `quantity` is the number of cards, zero for none.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailWorkshopRankUp {
    /// Card catalog id, ignored without cards.
    pub card_type_id: u32,
    /// Cards spent; also which stat the rank-up raises.
    pub quantity: u16,
    /// Club set inventory id.
    pub club_id: u32,
}

impl DecodePacket for RetailWorkshopRankUp {
    const OPCODE: u16 = 0x0167;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let card_type_id = reader.u32_le()?;
        let quantity = reader.u16_le()?;
        let club_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("workshop rank-up has trailing bytes"));
        }
        Ok(Self {
            card_type_id,
            quantity,
            club_id,
        })
    }
}

/// SuperSS-Dev's default refusal codes for the rank-up and transform answers
/// (`channel.cpp:10716`, `:10845`, `:10895`).
pub mod rank_refusal {
    /// `0x0240`: the rank-up failed.
    pub const RANK_UP: u32 = 0x0530_0350;
    /// `0x0242`: the transform failed.
    pub const TRANSFORM: u32 = 0x0530_0450;
    /// `0x0243`: the decline failed.
    pub const DECLINE: u32 = 0x0530_0400;
}

/// Server `0x0240`: a rank-up raised `stat` on `club_id` (`channel.cpp:10697-10703`), or an
/// error code alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailWorkshopRanked {
    /// `0:u32, stat:u32, clubset_id:i32`.
    Ranked {
        /// Stat index.
        stat: u32,
        /// Club set inventory id.
        club_id: u32,
    },
    /// Error code alone.
    Refused(u32),
}

impl EncodePacket for RetailWorkshopRanked {
    const OPCODE: u16 = 0x0240;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Ranked { stat, club_id } => {
                writer.u32_le(0);
                writer.u32_le(*stat);
                writer.u32_le(*club_id);
            }
            Self::Refused(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

/// Server `0x0241`, empty: the rank-up may transform the set; the client asks the player
/// (`channel.cpp:10685-10689`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailWorkshopTransformOffer;

impl EncodePacket for RetailWorkshopTransformOffer {
    const OPCODE: u16 = 0x0241;

    fn encode(
        &self,
        _writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        Ok(())
    }
}

/// Server `0x0242`: the set became `type_id`, row `club_id` (`channel.cpp:10827-10833`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailWorkshopTransformed {
    /// `0:u32, typeid:u32, id:i32`.
    Transformed {
        /// The special set's catalog id.
        type_id: u32,
        /// Its inventory id.
        club_id: u32,
    },
    /// Error code alone.
    Refused(u32),
}

impl EncodePacket for RetailWorkshopTransformed {
    const OPCODE: u16 = 0x0242;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Transformed { type_id, club_id } => {
                writer.u32_le(0);
                writer.u32_le(*type_id);
                writer.u32_le(*club_id);
            }
            Self::Refused(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

/// Server `0x0243`: the transform was declined, the ranked set stays (`channel.cpp:10877-10884`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailWorkshopTransformDeclined {
    /// `0:u32, stat:u32, clubset_id:u32`.
    Declined {
        /// Stat the rank-up raised.
        stat: u32,
        /// Club set inventory id.
        club_id: u32,
    },
    /// Error code alone.
    Refused(u32),
}

impl EncodePacket for RetailWorkshopTransformDeclined {
    const OPCODE: u16 = 0x0243;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Declined { stat, club_id } => {
                writer.u32_le(0);
                writer.u32_le(*stat);
                writer.u32_le(*club_id);
            }
            Self::Refused(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

/// One entry of [`RetailClubItemsUpdate`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailClubItemEntry {
    /// A plain item row's quantity change, subtype `0x02` (50 bytes).
    Item {
        /// Catalog id.
        type_id: u32,
        /// Inventory id.
        id: u32,
        /// Units before.
        before: u32,
        /// Units after.
        after: u32,
    },
    /// A club set's workshop state, subtype `0xCC` (72 bytes).
    Workshop(RetailClubWorkshopStatus),
    /// A character's mastery, subtype `0xCD`: the `0x02` shape, then `mastery:u32`
    /// (SuperSS-Dev `channel.cpp:7655-7668`).
    CharacterMastery {
        /// Character catalog id.
        type_id: u32,
        /// Character id.
        id: u32,
        /// Mastery afterwards.
        mastery: u32,
    },
    /// A club set's bought stats, subtype `0xC9`: the `0x02` shape with `c[5]:u16` in the first
    /// ten of the 25 trailing bytes (`channel.cpp:11080-11097`).
    Stats {
        /// Catalog id.
        type_id: u32,
        /// Inventory id.
        id: u32,
        /// Stat levels.
        stats: [u16; 5],
    },
}

/// Server `0x0216` with several entries — the general inventory status update the club workshop
/// and the mastery screen share — in the order SuperSS-Dev sends them after a rank-up
/// (the cards, then the set; `channel.cpp:10614-10633`) or a transform (the old set, then the
/// new one; `:10800-10818`). Each entry's time is ignored: the packet's is used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailClubItemsUpdate {
    /// UTC Unix time.
    pub unix_time: u32,
    /// Entries.
    pub entries: Vec<RetailClubItemEntry>,
}

impl EncodePacket for RetailClubItemsUpdate {
    const OPCODE: u16 = 0x0216;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(self.unix_time);
        writer.u32_le(u32::try_from(self.entries.len()).unwrap_or(u32::MAX));
        for entry in &self.entries {
            match entry {
                RetailClubItemEntry::Item {
                    type_id,
                    id,
                    before,
                    after,
                } => {
                    writer.u8(0x02);
                    writer.u32_le(*type_id);
                    writer.u32_le(*id);
                    writer.u32_le(0);
                    writer.u32_le(*before);
                    writer.u32_le(*after);
                    let delta = i64::from(*after) - i64::from(*before);
                    writer.u32_le(i32::try_from(delta).unwrap_or(0).cast_unsigned());
                    writer.bytes(&[0; 25]);
                }
                RetailClubItemEntry::Workshop(status) => status.encode_entry(writer),
                RetailClubItemEntry::CharacterMastery {
                    type_id,
                    id,
                    mastery,
                } => {
                    writer.u8(0xCD);
                    writer.u32_le(*type_id);
                    writer.u32_le(*id);
                    writer.bytes(&[0; 16]);
                    writer.bytes(&[0; 25]);
                    writer.u32_le(*mastery);
                }
                RetailClubItemEntry::Stats { type_id, id, stats } => {
                    writer.u8(0xC9);
                    writer.u32_le(*type_id);
                    writer.u32_le(*id);
                    writer.bytes(&[0; 16]);
                    for stat in stats {
                        writer.u16_le(*stat);
                    }
                    writer.bytes(&[0; 15]);
                }
            }
        }
        Ok(())
    }
}

/// Client `0x016B` (recover) and `0x016D` (reset): `item_typeid:u32, clubset_id:i32`
/// (`channel.cpp:9915-9916`, `:10921-10922`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailWorkshopItemUse {
    /// The item spent.
    pub item_type_id: u32,
    /// Club set inventory id.
    pub club_id: u32,
}

impl RetailWorkshopItemUse {
    /// Decodes either opcode's body.
    ///
    /// # Errors
    ///
    /// When the body is not exactly eight bytes.
    pub fn decode_body(payload: &[u8]) -> Result<Self, PacketDecodeError> {
        let mut reader = PacketReader::new(
            payload,
            crate::Direction::ClientToServer,
            crate::ServiceKind::Game,
            None,
        );
        let item_type_id = reader.u32_le()?;
        let club_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("workshop item use has trailing bytes"));
        }
        Ok(Self {
            item_type_id,
            club_id,
        })
    }
}

/// Client `0x016C`: move mastery between two club sets with UCIM chips
/// (`channel.cpp:9722-9728`: `chip_typeid:u32, clubset[2]:i32, qntd:u32`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailWorkshopTransfer {
    /// The chip's catalog id.
    pub chip_type_id: u32,
    /// The set giving mastery.
    pub from_club_id: u32,
    /// The set receiving it.
    pub to_club_id: u32,
    /// Chips spent.
    pub chips: u32,
}

impl DecodePacket for RetailWorkshopTransfer {
    const OPCODE: u16 = 0x016C;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let chip_type_id = reader.u32_le()?;
        let from_club_id = reader.u32_le()?;
        let to_club_id = reader.u32_le()?;
        let chips = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("mastery transfer has trailing bytes"));
        }
        Ok(Self {
            chip_type_id,
            from_club_id,
            to_club_id,
            chips,
        })
    }
}

/// SuperSS-Dev's default refusal codes for the workshop tools (`channel.cpp:9900`, `:10037`,
/// `:11126`).
pub mod tool_refusal {
    /// `0x0245`: the mastery transfer failed.
    pub const TRANSFER: u32 = 0x0530_0100;
    /// `0x0246`: the recovery failed.
    pub const RECOVER: u32 = 0x0530_0150;
    /// `0x0247`: the reset failed.
    pub const RESET: u32 = 0x0530_0500;
}

/// Server `0x0245`: `0:u32` after a mastery transfer, else the error code
/// (`channel.cpp:9887-9891`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailMasteryTransferResult {
    /// Zero, or the error code.
    pub status: u32,
}

impl EncodePacket for RetailMasteryTransferResult {
    const OPCODE: u16 = 0x0245;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(self.status);
        Ok(())
    }
}

/// Server `0x0246`: `0:u32` after a recovery, else the error code (`channel.cpp:10024-10028`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRecoveryResult {
    /// Zero, or the error code.
    pub status: u32,
}

impl EncodePacket for RetailRecoveryResult {
    const OPCODE: u16 = 0x0246;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(self.status);
        Ok(())
    }
}

/// Server `0x0247`: the reset set (`channel.cpp:11110-11116`), or an error code alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailClubSetResetResult {
    /// `0:u32, typeid:u32, id:i32`.
    Reset {
        /// Club set catalog id.
        type_id: u32,
        /// Club set inventory id.
        club_id: u32,
    },
    /// Error code alone.
    Refused(u32),
}

impl EncodePacket for RetailClubSetResetResult {
    const OPCODE: u16 = 0x0247;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Reset { type_id, club_id } => {
                writer.u32_le(0);
                writer.u32_le(*type_id);
                writer.u32_le(*club_id);
            }
            Self::Refused(code) => writer.u32_le(*code),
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

    #[test]
    fn rank_up_replies_and_multi_entry_updates_encode() {
        let profile = CompatibilityProfile::US_852;
        let words = |values: &[u32]| {
            values
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<_>>()
        };
        let body = |payload: zeroize::Zeroizing<Vec<u8>>| payload.to_vec();
        assert_eq!(
            body(
                encode_packet_payload(
                    &RetailWorkshopRanked::Ranked {
                        stat: 2,
                        club_id: 9
                    },
                    &profile
                )
                .expect("encodes")
            ),
            words(&[0, 2, 9])
        );
        assert!(
            body(encode_packet_payload(&RetailWorkshopTransformOffer, &profile).expect("encodes"))
                .is_empty()
        );
        assert_eq!(
            body(
                encode_packet_payload(
                    &RetailWorkshopTransformed::Transformed {
                        type_id: 0x1000_005d,
                        club_id: 10
                    },
                    &profile
                )
                .expect("encodes")
            ),
            words(&[0, 0x1000_005d, 10])
        );
        assert_eq!(
            body(
                encode_packet_payload(
                    &RetailWorkshopTransformDeclined::Refused(rank_refusal::DECLINE),
                    &profile
                )
                .expect("encodes")
            ),
            words(&[0x0530_0400])
        );
        let status = RetailClubWorkshopStatus {
            status_date_unix_time: 0,
            type_id: 0x1000_0001,
            club_id: 9,
            stats: [0; 5],
            mastery: 0,
            level: 0,
            rank: 1,
            recovery: 0,
        };
        let update = body(
            encode_packet_payload(
                &RetailClubItemsUpdate {
                    unix_time: 1,
                    entries: vec![
                        RetailClubItemEntry::Item {
                            type_id: 0x7c80_0001,
                            id: 4,
                            before: 2,
                            after: 1,
                        },
                        RetailClubItemEntry::Workshop(status),
                    ],
                },
                &profile,
            )
            .expect("encodes"),
        );
        assert_eq!(update.len(), 8 + 50 + 73);
        assert_eq!(&update[4..8], &2_u32.to_le_bytes());
        assert_eq!(update[8 + 50], 0xCC);
    }

    #[test]
    fn workshop_tool_requests_decode() {
        let mut body = 0x1a00_0210_u32.to_le_bytes().to_vec();
        body.extend_from_slice(&9_u32.to_le_bytes());
        assert_eq!(
            RetailWorkshopItemUse::decode_body(&body).expect("decodes"),
            RetailWorkshopItemUse {
                item_type_id: 0x1a00_0210,
                club_id: 9
            }
        );
        let mut payload = 0x1a00_0211_u32.to_le_bytes().to_vec();
        for value in [9_u32, 10, 2] {
            payload.extend_from_slice(&value.to_le_bytes());
        }
        let mut reader = PacketReader::new(
            &payload,
            Direction::ClientToServer,
            ServiceKind::Game,
            Some(0x016C),
        );
        assert_eq!(
            RetailWorkshopTransfer::decode(&mut reader, &CompatibilityProfile::US_852)
                .expect("decodes"),
            RetailWorkshopTransfer {
                chip_type_id: 0x1a00_0211,
                from_club_id: 9,
                to_club_id: 10,
                chips: 2
            }
        );
    }

    #[test]
    fn a_stats_entry_is_fifty_bytes_with_its_levels_first() {
        let body = encode_packet_payload(
            &RetailClubItemsUpdate {
                unix_time: 0,
                entries: vec![RetailClubItemEntry::Stats {
                    type_id: 1,
                    id: 2,
                    stats: [3, 0, 0, 0, 0],
                }],
            },
            &CompatibilityProfile::US_852,
        )
        .expect("encodes");
        assert_eq!(body.len(), 8 + 50);
        assert_eq!(body[8], 0xC9);
        assert_eq!(&body[8 + 25..8 + 27], &3_u16.to_le_bytes());
    }
}
