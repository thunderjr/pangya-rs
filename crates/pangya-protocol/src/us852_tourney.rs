//! U.S. 852 tournament rooms: every player plays the card on their own, and the others follow
//! each shot, hole and finish through these broadcasts.
//!
//! SuperSS-Dev's `TourneyBase`/`Tourney` (`Server Lib/Game Server/GAME/tourney_base.cpp`,
//! `tourney.cpp`) is the only reference that implements the mode; its C# port
//! (luismk `Server/GameServer/Game/Base/TourneyBase.cs`) writes the same bytes. PacketDoc names
//! the opcodes and agrees on every width it gives (`server/006c.ksy`, `006d.ksy`, `006e.ksy`,
//! `01f7.ksy`). The shot sync itself is [`crate::RetailPracticeShotSync`], which already is the
//! tourney-shaped `0x006e`.

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

/// Bytes of SuperSS `ShotEndLocationData` (`TYPE/game_type.hpp:366-401`): `f32` meter, three
/// `f32` velocity, `u8` option, three `f32` location, three `f32` wind influence, two `f32`
/// ball point, `u32` special shot, two `f32` spin and curve, two `u8`, five `f32` factors and a
/// `u32` sync time. PacketDoc's `0x01f7` tail has the same 87 bytes (`server/01f7.ksy:24-73`).
pub const RETAIL_SHOT_END_LOCATION_BYTES: usize = 87;

fn check_encode_profile(profile: &CompatibilityProfile) -> Result<(), PacketEncodeError> {
    profile.require_us852().map_err(Into::into)
}

/// Where a shot came to rest, client opcode `0x012f`.
///
/// SuperSS `TourneyBase::requestShotEndData` reads one `ShotEndLocationData` and keeps it whole
/// (`GAME/tourney_base.cpp:478-509`); nothing in it is trusted here either, so it is relayed
/// as it came. [`Self::fields`] reads it for the operator's live view only.
///
/// SuperSS notes the client sends it in tournament-style games (`TourneyBase`, which Practice
/// also builds on) and not in the other modes (`GAME/coin_cube_location_update_system.cpp:64`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailShotEndLocation {
    /// The client's `ShotEndLocationData`, unchanged.
    pub data: [u8; RETAIL_SHOT_END_LOCATION_BYTES],
}

impl DecodePacket for RetailShotEndLocation {
    const OPCODE: u16 = 0x012f;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let data = reader.array::<RETAIL_SHOT_END_LOCATION_BYTES>()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("trailing bytes"));
        }
        Ok(Self { data })
    }
}

/// The fields of a client `ShotEndLocationData`, in SuperSS order (`TYPE/game_type.hpp:366-401`,
/// `#pragma pack(1)`), as the client computed them for its own shot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShotEndFields {
    /// Gauge fraction (`porcentagem`), 1.0 at full power.
    pub gauge_fraction: f32,
    /// Launch velocity, world units per second.
    pub velocity: [f32; 3],
    /// Where the shot started.
    pub location: [f32; 3],
    /// Wind the shot flew in.
    pub wind_influence: [f32; 3],
    /// Ball click: `[0]` curve, `[1]` spin, each from -1 to 1 (SuperSS feeds them to its
    /// simulation as curve and spin, `UTIL/quad_tree3d.cpp:140-141`).
    pub ball_point: [f32; 2],
    /// Special shot bits (`uSpecialShot`).
    pub special_shot: u32,
    /// Club (`taco`), in the client's own order (see SuperSS
    /// `GAME/coin_cube_location_update_system.cpp:336-345` for its mapping to the club table).
    pub club: u8,
    /// The club's launch power at full gauge for this player, world units per second
    /// (`power_factor`): the client's own result of SuperSS `Club3D::getPower`.
    pub power_factor: f32,
    /// The gauge's range for this club and power shot, yards (`power_club`): the client's own
    /// result of SuperSS `Club3D::getRange`.
    pub power_club: f32,
    /// `power_factor` after gauge, special shot and terrain (`power_factor_shot`).
    pub power_factor_shot: f32,
}

