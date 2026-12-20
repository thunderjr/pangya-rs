//! Reference-derived U.S. 852 daily quest packets.
//!
//! Layouts are PacketDoc's (`gameservice/client/0151.ksy`-`0154.ksy`,
//! `gameservice/server/0225.ksy`-`0228.ksy`, `0216.ksy`). Status codes and the response order are
//! SuperSS-Dev's (`Game Server/UTIL/mgr_daily_quest.cpp`, `Game Server/PACKET/packet_func_sv.cpp`
//! `pacote225`-`pacote228`). hsreina/pangya-server's captured replies
//! (`src/Server/Game/GameServer.pas:1396-1594`) match both byte for byte in shape.

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

/// Most quest ids one client request may carry.
pub const MAX_RETAIL_QUEST_IDS: usize = 16;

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

fn count(
    writer: &mut PacketWriter,
    len: usize,
    field: &'static str,
) -> Result<(), PacketEncodeError> {
    let value = u32::try_from(len).map_err(|_| PacketEncodeError::Invalid { field })?;
    writer.u32_le(value);
    Ok(())
}

/// Which quest request a list of ids belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailQuestAction {
    /// Client `0x0152`, answered by `0x0226`.
    Accept,
    /// Client `0x0153`, answered by `0x0227`.
    Submit,
    /// Client `0x0154`, answered by `0x0228`.
    Dismiss,
}

impl RetailQuestAction {
    /// Client opcode of this request.
    #[must_use]
    pub const fn request_opcode(self) -> u16 {
        match self {
            Self::Accept => 0x0152,
            Self::Submit => 0x0153,
            Self::Dismiss => 0x0154,
        }
    }

    /// Resolves a client opcode.
    #[must_use]
    pub const fn from_request_opcode(opcode: u16) -> Option<Self> {
        match opcode {
            0x0152 => Some(Self::Accept),
            0x0153 => Some(Self::Submit),
            0x0154 => Some(Self::Dismiss),
            _ => None,
        }
    }
}

/// Client `0x0152`/`0x0153`/`0x0154` body: a `u32` count then that many quest status ids.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailQuestIds {
    /// Quest status ids.
    pub ids: Vec<u32>,
}

impl RetailQuestIds {
    /// Decodes the shared body.
    ///
    /// # Errors
    /// Rejects a zero or oversized count, truncation and trailing bytes.
    pub fn decode_body(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let count = usize::try_from(reader.u32_le()?)
            .map_err(|_| reader.invalid("quest count does not fit"))?;
        // SuperSS-Dev refuses a zero count (`mgr_daily_quest.cpp:140`, `213`, `286`).
        if count == 0 || count > MAX_RETAIL_QUEST_IDS {
            return Err(reader.invalid("quest count out of range"));
        }
        let ids = (0..count)
            .map(|_| reader.u32_le())
            .collect::<Result<Vec<_>, _>>()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("quest request has trailing bytes"));
        }
        Ok(Self { ids })
    }

    /// Encodes the shared body.
    pub fn encode_body(&self, writer: &mut PacketWriter) {
        writer.u32_le(u32::try_from(self.ids.len()).unwrap_or(u32::MAX));
        for id in &self.ids {
            writer.u32_le(*id);
        }
    }
}

