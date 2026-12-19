//! U.S. 852 Grand Prix event mode (issue #16): the lobby the client's Grand Prix menu opens.
//!
//! SuperSS-Dev `channel::enterLobbyGrandPrix` / `leaveLobbyGrandPrix`
//! (`Game Server/GAME/channel.cpp:527-604`) answer the lobby requests; entering a Grand Prix room
//! (`requestEnterRoomGrandPrix`, `:4355-4610`) builds a room against AI opponents, which this
//! server does not do yet, so it refuses with SuperSS-Dev's default code instead.

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

/// Client `0x0176`, empty: enter the Grand Prix lobby (`channel.cpp:1341`).
pub const RETAIL_GRAND_PRIX_ENTER_LOBBY: u16 = 0x0176;
/// Client `0x0177`, empty: leave the Grand Prix lobby (`channel.cpp:1358`).
pub const RETAIL_GRAND_PRIX_LEAVE_LOBBY: u16 = 0x0177;
/// Client `0x017A`: leave a Grand Prix room (`channel.cpp:4612-4640`:
/// `opt:u8, room:i16, key[16]`). With no Grand Prix room it changes nothing and has no reply.
pub const RETAIL_GRAND_PRIX_LEAVE_ROOM: u16 = 0x017A;
/// SuperSS-Dev's default `0x0253` refusal (`channel.cpp:4606`).
pub const GRAND_PRIX_ROOM_REFUSED: u32 = 0x0670_0000;

/// Client `0x0179`: enter a Grand Prix event (`channel.cpp:4362`; PacketDoc
/// `client/0179.ksy`: one `u32` event number).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailGrandPrixEnterRoom {
    /// The Grand Prix event's catalog id.
    pub event_type_id: u32,
}

impl DecodePacket for RetailGrandPrixEnterRoom {
    const OPCODE: u16 = 0x0179;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let event_type_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("Grand Prix room request has trailing bytes"));
        }
        Ok(Self { event_type_id })
    }
}

/// Server `0x0250`: the Grand Prix lobby opened (`channel.cpp:542-568`): status, the active
/// event-type count and types (none beyond the always-on type 0), the player's cleared events
/// as `GrandPrixClear { typeid, position }` pairs, then the player's average score.
#[derive(Clone, Debug, PartialEq)]
pub struct RetailGrandPrixLobbyJoined {
    /// The player's clears: event link and best finishing position.
    pub clears: Vec<(u32, u32)>,
    /// The player's average score (`UserInfo::getMediaScore`).
    pub average_score: f32,
}

impl EncodePacket for RetailGrandPrixLobbyJoined {
    const OPCODE: u16 = 0x0250;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(0); // OK
        writer.u32_le(0); // active event types beyond type 0
        writer.u32_le(
            u32::try_from(self.clears.len())
                .map_err(|_| PacketEncodeError::Overflow("Grand Prix count"))?,
        );
        for (link, position) in &self.clears {
            writer.u32_le(*link);
            writer.u32_le(*position);
        }
        writer.f32_le(self.average_score);
        Ok(())
    }
}

/// Server `0x0251`: the Grand Prix lobby closed (`channel.cpp:594-598`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailGrandPrixLobbyLeft;

impl EncodePacket for RetailGrandPrixLobbyLeft {
    const OPCODE: u16 = 0x0251;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(0);
        Ok(())
    }
}

/// Server `0x0253`: a Grand Prix room result, the code alone: a refusal (`channel.cpp:4602-4608`)
/// or, with code zero, the go-ahead a Rookie instance is sent when its player starts it
/// (`room_grand_prix.cpp:455-460`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailGrandPrixRoomRefused {
    /// Refusal code, zero for success.
    pub code: u32,
}

impl EncodePacket for RetailGrandPrixRoomRefused {
    const OPCODE: u16 = 0x0253;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(self.code);
        Ok(())
    }
}

/// Server `0x0256`: the AI field of a Grand Prix, sent after `0x0076` (`grand_prix.cpp:197-212`):
/// `0:u32, count:u16`, then per AI `id:u32, holes:u8` and its holes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetailGrandPrixBots {
    /// Each AI golfer: its `GrandPrixAIOptionalData` id and its scored holes.
    pub bots: Vec<(u32, Vec<RetailGrandPrixBotHole>)>,
}

/// One AI hole, SuperSS's 40-byte `Bot::Hole` (`Game Server/TYPE/grand_prix_type.hpp:39-58`,
/// packed): `course:u32, hole:u32, score:i32, 0:u32, pang:u64, bonus_pang:u64, 0:u64`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailGrandPrixBotHole {
    /// Course ordinal.
    pub course: u32,
    /// Hole number.
    pub hole: u32,
    /// Strokes against par.
    pub score: i32,
    /// Pang earned.
    pub pang: u64,
    /// Bonus pang earned.
    pub bonus_pang: u64,
}

