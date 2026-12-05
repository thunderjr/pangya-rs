//! Reference-derived U.S. 852 achievement packets.
//!
//! Layouts are PacketDoc's (`gameservice/client/0157.ksy`, `gameservice/server/021d.ksy`,
//! `021e.ksy`, `0220.ksy`, `022c.ksy`, `022d.ksy`, `022e.ksy`). Field meanings and status values
//! are SuperSS-Dev's (`Game Server/UTIL/mgr_achievement.cpp:296-420`,
//! `Game Server/UTIL/sys_achievement.cpp:205-247`, `Game Server/PACKET/packet_func_sv.cpp:3627-3678`).
//! hsreina/pangya-server answers `0x0157` with a captured `0x022D` then `0x022C {0}`
//! (`src/Server/Game/GameServer.pas:1359-1387`, `bin/data/achievements.dbg`).

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter, RetailQuestObjective,
};

/// Counters per `0x021D` packet, PacketDoc `server/021d.ksy`.
pub const RETAIL_COUNTERS_PER_PACKET: usize = 300;
/// Groups per `0x021E` packet, PacketDoc `server/021e.ksy`.
pub const RETAIL_ACHIEVEMENT_GROUPS_PER_PACKET: usize = 18;
/// Groups per `0x022D` packet, PacketDoc `server/022d.ksy`.
pub const RETAIL_ACHIEVEMENT_PROGRESS_PER_PACKET: usize = 20;

/// SuperSS-Dev `AchievementInfo::ACHIEVEMENT_STATUS` (`TYPE/pangya_game_st.h:1559-1564`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailAchievementStatus {
    /// `1`: a daily quest offered but not accepted.
    Pending = 1,
    /// `3`: an accepted daily quest or an unfinished achievement.
    Active = 3,
    /// `4`: every objective cleared.
    Concluded = 4,
}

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

/// Client `0x0157`: the achievement window asks for one player's progress.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailAchievementStatusRequest {
    /// Player whose achievements are shown; usually the requester.
    pub user_id: u32,
}

impl DecodePacket for RetailAchievementStatusRequest {
    const OPCODE: u16 = 0x0157;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let user_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("achievement request has trailing bytes"));
        }
        Ok(Self { user_id })
    }
}

impl EncodePacket for RetailAchievementStatusRequest {
    const OPCODE: u16 = 0x0157;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.user_id);
        Ok(())
    }
}

/// One progress counter (`CounterItemInfo`): `active:u8 (1), typeid, id, value`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCounter {
    /// Counter (`CounterItem.iff`) catalog id.
    pub type_id: u32,
    /// Per-player counter id.
    pub id: u32,
    /// Current value.
    pub value: u32,
}

/// Counter list, server opcode `0x021D`, sent at login.
///
/// `0:u32, pending:u32, count:u32`, then `count` counters; `pending` is this packet's count plus
/// every later packet's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailCounterList {
    /// Counters in this packet and the ones after it.
    pub pending: u32,
    /// This packet's counters.
    pub counters: Vec<RetailCounter>,
}

impl RetailCounterList {
    /// Splits counters into the packets the client expects; always at least one.
    #[must_use]
    pub fn split(counters: Vec<RetailCounter>) -> Vec<Self> {
        split_pending(counters, RETAIL_COUNTERS_PER_PACKET)
            .into_iter()
            .map(|(pending, counters)| Self { pending, counters })
            .collect()
    }
}

impl EncodePacket for RetailCounterList {
    const OPCODE: u16 = 0x021D;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(0);
        writer.u32_le(self.pending);
        count(writer, self.counters.len(), "counters")?;
        for counter in &self.counters {
            writer.u8(1);
            writer.u32_le(counter.type_id);
            writer.u32_le(counter.id);
            writer.u32_le(counter.value);
        }
        Ok(())
    }
}