macro_rules! quest_request {
    ($name:ident, $opcode:literal, $doc:literal) => {
        #[doc = $doc]
        #[derive(Clone, Debug, Eq, PartialEq)]
        pub struct $name(pub RetailQuestIds);

        impl DecodePacket for $name {
            const OPCODE: u16 = $opcode;

            fn decode(
                reader: &mut PacketReader<'_>,
                profile: &CompatibilityProfile,
            ) -> Result<Self, PacketDecodeError> {
                RetailQuestIds::decode_body(reader, profile).map(Self)
            }
        }

        impl EncodePacket for $name {
            const OPCODE: u16 = $opcode;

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
    };
}

quest_request!(
    RetailQuestAccept,
    0x0152,
    "Client `0x0152`: accept the offered quests."
);
quest_request!(
    RetailQuestSubmit,
    0x0153,
    "Client `0x0153`: claim the reward of completed quests."
);
quest_request!(
    RetailQuestDismiss,
    0x0154,
    "Client `0x0154`: dismiss quests."
);

/// One `0x0216` change of subtype `0x02`: an item, achievement, quest or counter value.
///
/// SuperSS-Dev writes `2:u8, typeid:u32, id:u32, flag:u32, before:u32, after:u32, delta:u32`
/// then 25 zero bytes (`mgr_daily_quest.cpp:91-98`); PacketDoc's
/// `status_change_02_items_achievements_quests` is the same 49-byte entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailStatusChange {
    /// Catalog id.
    pub type_id: u32,
    /// Per-player id.
    pub id: u32,
    /// Value before.
    pub before: u32,
    /// Value after.
    pub after: u32,
    /// Signed change.
    pub delta: i32,
    /// The item's `flag_time`: `2` for a timed item, whose `after` is then its end as Unix
    /// seconds and `delta` its hours (SuperSS-Dev `item_manager.cpp:3334-3359`); zero otherwise.
    pub flag_time: u32,
}

/// User status update, server opcode `0x0216`, carrying subtype-`0x02` changes only.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailStatusUpdate {
    /// UTC Unix time truncated to the wire's four-byte field.
    pub status_date_unix_time: u32,
    /// Changes, possibly none.
    pub changes: Vec<RetailStatusChange>,
}

impl EncodePacket for RetailStatusUpdate {
    const OPCODE: u16 = 0x0216;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.status_date_unix_time);
        count(writer, self.changes.len(), "status changes")?;
        for change in &self.changes {
            writer.u8(0x02);
            writer.u32_le(change.type_id);
            writer.u32_le(change.id);
            writer.u32_le(change.flag_time);
            writer.u32_le(change.before);
            writer.u32_le(change.after);
            writer.u32_le(u32::from_le_bytes(change.delta.to_le_bytes()));
            writer.bytes(&[0; 25]);
        }
        Ok(())
    }
}

/// Daily quest status, server opcode `0x0225`.
///
/// `0:u32, refreshed:u32, accepted:u32, count:u32, typeid[count], removed:u32, id[removed]`
/// (SuperSS-Dev `pacote225`, `packet_func_sv.cpp:5914-5938`; PacketDoc `server/0225.ksy`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailQuestStatus {
    /// Unix time the player last received a lineup.
    pub refreshed_at: u32,
    /// Unix time the player last accepted a quest, zero when never.
    pub accepted_at: u32,
    /// Today's quest catalog ids.
    pub lineup: Vec<u32>,
    /// Quest status ids removed since the last lineup.
    pub removed: Vec<u32>,
}

impl EncodePacket for RetailQuestStatus {
    const OPCODE: u16 = 0x0225;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(0);
        writer.u32_le(self.refreshed_at);
        writer.u32_le(self.accepted_at);
        count(writer, self.lineup.len(), "quest lineup")?;
        for id in &self.lineup {
            writer.u32_le(*id);
        }
        count(writer, self.removed.len(), "removed quests")?;
        for id in &self.removed {
            writer.u32_le(*id);
        }
        Ok(())
    }
}

/// One objective of an accepted quest in `0x0226`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailQuestObjective {
    /// Objective (`QuestStuff.iff`) catalog id.
    pub objective_type_id: u32,
    /// Counter (`CounterItem.iff`) catalog id.
    pub counter_type_id: u32,
    /// Per-player counter id.
    pub counter_id: u32,
    /// Unix time the objective cleared, zero when not.
    pub cleared_at: u32,
}

/// One accepted quest in `0x0226`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailAcceptedQuest {
    /// Quest catalog id.
    pub type_id: u32,
    /// Quest status id.
    pub id: u32,
    /// Objectives with their counters.
    pub objectives: Vec<RetailQuestObjective>,
}