impl EncodePacket for RetailGrandPrixBots {
    const OPCODE: u16 = 0x0256;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(0);
        writer.u16_le(
            u16::try_from(self.bots.len())
                .map_err(|_| PacketEncodeError::Overflow("Grand Prix count"))?,
        );
        for (id, holes) in &self.bots {
            writer.u32_le(*id);
            writer.u8(u8::try_from(holes.len())
                .map_err(|_| PacketEncodeError::Overflow("Grand Prix count"))?);
            for hole in holes {
                writer.u32_le(hole.course);
                writer.u32_le(hole.hole);
                writer.i32_le(hole.score);
                writer.u32_le(0);
                writer.u64_le(hole.pang);
                writer.u64_le(hole.bonus_pang);
                writer.u64_le(0);
            }
        }
        Ok(())
    }
}

/// One player shown on the Grand Prix podium, SuperSS's 222-byte `RankPlayerDisplayChracter`
/// (`Game Server/TYPE/grand_prix_type.hpp:103-117`, packed).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailGrandPrixPodiumEntry {
    /// The player's account uid.
    pub uid: u32,
    /// Finishing rank, 1 to 3.
    pub rank: u32,
    /// Hair colour.
    pub hair_color: u8,
    /// Shirt.
    pub shirt: u8,
    /// Worn part catalog ids.
    pub part_type_ids: [u32; crate::CHARACTER_PARTS],
    /// Rings in the aux slots.
    pub aux_parts: [u32; crate::CHARACTER_AUX_PARTS],
    /// Worn part inventory ids.
    pub part_ids: [u32; crate::CHARACTER_PARTS],
}

/// Server `0x0258`: the players among the top three, drawn on the results podium
/// (`grand_prix.cpp:1718-1731`): `0:u32, count:u8`, then each entry.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetailGrandPrixPodium {
    /// The entries, best rank first.
    pub entries: Vec<RetailGrandPrixPodiumEntry>,
}

impl EncodePacket for RetailGrandPrixPodium {
    const OPCODE: u16 = 0x0258;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(0);
        writer.u8(u8::try_from(self.entries.len())
            .map_err(|_| PacketEncodeError::Overflow("Grand Prix podium"))?);
        for entry in &self.entries {
            writer.u32_le(entry.uid);
            writer.u32_le(entry.rank);
            writer.u8(entry.hair_color);
            writer.u8(entry.shirt);
            for id in entry.part_type_ids {
                writer.u32_le(id);
            }
            for id in entry.aux_parts {
                writer.u32_le(id);
            }
            for id in entry.part_ids {
                writer.u32_le(id);
            }
        }
        Ok(())
    }
}

/// Server `0x025A`: a better Grand Prix finish was recorded (`grand_prix.cpp:1601-1610`):
/// `0:u32, link:u32, position:u32`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailGrandPrixClearUpdated {
    /// The event's link type id.
    pub link: u32,
    /// The new best position.
    pub position: u32,
}

impl EncodePacket for RetailGrandPrixClearUpdated {
    const OPCODE: u16 = 0x025A;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(0);
        writer.u32_le(self.link);
        writer.u32_le(self.position);
        Ok(())
    }
}

/// Server `0x025C`: the player won a Grand Prix trophy (`grand_prix.cpp:1674-1681`):
/// `0:u32, trophy:u32`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailGrandPrixTrophyWon {
    /// Trophy catalog id.
    pub trophy_type_id: u32,
}

impl EncodePacket for RetailGrandPrixTrophyWon {
    const OPCODE: u16 = 0x025C;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(0);
        writer.u32_le(self.trophy_type_id);
        Ok(())
    }
}

/// One Grand Prix trophy kind as the client lists it (SuperSS `TrofelEspecialInfo`, `TYPE/
/// pangya_game_st.h:993-1000`; PacketDoc `server/0257.ksy`): row, catalog id, count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailGrandPrixTrophy {
    /// The stored row, shown as the trophy's slot.
    pub id: u32,
    /// Trophy catalog id.
    pub type_id: u32,
    /// How many.
    pub quantity: u32,
}

/// Most trophy kinds one list carries; far more than the client's trophy table holds.
pub const MAX_GRAND_PRIX_TROPHIES: usize = 512;

pub(crate) fn grand_prix_trophy_count(
    trophies: &[RetailGrandPrixTrophy],
) -> Result<u32, PacketEncodeError> {
    if trophies.len() > MAX_GRAND_PRIX_TROPHIES {
        return Err(PacketEncodeError::Limit {
            field: "Grand Prix trophies",
            actual: trophies.len(),
            maximum: MAX_GRAND_PRIX_TROPHIES,
        });
    }
    u32::try_from(trophies.len()).map_err(|_| PacketEncodeError::Invalid {
        field: "Grand Prix trophies",
    })
}

impl RetailGrandPrixTrophy {
    pub(crate) fn encode(self, writer: &mut PacketWriter) {
        writer.u32_le(self.id);
        writer.u32_le(self.type_id);
        writer.u32_le(self.quantity);
    }
}

/// Server `0x025D`: the player's own Grand Prix trophies, sent at login once for the current
/// season (`5`) and once for the earlier ones (`0`) (`login_task.cpp:195-198`,
/// `packet_func_sv.cpp` `pacote25D`): `season:u8, count:u32, count:u32`, then the trophies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailGrandPrixTrophyList {
    /// `5` for the current season, `0` for the earlier ones.
    pub season: u8,
    /// The trophies.
    pub trophies: Vec<RetailGrandPrixTrophy>,
}