/// One achievement or quest with its objectives, as `0x021E`, `0x0220` and `0x0226` carry it:
/// `active:u8 (1), typeid, id, status, count`, then per objective `stuff typeid, counter typeid,
/// counter id, clear time`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailAchievementGroup {
    /// Achievement (`Achievement.iff`) or quest (`QuestItem.iff`) catalog id.
    pub type_id: u32,
    /// Per-player id.
    pub id: u32,
    /// Status.
    pub status: RetailAchievementStatus,
    /// Objectives with their counters; a zero counter typeid and id means none yet.
    pub objectives: Vec<RetailQuestObjective>,
}

impl RetailAchievementGroup {
    fn encode_body(&self, writer: &mut PacketWriter) -> Result<(), PacketEncodeError> {
        writer.u8(1);
        writer.u32_le(self.type_id);
        writer.u32_le(self.id);
        writer.u32_le(self.status as u32);
        count(writer, self.objectives.len(), "achievement objectives")?;
        for objective in &self.objectives {
            writer.u32_le(objective.objective_type_id);
            writer.u32_le(objective.counter_type_id);
            writer.u32_le(objective.counter_id);
            writer.u32_le(objective.cleared_at);
        }
        Ok(())
    }
}

/// Achievement list, server opcode `0x021E`, sent at login after `0x021D`.
///
/// `0:u32, pending:u32, count:u32`, then `count` groups.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailAchievementList {
    /// Groups in this packet and the ones after it.
    pub pending: u32,
    /// This packet's groups.
    pub groups: Vec<RetailAchievementGroup>,
}

impl RetailAchievementList {
    /// Splits groups into the packets the client expects; always at least one.
    #[must_use]
    pub fn split(groups: Vec<RetailAchievementGroup>) -> Vec<Self> {
        split_pending(groups, RETAIL_ACHIEVEMENT_GROUPS_PER_PACKET)
            .into_iter()
            .map(|(pending, groups)| Self { pending, groups })
            .collect()
    }
}

impl EncodePacket for RetailAchievementList {
    const OPCODE: u16 = 0x021E;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(0);
        writer.u32_le(self.pending);
        count(writer, self.groups.len(), "achievement groups")?;
        for group in &self.groups {
            group.encode_body(writer)?;
        }
        Ok(())
    }
}

/// Changed achievements, server opcode `0x0220`, after `0x022E`: `0:u32, count:u32`, groups.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailAchievementUpdate {
    /// Every achievement or quest an objective cleared in.
    pub groups: Vec<RetailAchievementGroup>,
}

impl EncodePacket for RetailAchievementUpdate {
    const OPCODE: u16 = 0x0220;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(0);
        count(writer, self.groups.len(), "achievement groups")?;
        for group in &self.groups {
            group.encode_body(writer)?;
        }
        Ok(())
    }
}

/// One cleared objective in `0x022E`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailClearedObjective {
    /// Achievement or quest catalog id.
    pub type_id: u32,
    /// Objective (`QuestStuff.iff`) catalog id.
    pub objective_type_id: u32,
}

/// Objectives cleared, server opcode `0x022E`: `count:u32`, then `typeid, stuff typeid` pairs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailObjectivesCleared {
    /// Cleared objectives.
    pub cleared: Vec<RetailClearedObjective>,
}

impl EncodePacket for RetailObjectivesCleared {
    const OPCODE: u16 = 0x022E;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        count(writer, self.cleared.len(), "cleared objectives")?;
        for cleared in &self.cleared {
            writer.u32_le(cleared.type_id);
            writer.u32_le(cleared.objective_type_id);
        }
        Ok(())
    }
}

/// One objective in `0x022D`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailObjectiveProgress {
    /// Objective (`QuestStuff.iff`) catalog id.
    pub objective_type_id: u32,
    /// Its counter's value.
    pub value: u32,
    /// Unix time it cleared, zero when not.
    pub cleared_at: u32,
}

/// One achievement in `0x022D`: `typeid, id, count`, objectives.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailAchievementProgress {
    /// Achievement catalog id.
    pub type_id: u32,
    /// Per-player id.
    pub id: u32,
    /// Objectives.
    pub objectives: Vec<RetailObjectiveProgress>,
}