/// Quest accept result, server opcode `0x0226`.
///
/// Success is `0:u32, count:u32`, then per quest `active:u8 (1), typeid, id, status (3),
/// objectives:u32`, then per objective `stuff typeid, counter typeid, counter id, clear time`
/// (SuperSS-Dev `pacote226`, `packet_func_sv.cpp:5941-5977`; PacketDoc `server/0226.ksy`).
/// SuperSS-Dev omits the count when nothing was accepted; this server writes the documented
/// zero. A refusal is `1:u32, 0:u32`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetailQuestAccepted {
    /// The listed quests are now active.
    Accepted(Vec<RetailAcceptedQuest>),
    /// Nothing changed.
    Refused,
}

impl EncodePacket for RetailQuestAccepted {
    const OPCODE: u16 = 0x0226;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match self {
            Self::Accepted(quests) => {
                writer.u32_le(0);
                count(writer, quests.len(), "accepted quests")?;
                for quest in quests {
                    writer.u8(1);
                    writer.u32_le(quest.type_id);
                    writer.u32_le(quest.id);
                    writer.u32_le(3);
                    count(writer, quest.objectives.len(), "quest objectives")?;
                    for objective in &quest.objectives {
                        writer.u32_le(objective.objective_type_id);
                        writer.u32_le(objective.counter_type_id);
                        writer.u32_le(objective.counter_id);
                        writer.u32_le(objective.cleared_at);
                    }
                }
            }
            Self::Refused => {
                writer.u32_le(1);
                writer.u32_le(0);
            }
        }
        Ok(())
    }
}

/// Submit (`0x0227`) or dismiss (`0x0228`) result: `status:u32, count:u32, id[count]`
/// (SuperSS-Dev `pacote227`/`pacote228`, `packet_func_sv.cpp:5980-6013`).
///
/// SuperSS-Dev's dismiss refusal is the status alone; its submit refusal also writes a zero
/// count. This server always writes the count, PacketDoc's documented shape.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailQuestIdsResult {
    /// [`RetailQuestAction::Submit`] or [`RetailQuestAction::Dismiss`].
    pub action: RetailQuestAction,
    /// `0` on success, else a refusal code.
    pub status: u32,
    /// Affected quest status ids.
    pub ids: Vec<u32>,
}

impl RetailQuestIdsResult {
    /// SuperSS-Dev's generic submit refusal (`mgr_daily_quest.cpp:405`), decimal in the source.
    pub const SUBMIT_FAILED: u32 = 500_050;
    /// SuperSS-Dev's dismiss refusal (`mgr_daily_quest.cpp:193`).
    pub const DISMISS_FAILED: u32 = 1;

    /// Server opcode for this result.
    #[must_use]
    pub const fn opcode(&self) -> u16 {
        match self.action {
            RetailQuestAction::Submit => 0x0227,
            _ => 0x0228,
        }
    }

