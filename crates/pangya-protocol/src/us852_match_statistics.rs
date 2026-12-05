//! U.S. 852 end-of-match statistics report, client opcode `0x0006`.
//!
//! The client sends it once it has shown the results screen. Its body is the common 239-byte
//! `user_course_result_data` block: PacketDoc
//! `pangbox--packetdoc/src/packets/gameservice/client/0006.ksy:24-27` and
//! `src/packets/common/user_course_result_data.ksy:21-82`. PacketDoc leaves several fields
//! unnamed; their meaning comes from SuperSS-Dev's `UserInfo`
//! (`Server Lib/Game Server/TYPE/pangya_game_st.h:715-735`), which `VersusBase::requestFinishGame`
//! reads whole from this packet (`GAME/versus_base.cpp:3205-3227`).

use crate::{
    CompatibilityProfile, DecodePacket, PLAYER_STATISTICS_BYTES, PacketDecodeError, PacketReader,
};

/// Bytes up to and including `unknown_user_course_result_data_q`; the remaining 161 are always
/// zero (`user_course_result_data.ksy:76-82`).
const NAMED_BYTES: usize = 78;

/// One player's own account of a finished match.
///
/// These are the client's figures. The server takes from them only what it cannot see itself
/// (trajectory-derived counts and distances) and bounds even those against its own settlement;
/// strokes, score, holes and rewards always come from the authoritative result.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RetailMatchStatisticsReport {
    /// Strokes, putts excluded (`tacada`).
    pub strokes: u32,
    /// Putts (`putt`).
    pub putts: u32,
    /// Match time in seconds (`tempo`).
    pub play_time_seconds: u32,
    /// Time spent on shots in seconds (`tempo_tacada`).
    pub shot_time_seconds: u32,
    /// Longest drive of the match, in yards (`best_drive`).
    pub best_drive: f32,
    /// Pangya-timed shots (`acerto_pangya`).
    pub pangya_shots: u32,
    /// Shot timeouts (`timeout`).
    pub timeouts: u32,
    /// Out-of-bounds shots (`ob`).
    pub out_of_bounds: u32,
    /// Total ball travel in yards (`total_distancia`).
    pub distance: u32,
    /// Holes played (`hole`).
    pub holes: u32,
    /// Holes in one (`hio`).
    pub hole_in_ones: u32,
    /// Bunker shots (`bunker`, the block's only `u2`).
    pub bunkers: u16,
    /// Fairways hit (`fairway`).
    pub fairways: u32,
    /// Albatrosses (`albatross`).
    pub albatrosses: u32,
    /// Holes finished. SuperSS notes the client sends this in the `mad_conduta` slot and swaps
    /// it back before saving (`GAME/versus_base.cpp:3221`, `GAME/game.cpp:1275-1282`).
    pub holes_completed: u32,
    /// Holes finished with a putt (`putt_in`).
    pub putt_ins: u32,
    /// Longest holed putt of the match (`best_long_putt`).
    pub best_long_putt: f32,
    /// Longest chip-in of the match (`best_chip_in`).
    pub best_chip_in: f32,
}

impl DecodePacket for RetailMatchStatisticsReport {
    const OPCODE: u16 = 0x0006;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let strokes = reader.u32_le()?;
        let putts = reader.u32_le()?;
        let play_time_seconds = reader.u32_le()?;
        let shot_time_seconds = reader.u32_le()?;
        let best_drive = reader.f32_le()?;
        let pangya_shots = reader.u32_le()?;
        let timeouts = reader.u32_le()?;
        let out_of_bounds = reader.u32_le()?;
        let distance = reader.u32_le()?;
        let holes = reader.u32_le()?;
        // `hole_in` as the client sends it; SuperSS overwrites it from `mad_conduta`.
        let _hole_in = reader.u32_le()?;
        let hole_in_ones = reader.u32_le()?;
        let bunkers = reader.u16_le()?;
        let fairways = reader.u32_le()?;
        let albatrosses = reader.u32_le()?;
        let holes_completed = reader.u32_le()?;
        let putt_ins = reader.u32_le()?;
        let best_long_putt = reader.f32_le()?;
        let best_chip_in = reader.f32_le()?;
        // `unknown_user_course_result_data_q`: -1 in versus (`user_course_result_data.ksy:73-75`).
        let _q = reader.u32_le()?;
        let _rest = reader.array::<{ PLAYER_STATISTICS_BYTES - NAMED_BYTES }>()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("match statistics report has trailing bytes"));
        }
        Ok(Self {
            strokes,
            putts,
            play_time_seconds,
            shot_time_seconds,
            best_drive,
            pangya_shots,
            timeouts,
            out_of_bounds,
            distance,
            holes,
            hole_in_ones,
            bunkers,
            fairways,
            albatrosses,
            holes_completed,
            putt_ins,
            best_long_putt,
            best_chip_in,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PacketWriter, ServiceKind, decode_packet_payload};

    fn body() -> Vec<u8> {
        let mut writer = PacketWriter::default();
        for value in [9_u32, 4, 300, 120] {
            writer.u32_le(value);
        }
        writer.f32_le(251.5);
        for value in [2_u32, 1, 1, 812, 3, 2, 1] {
            writer.u32_le(value);
        }
        writer.u16_le(2);
        for value in [5_u32, 0, 3, 2] {
            writer.u32_le(value);
        }
        writer.f32_le(12.25);
        writer.f32_le(7.5);
        writer.u32_le(u32::MAX);
        writer.bytes(&[0; PLAYER_STATISTICS_BYTES - NAMED_BYTES]);
        writer.into_inner()
    }

    #[test]
    fn decodes_every_named_field_at_its_packetdoc_offset() {
        let payload = body();
        assert_eq!(payload.len(), PLAYER_STATISTICS_BYTES);
        let report: RetailMatchStatisticsReport =
            decode_packet_payload(&payload, &CompatibilityProfile::US_852, ServiceKind::Game)
                .expect("report");
        assert_eq!(
            report,
            RetailMatchStatisticsReport {
                strokes: 9,
                putts: 4,
                play_time_seconds: 300,
                shot_time_seconds: 120,
                best_drive: 251.5,
                pangya_shots: 2,
                timeouts: 1,
                out_of_bounds: 1,
                distance: 812,
                holes: 3,
                hole_in_ones: 1,
                bunkers: 2,
                fairways: 5,
                albatrosses: 0,
                holes_completed: 3,
                putt_ins: 2,
                best_long_putt: 12.25,
                best_chip_in: 7.5,
            }
        );
    }

    #[test]
    fn a_short_or_long_body_is_refused() {
        let payload = body();
        for wrong in [
            &payload[..PLAYER_STATISTICS_BYTES - 1],
            &[payload.clone(), vec![0]].concat()[..],
        ] {
            assert!(
                decode_packet_payload::<RetailMatchStatisticsReport>(
                    wrong,
                    &CompatibilityProfile::US_852,
                    ServiceKind::Game,
                )
                .is_err()
            );
        }
    }
}