/// Achievement window data, server opcode `0x022D`: `0:u32, pending:u32, count:u32`, groups.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailAchievementProgressList {
    /// Achievements in this packet and the ones after it.
    pub pending: u32,
    /// This packet's achievements.
    pub achievements: Vec<RetailAchievementProgress>,
}

impl RetailAchievementProgressList {
    /// Splits achievements into packets. An empty list is no packet, as SuperSS-Dev sends only
    /// `0x022C` then (`mgr_achievement.cpp:322-351`).
    #[must_use]
    pub fn split(achievements: Vec<RetailAchievementProgress>) -> Vec<Self> {
        if achievements.is_empty() {
            return Vec::new();
        }
        split_pending(achievements, RETAIL_ACHIEVEMENT_PROGRESS_PER_PACKET)
            .into_iter()
            .map(|(pending, achievements)| Self {
                pending,
                achievements,
            })
            .collect()
    }
}

impl EncodePacket for RetailAchievementProgressList {
    const OPCODE: u16 = 0x022D;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(0);
        writer.u32_le(self.pending);
        count(writer, self.achievements.len(), "achievements")?;
        for achievement in &self.achievements {
            writer.u32_le(achievement.type_id);
            writer.u32_le(achievement.id);
            count(
                writer,
                achievement.objectives.len(),
                "achievement objectives",
            )?;
            for objective in &achievement.objectives {
                writer.u32_le(objective.objective_type_id);
                writer.u32_le(objective.value);
                writer.u32_le(objective.cleared_at);
            }
        }
        Ok(())
    }
}

/// End of the achievement window data, server opcode `0x022C`: `0` opens the window, `1` is
/// SuperSS-Dev's error (`packet_func_sv.cpp:3665-3676`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailAchievementStatusResult {
    /// Result code.
    pub status: u32,
}