    /// Encodes the body; the opcode comes from [`Self::opcode`].
    ///
    /// # Errors
    /// Rejects a non-U.S. 852 profile or an oversized list.
    pub fn encode_body(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.status);
        count(writer, self.ids.len(), "quest ids")?;
        for id in &self.ids {
            writer.u32_le(*id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceKind, decode_packet_payload, encode_packet_payload};

    const PROFILE: CompatibilityProfile = CompatibilityProfile::US_852;

    /// hsreina's captured `0x0152` (`GameServer.pas:1439-1442`).
    #[test]
    fn accept_request_decodes_the_captured_body() {
        let body = [
            0x03, 0, 0, 0, 0xa2, 0x6f, 0xe0, 0x02, 0xa3, 0x6f, 0xe0, 0x02, 0xa4, 0x6f, 0xe0, 0x02,
        ];
        let request =
            decode_packet_payload::<RetailQuestAccept>(&body, &PROFILE, ServiceKind::Game)
                .expect("decode");
        assert_eq!(request.0.ids, vec![0x02e0_6fa2, 0x02e0_6fa3, 0x02e0_6fa4]);
        assert!(
            decode_packet_payload::<RetailQuestDismiss>(&[0, 0, 0, 0], &PROFILE, ServiceKind::Game)
                .is_err()
        );
        assert!(
            decode_packet_payload::<RetailQuestSubmit>(&body[..15], &PROFILE, ServiceKind::Game)
                .is_err()
        );
    }

    /// hsreina's captured `0x0225` (`GameServer.pas:1590-1592`).
    #[test]
    fn quest_status_matches_the_captured_reply() {
        let bytes = encode_packet_payload(
            &RetailQuestStatus {
                refreshed_at: 0x5676_6000,
                accepted_at: 0x542e_22cd,
                lineup: vec![0x7800_0056, 0x7800_00bb, 0x7800_00ae],
                removed: vec![0x02d8_7b50, 0x02d8_7b51, 0x02d8_7b52],
            },
            &PROFILE,
        )
        .expect("encode");
        let captured = [
            0x00, 0x00, 0x00, 0x00, 0x00, 0x60, 0x76, 0x56, 0xcd, 0x22, 0x2e, 0x54, 0x03, 0x00,
            0x00, 0x00, 0x56, 0x00, 0x00, 0x78, 0xbb, 0x00, 0x00, 0x78, 0xae, 0x00, 0x00, 0x78,
            0x03, 0x00, 0x00, 0x00, 0x50, 0x7b, 0xd8, 0x02, 0x51, 0x7b, 0xd8, 0x02, 0x52, 0x7b,
            0xd8, 0x02,
        ];
        assert_eq!(bytes.to_vec(), captured.to_vec());
    }

    /// hsreina's captured `0x0226` first entry (`GameServer.pas:1464-1469`).
    #[test]
    fn quest_accepted_matches_the_captured_entry() {
        let bytes = encode_packet_payload(
            &RetailQuestAccepted::Accepted(vec![RetailAcceptedQuest {
                type_id: 0x7800_0056,
                id: 0x02e0_6fa2,
                objectives: vec![RetailQuestObjective {
                    objective_type_id: 0x7480_0122,
                    counter_type_id: 0x6c40_000a,
                    counter_id: 0x03f1_c916,
                    cleared_at: 0,
                }],
            }]),
            &PROFILE,
        )
        .expect("encode");
        let captured = [
            0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x56, 0x00, 0x00, 0x78, 0xa2,
            0x6f, 0xe0, 0x02, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x22, 0x01, 0x80,
            0x74, 0x0a, 0x00, 0x40, 0x6c, 0x16, 0xc9, 0xf1, 0x03, 0x00, 0x00, 0x00, 0x00,
        ];
        assert_eq!(bytes.to_vec(), captured.to_vec());
        assert_eq!(
            encode_packet_payload(&RetailQuestAccepted::Refused, &PROFILE)
                .expect("refused")
                .to_vec(),
            vec![1, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    /// hsreina's captured `0x0216` quest add entry (`GameServer.pas:1563-1572`).
    #[test]
    fn status_update_matches_the_captured_quest_entry() {
        let bytes = encode_packet_payload(
            &RetailStatusUpdate {
                status_date_unix_time: 0x5677_6283,
                changes: vec![RetailStatusChange {
                    flag_time: 0,
                    type_id: 0x7800_0056,
                    id: 0x02e0_6fa2,
                    before: 0,
                    after: 1,
                    delta: 1,
                }],
            },
            &PROFILE,
        )
        .expect("encode");
        let mut captured = vec![0x83, 0x62, 0x77, 0x56, 1, 0, 0, 0, 0x02];
        captured.extend_from_slice(&[0x56, 0, 0, 0x78, 0xa2, 0x6f, 0xe0, 0x02]);
        captured.extend_from_slice(&[0; 8]);
        captured.extend_from_slice(&[1, 0, 0, 0, 1, 0, 0, 0]);
        captured.extend_from_slice(&[0; 25]);
        assert_eq!(bytes.to_vec(), captured);
    }

    #[test]
    fn ids_result_selects_the_opcode() {
        let result = RetailQuestIdsResult {
            action: RetailQuestAction::Dismiss,
            status: 0,
            ids: vec![7],
        };
        let mut writer = PacketWriter::default();
        result.encode_body(&mut writer, &PROFILE).expect("encode");
        assert_eq!(result.opcode(), 0x0228);
        assert_eq!(
            writer.into_inner(),
            vec![0, 0, 0, 0, 1, 0, 0, 0, 7, 0, 0, 0]
        );
    }
}
