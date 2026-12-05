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
/// (none recorded yet), then the player's average score.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetailGrandPrixLobbyJoined {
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
        writer.u32_le(0); // cleared events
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

/// Server `0x0253`: a Grand Prix room refusal, the code alone (`channel.cpp:4602-4608`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailGrandPrixRoomRefused {
    /// Refusal code.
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
    use super::*;
    use crate::encode_packet_payload;

    #[test]
    fn the_lobby_reply_is_empty_but_the_average() {
        let body = encode_packet_payload(
            &RetailGrandPrixLobbyJoined {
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
    fn the_average_scales_the_score_to_eighteen_holes() {
        assert_eq!(grand_prix_average_score(-2, 9, 0), 68.0);
        assert_eq!(grand_prix_average_score(5, 3, 3), 0.0);
    }
}