impl EncodePacket for RetailAchievementStatusResult {
    const OPCODE: u16 = 0x022C;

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

/// Splits entries into `(pending, chunk)` pairs, always at least one.
fn split_pending<T>(entries: Vec<T>, per_packet: usize) -> Vec<(u32, Vec<T>)> {
    let total = entries.len();
    let mut chunks = Vec::new();
    let mut rest = entries.into_iter().peekable();
    let mut remaining = total;
    loop {
        let chunk: Vec<T> = rest.by_ref().take(per_packet).collect();
        let len = chunk.len();
        chunks.push((u32::try_from(remaining).unwrap_or(u32::MAX), chunk));
        remaining -= len;
        if rest.peek().is_none() {
            break;
        }
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode_packet_payload;

    fn body<T: EncodePacket>(packet: &T) -> Vec<u8> {
        encode_packet_payload(packet, &CompatibilityProfile::US_852)
            .expect("encodes")
            .to_vec()
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    #[test]
    fn status_request_reads_the_user_id() {
        let payload = 0x0001_291a_u32.to_le_bytes();
        let mut reader = PacketReader::new(
            &payload,
            crate::Direction::ClientToServer,
            crate::ServiceKind::Game,
            Some(0x0157),
        );
        let request =
            RetailAchievementStatusRequest::decode(&mut reader, &CompatibilityProfile::US_852)
                .expect("decodes");
        assert_eq!(request.user_id, 0x0001_291a);
    }

    #[test]
    fn status_request_refuses_trailing_bytes() {
        let payload = [1, 0, 0, 0, 0];
        let mut reader = PacketReader::new(
            &payload,
            crate::Direction::ClientToServer,
            crate::ServiceKind::Game,
            Some(0x0157),
        );
        assert!(
            RetailAchievementStatusRequest::decode(&mut reader, &CompatibilityProfile::US_852)
                .is_err()
        );
    }

    #[test]
    fn counter_list_writes_thirteen_byte_entries() {
        let packet = RetailCounterList {
            pending: 2,
            counters: vec![RetailCounter {
                type_id: 0x6c40_0004,
                id: 7,
                value: 3,
            }],
        };
        let mut expected = words(&[0, 2, 1]);
        expected.push(1);
        expected.extend(words(&[0x6c40_0004, 7, 3]));
        assert_eq!(body(&packet), expected);
    }

    #[test]
    fn achievement_list_matches_the_group_layout() {
        let packet = RetailAchievementList {
            pending: 1,
            groups: vec![RetailAchievementGroup {
                type_id: 0x4c00_0001,
                id: 9,
                status: RetailAchievementStatus::Active,
                objectives: vec![RetailQuestObjective {
                    objective_type_id: 0x7480_02c4,
                    counter_type_id: 0x6c40_0004,
                    counter_id: 11,
                    cleared_at: 0,
                }],
            }],
        };
        let mut expected = words(&[0, 1, 1]);
        expected.push(1);
        expected.extend(words(&[
            0x4c00_0001,
            9,
            3,
            1,
            0x7480_02c4,
            0x6c40_0004,
            11,
            0,
        ]));
        assert_eq!(body(&packet), expected);
    }

    #[test]
    fn update_omits_the_pending_count() {
        let packet = RetailAchievementUpdate {
            groups: vec![RetailAchievementGroup {
                type_id: 0x4c00_0001,
                id: 9,
                status: RetailAchievementStatus::Concluded,
                objectives: Vec::new(),
            }],
        };
        let mut expected = words(&[0, 1]);
        expected.push(1);
        expected.extend(words(&[0x4c00_0001, 9, 4, 0]));
        assert_eq!(body(&packet), expected);
    }

    #[test]
    fn cleared_objectives_are_pairs() {
        let packet = RetailObjectivesCleared {
            cleared: vec![RetailClearedObjective {
                type_id: 0x4c00_0001,
                objective_type_id: 0x7480_02bc,
            }],
        };
        assert_eq!(body(&packet), words(&[1, 0x4c00_0001, 0x7480_02bc]));
    }

    /// The first group of hsreina/pangya-server's captured `0x022D`
    /// (`bin/data/achievements.dbg`): 200 achievements, the first with nine objectives.
    #[test]
    fn progress_matches_the_captured_reply_head() {
        let objectives = (0x7480_02bc..=0x7480_02c4)
            .rev()
            .map(|objective_type_id| RetailObjectiveProgress {
                objective_type_id,
                value: 0,
                cleared_at: 0,
            })
            .collect();
        let packet = RetailAchievementProgressList {
            pending: 200,
            achievements: vec![RetailAchievementProgress {
                type_id: 0x4c00_0001,
                id: 76058,
                objectives,
            }],
        };
        let encoded = body(&packet);
        let mut expected = words(&[0, 200, 1, 0x4c00_0001, 76058, 9]);
        for objective in (0x7480_02bc..=0x7480_02c4_u32).rev() {
            expected.extend(words(&[objective, 0, 0]));
        }
        assert_eq!(encoded, expected);
    }

    #[test]
    fn result_is_the_status_word() {
        assert_eq!(
            body(&RetailAchievementStatusResult { status: 1 }),
            words(&[1])
        );
    }

    #[test]
    fn split_counts_down_pending_and_never_returns_nothing() {
        let chunks = RetailAchievementList::split(
            (0..40)
                .map(|id| RetailAchievementGroup {
                    type_id: 0x4c00_0001,
                    id,
                    status: RetailAchievementStatus::Active,
                    objectives: Vec::new(),
                })
                .collect(),
        );
        let shape: Vec<(u32, usize)> = chunks
            .iter()
            .map(|chunk| (chunk.pending, chunk.groups.len()))
            .collect();
        assert_eq!(shape, vec![(40, 18), (22, 18), (4, 4)]);
        assert_eq!(RetailCounterList::split(Vec::new()).len(), 1);
        assert!(RetailAchievementProgressList::split(Vec::new()).is_empty());
    }
}