impl EncodePacket for RetailGrandPrixTrophyList {
    const OPCODE: u16 = 0x025D;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        let count = grand_prix_trophy_count(&self.trophies)?;
        writer.u8(self.season);
        writer.u32_le(count);
        writer.u32_le(count);
        for trophy in &self.trophies {
            trophy.encode(writer);
        }
        Ok(())
    }
}

/// Server `0x0254`: the player left a Grand Prix room (`channel.cpp:887-891`): `0:u32, -1:i16`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailGrandPrixRoomLeft;

impl EncodePacket for RetailGrandPrixRoomLeft {
    const OPCODE: u16 = 0x0254;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(0);
        writer.i16_le(-1);
        Ok(())
    }
}

/// The average score SuperSS-Dev shows for a player: 72 plus the summed score against par
/// scaled to eighteen finished holes (`UserInfo::getMediaScore`,
/// `Game Server/TYPE/pangya_game_st.h:769-777`), zero before any finished hole.
#[must_use]
pub fn grand_prix_average_score(score: i64, holes: u64, unfinished: u64) -> f32 {
    let finished = holes.saturating_sub(unfinished);
    if finished == 0 {
        return 0.0;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "a display average; lifetime counters stay far below f32's exact range"
    )]
    let average = 18.0 / finished as f32 * score as f32 + 72.0;
    average
}

#[cfg(test)]
mod tests {

    #[test]
    fn trophy_won_and_trophy_list_match_superss() {
        let profile = CompatibilityProfile::US_852;
        let won = crate::encode_packet_payload(
            &RetailGrandPrixTrophyWon {
                trophy_type_id: 0x7880_0001,
            },
            &profile,
        )
        .expect("0x025c");
        assert_eq!(
            won.as_slice(),
            [&0_u32.to_le_bytes()[..], &0x7880_0001_u32.to_le_bytes()].concat()
        );
        let list = crate::encode_packet_payload(
            &RetailGrandPrixTrophyList {
                season: 5,
                trophies: vec![RetailGrandPrixTrophy {
                    id: 9,
                    type_id: 0x7880_0002,
                    quantity: 3,
                }],
            },
            &profile,
        )
        .expect("0x025d");
        assert_eq!(
            list.as_slice(),
            [
                &[5][..],
                &1_u32.to_le_bytes(),
                &1_u32.to_le_bytes(),
                &9_u32.to_le_bytes(),
                &0x7880_0002_u32.to_le_bytes(),
                &3_u32.to_le_bytes(),
            ]
            .concat()
        );
    }

    use super::*;
    use crate::encode_packet_payload;

    #[test]
    fn the_lobby_reply_is_empty_but_the_average() {
        let body = encode_packet_payload(
            &RetailGrandPrixLobbyJoined {
                clears: Vec::new(),
                average_score: 70.5,
            },
            &CompatibilityProfile::US_852,
        )
        .expect("encodes");
        assert_eq!(
            body.to_vec(),
            [0_u32, 0, 0]
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .chain(70.5_f32.to_le_bytes())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn clears_and_bots_encode_their_records() {
        let profile = CompatibilityProfile::US_852;
        let lobby = encode_packet_payload(
            &RetailGrandPrixLobbyJoined {
                clears: vec![(0x100, 1)],
                average_score: 0.0,
            },
            &profile,
        )
        .expect("lobby");
        assert_eq!(lobby.len(), 4 * 3 + 8 + 4);
        assert_eq!(lobby[8..20], [1, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0]);
        let bots = encode_packet_payload(
            &RetailGrandPrixBots {
                bots: vec![(
                    7,
                    vec![RetailGrandPrixBotHole {
                        course: 0,
                        hole: 1,
                        score: -1,
                        pang: 300,
                        bonus_pang: 20,
                    }],
                )],
            },
            &profile,
        )
        .expect("bots");
        assert_eq!(bots.len(), 4 + 2 + 4 + 1 + 40);
        let empty = encode_packet_payload(&RetailGrandPrixBots::default(), &profile).expect("none");
        assert_eq!(empty.to_vec(), vec![0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn a_podium_entry_is_222_bytes() {
        let entry = RetailGrandPrixPodiumEntry {
            uid: 7,
            rank: 2,
            hair_color: 1,
            shirt: 0,
            part_type_ids: [0; crate::CHARACTER_PARTS],
            aux_parts: [0; crate::CHARACTER_AUX_PARTS],
            part_ids: [0; crate::CHARACTER_PARTS],
        };
        let body = encode_packet_payload(
            &RetailGrandPrixPodium {
                entries: vec![entry],
            },
            &CompatibilityProfile::US_852,
        )
        .expect("podium");
        assert_eq!(body.len(), 4 + 1 + 222);
    }

    #[test]
    fn the_average_scales_the_score_to_eighteen_holes() {
        assert_eq!(grand_prix_average_score(-2, 9, 0), 68.0);
        assert_eq!(grand_prix_average_score(5, 3, 3), 0.0);
    }
}