impl RetailShotEndLocation {
    /// Reads the fields. `None` when any of them is not a finite number.
    #[must_use]
    pub fn fields(&self) -> Option<ShotEndFields> {
        let f = |at: usize| -> f32 {
            f32::from_le_bytes([
                self.data[at],
                self.data[at + 1],
                self.data[at + 2],
                self.data[at + 3],
            ])
        };
        let v = |at: usize| [f(at), f(at + 4), f(at + 8)];
        let fields = ShotEndFields {
            gauge_fraction: f(0),
            velocity: v(4),
            // 16: `option` (u8).
            location: v(17),
            wind_influence: v(29),
            ball_point: [f(41), f(45)],
            special_shot: u32::from_le_bytes([
                self.data[49],
                self.data[50],
                self.data[51],
                self.data[52],
            ]),
            // 53: rotation spin, 57: rotation curve, 61: an unknown byte.
            club: self.data[62],
            power_factor: f(63),
            power_club: f(67),
            // 71: rotation spin factor, 75: rotation curve factor.
            power_factor_shot: f(79),
        };
        let finite = [
            fields.gauge_fraction,
            fields.power_factor,
            fields.power_club,
            fields.power_factor_shot,
        ]
        .into_iter()
        .chain(fields.velocity)
        .chain(fields.location)
        .chain(fields.wind_influence)
        .chain(fields.ball_point)
        .all(f32::is_finite);
        finite.then_some(fields)
    }
}

/// A player's shot came to rest, server opcode `0x01f7`, broadcast to the whole game.
///
/// SuperSS writes the shooter's connection id, its current hole and the client's 87 bytes
/// (`GAME/tourney_base.cpp:502-509`); PacketDoc `server/01f7.ksy` pairs it with `0x006e`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailShotEndAnnounce {
    /// The shooter.
    pub connection_id: u32,
    /// One-based hole the shooter is playing.
    pub hole: u8,
    /// The shooter's `ShotEndLocationData`.
    pub data: [u8; RETAIL_SHOT_END_LOCATION_BYTES],
}

impl EncodePacket for RetailShotEndAnnounce {
    const OPCODE: u16 = 0x01f7;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.connection_id);
        writer.u8(self.hole);
        writer.bytes(&self.data);
        Ok(())
    }
}

/// A player's card after a hole, server opcode `0x006d`, broadcast to the whole game.
///
/// SuperSS `TourneyBase::updateFinishHole` (`GAME/tourney_base.cpp:2053-2063`): connection id,
/// `u8` hole, `u8` strokes so far, `i32` score against par, `u64` Pang, `u64` bonus Pang and
/// `u8` 1 when the hole was finished (0 when time ran out). PacketDoc splits each `u64` into a
/// `u32` and four unknown bytes (`server/006d.ksy:16-36`); the widths agree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailTourneyProgress {
    /// The player.
    pub connection_id: u32,
    /// One-based hole the card has reached.
    pub hole: u8,
    /// Strokes over the whole card so far.
    pub strokes: u8,
    /// Score against par so far.
    pub score: i32,
    /// Pang earned so far.
    pub pang: u64,
    /// Bonus Pang earned so far.
    pub bonus_pang: u64,
    /// The hole was played out.
    pub hole_finished: bool,
}

impl EncodePacket for RetailTourneyProgress {
    const OPCODE: u16 = 0x006d;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.connection_id);
        writer.u8(self.hole);
        writer.u8(self.strokes);
        writer.i32_le(self.score);
        writer.u64_le(self.pang);
        writer.u64_le(self.bonus_pang);
        writer.u8(u8::from(self.hole_finished));
        Ok(())
    }
}

/// How a player's tournament ended, the second field of [`RetailTourneyPlayerState`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailTourneyOutcome {
    /// Played the whole card (`2`).
    Finished,
    /// Left before the end (`3`).
    Quit,
}

/// A player finished or left the tournament, server opcode `0x006c`, broadcast to the game.
///
/// SuperSS `TourneyBase::sendUpdateState` (`GAME/tourney_base.cpp:2163-2169`): connection id and
/// `u8` 2 (finished) or 3 (left); PacketDoc `server/006c.ksy` lists the same two values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailTourneyPlayerState {
    /// The player.
    pub connection_id: u32,
    /// Finished or left.
    pub outcome: RetailTourneyOutcome,
}

impl EncodePacket for RetailTourneyPlayerState {
    const OPCODE: u16 = 0x006c;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.connection_id);
        writer.u8(match self.outcome {
            RetailTourneyOutcome::Finished => 2,
            RetailTourneyOutcome::Quit => 3,
        });
        Ok(())
    }
}

/// "Player finished" system notice, server opcode `0x0040` subtype `16`.
///
/// SuperSS `Game::sendFinishMessage` (`GAME/game.cpp:2408-2422`): `u8 16`, the nickname, an empty
/// message, `i32` score, `u64` Pang and `u8` assist flag. PacketDoc documents the same body as
/// subtype `0x11` (`server/0040.ksy:63-82`), from Thai captures only; the U.S. server's value is
/// used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailTourneyFinishNotice {
    /// The player's nickname.
    pub nickname: Vec<u8>,
    /// Final score against par.
    pub score: i32,
    /// Pang earned.
    pub pang: u64,
    /// The player used the shot assist.
    pub assist: bool,
}

impl EncodePacket for RetailTourneyFinishNotice {
    const OPCODE: u16 = 0x0040;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u8(16);
        writer.pstring(&self.nickname, 64)?;
        writer.u16_le(0);
        writer.i32_le(self.score);
        writer.u64_le(self.pang);
        writer.u8(u8::from(self.assist));
        Ok(())
    }
}

/// Items a tournament paid this player, server opcode `0x00ce`, sent to the player alone.
///
/// SuperSS `TourneyBase::sendDropItem` and alter-pangya `tourneyWinnings` write `u8 0`, a `u16`
/// count and that many `u32` item type ids (`GAME/tourney_base.cpp:2172-2186`;
/// `packet/outbound/MatchReplies.kt:201-208`). PacketDoc reads the count as one byte
/// (`server/00ce.ksy`), from Thai captures; the two servers agree on two.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetailTourneyWinnings {
    /// Item type ids won.
    pub items: Vec<u32>,
}

impl EncodePacket for RetailTourneyWinnings {
    const OPCODE: u16 = 0x00ce;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        let count = u16::try_from(self.items.len()).map_err(|_| PacketEncodeError::Limit {
            field: "tournament winnings",
            actual: self.items.len(),
            maximum: usize::from(u16::MAX),
        })?;
        writer.u8(0);
        writer.u16_le(count);
        for item in &self.items {
            writer.u32_le(*item);
        }
        Ok(())
    }
}

/// Medal slots on a tournament placard (SuperSS `m_medal[12]`, `GAME/tourney_base.hpp:153`).
pub const RETAIL_TOURNEY_MEDALS: usize = 12;

/// The winning team field of a placard when the tournament had no teams.
pub const RETAIL_TOURNEY_NO_TEAM: u8 = 2;

/// A player's tournament results, server opcode `0x0079`, sent to the player alone.
///
/// SuperSS `TourneyBase::sendPlacar` (`GAME/tourney_base.cpp:2188-2209`): `u32` experience,
/// `u32` the room's trophy, `u8` the trophy this player won, `u8` the winning team (`2` for
/// none), twelve `{i32 connection id, u32 item type id}` medal records (`-1` when unawarded,
/// `TYPE/tourney_base_type.hpp:17-27`), then the player's six `u32` medal totals (`stMedal`,
/// `TYPE/pangya_game_st.h:570-604`). alter-pangya, written for this client generation, writes
/// the same fields without the totals (`packet/outbound/MatchReplies.kt:186-199`); they are
/// sent, zeroed, since a trailing block is what the later client reads. PacketDoc has no page
/// for the opcode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailTourneyPlacard {
    /// Experience the card paid.
    pub experience: u32,
    /// The room's trophy item type id, `0` for none.
    pub trophy: u32,
    /// The trophy this player won, `0` for none.
    pub trophy_won: u8,
    /// The winning team, [`RETAIL_TOURNEY_NO_TEAM`] without teams.
    pub winning_team: u8,
    /// Medal winners and items, `(-1, 0)` when unawarded.
    pub medals: [(i32, u32); RETAIL_TOURNEY_MEDALS],
    /// The player's medal totals: lucky, fastest, best drive, chip-in, putt and recovery.
    pub medal_totals: [u32; 6],
}

impl EncodePacket for RetailTourneyPlacard {
    const OPCODE: u16 = 0x0079;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.experience);
        writer.u32_le(self.trophy);
        writer.u8(self.trophy_won);
        writer.u8(self.winning_team);
        for (connection_id, item) in self.medals {
            writer.i32_le(connection_id);
            writer.u32_le(item);
        }
        for total in self.medal_totals {
            writer.u32_le(total);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceKind, decode_packet_payload, encode_packet_payload};

    const PROFILE: CompatibilityProfile = CompatibilityProfile::US_852;

    #[test]
    fn shot_end_fields_read_superss_shot_end_location_data() {
        let mut data = [0_u8; RETAIL_SHOT_END_LOCATION_BYTES];
        let mut put = |at: usize, bytes: &[u8]| data[at..at + bytes.len()].copy_from_slice(bytes);
        put(0, &0.94_f32.to_le_bytes());
        put(4, &[1.0_f32, 2.0, 3.0].map(f32::to_le_bytes).concat());
        put(17, &[100.0_f32, 0.0, -800.0].map(f32::to_le_bytes).concat());
        put(41, &[-0.1_f32, 0.3].map(f32::to_le_bytes).concat());
        put(49, &(1_u32 << 6).to_le_bytes());
        put(62, &[2]);
        put(63, &325.27_f32.to_le_bytes());
        put(67, &288.0_f32.to_le_bytes());
        put(79, &410.5_f32.to_le_bytes());
        let fields = RetailShotEndLocation { data }.fields().expect("fields");
        assert_eq!(fields.gauge_fraction, 0.94);
        assert_eq!(fields.velocity, [1.0, 2.0, 3.0]);
        assert_eq!(fields.location, [100.0, 0.0, -800.0]);
        assert_eq!(fields.ball_point, [-0.1, 0.3]);
        assert_eq!((fields.special_shot, fields.club), (1 << 6, 2));
        assert_eq!(
            (
                fields.power_factor,
                fields.power_club,
                fields.power_factor_shot
            ),
            (325.27, 288.0, 410.5)
        );
        data[67..71].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(RetailShotEndLocation { data }.fields(), None);
    }

    #[test]
    fn shot_end_location_is_exactly_87_bytes() {
        let body = [7_u8; RETAIL_SHOT_END_LOCATION_BYTES];
        let decoded =
            decode_packet_payload::<RetailShotEndLocation>(&body, &PROFILE, ServiceKind::Game)
                .expect("decode");
        assert_eq!(decoded.data, body);
        for wrong in [&body[..86], &[0_u8; 88][..]] {
            assert!(
                decode_packet_payload::<RetailShotEndLocation>(wrong, &PROFILE, ServiceKind::Game)
                    .is_err()
            );
        }
    }

    #[test]
    fn shot_end_announce_prefixes_the_shooter_and_hole() {
        let body = encode_packet_payload(
            &RetailShotEndAnnounce {
                connection_id: 9,
                hole: 3,
                data: [1; RETAIL_SHOT_END_LOCATION_BYTES],
            },
            &PROFILE,
        )
        .expect("encode");
        assert_eq!(&body[..5], &[9, 0, 0, 0, 3]);
        assert_eq!(body.len(), 5 + RETAIL_SHOT_END_LOCATION_BYTES);
    }

    #[test]
    fn progress_is_27_bytes() {
        let body = encode_packet_payload(
            &RetailTourneyProgress {
                connection_id: 2,
                hole: 4,
                strokes: 17,
                score: -1,
                pang: 300,
                bonus_pang: 5,
                hole_finished: true,
            },
            &PROFILE,
        )
        .expect("encode");
        let mut expected = vec![2, 0, 0, 0, 4, 17];
        expected.extend_from_slice(&(-1_i32).to_le_bytes());
        expected.extend_from_slice(&300_u64.to_le_bytes());
        expected.extend_from_slice(&5_u64.to_le_bytes());
        expected.push(1);
        assert_eq!(body.as_slice(), expected.as_slice());
    }

    #[test]
    fn player_state_writes_two_or_three() {
        let state = |outcome| {
            encode_packet_payload(
                &RetailTourneyPlayerState {
                    connection_id: 1,
                    outcome,
                },
                &PROFILE,
            )
            .expect("encode")
        };
        assert_eq!(
            state(RetailTourneyOutcome::Finished).as_slice(),
            [1, 0, 0, 0, 2]
        );
        assert_eq!(
            state(RetailTourneyOutcome::Quit).as_slice(),
            [1, 0, 0, 0, 3]
        );
    }

    #[test]
    fn finish_notice_is_subtype_16() {
        let body = encode_packet_payload(
            &RetailTourneyFinishNotice {
                nickname: b"Ann".to_vec(),
                score: 2,
                pang: 40,
                assist: false,
            },
            &PROFILE,
        )
        .expect("encode");
        let mut expected = vec![16, 3, 0, b'A', b'n', b'n', 0, 0];
        expected.extend_from_slice(&2_i32.to_le_bytes());
        expected.extend_from_slice(&40_u64.to_le_bytes());
        expected.push(0);
        assert_eq!(body.as_slice(), expected.as_slice());
    }

    #[test]
    fn winnings_count_is_a_u16() {
        let body = encode_packet_payload(
            &RetailTourneyWinnings {
                items: vec![0x1800_0001],
            },
            &PROFILE,
        )
        .expect("encode");
        assert_eq!(body.as_slice(), [0, 1, 0, 1, 0, 0, 0x18]);
    }

    #[test]
    fn placard_is_130_bytes() {
        let body = encode_packet_payload(
            &RetailTourneyPlacard {
                experience: 9,
                trophy: 0,
                trophy_won: 0,
                winning_team: RETAIL_TOURNEY_NO_TEAM,
                medals: [(-1, 0); RETAIL_TOURNEY_MEDALS],
                medal_totals: [0; 6],
            },
            &PROFILE,
        )
        .expect("encode");
        assert_eq!(body.len(), 4 + 4 + 1 + 1 + 12 * 8 + 6 * 4);
        assert_eq!(&body[..10], &[9, 0, 0, 0, 0, 0, 0, 0, 0, 2]);
        assert_eq!(&body[10..14], &(-1_i32).to_le_bytes());
    }
}
