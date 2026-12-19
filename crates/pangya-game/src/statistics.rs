//! Lifetime match statistics: what one settled stroke match adds, and how the totals reach the
//! client's `0x0045` record.
//!
//! The settled result is the authority. Strokes, score, holes and the played/quit/disconnect
//! counts come from it. The client's `0x0006` report contributes only what the server cannot see
//! (putts, Pangya shots, out-of-bounds, distances and the like, all derived from the
//! client-owned trajectory), and each of those is bounded by the settlement: no report can
//! claim more putts than strokes, more fairways than holes, or a non-finite distance
//! (`docs/SPEC.md` §12.4).
//!
//! Field meanings follow SuperSS-Dev's `UserInfo` and `Game::requestSaveInfo`
//! (`Server Lib/Game Server/TYPE/pangya_game_st.h:614-735`, `GAME/game.cpp:1267-1330`).

use pangya_domain::{
    MatchStatisticsDelta, PlayerLevel, PlayerStatistics, StrokeCompletion, StrokePlayerResult,
};
use pangya_protocol::{RetailMatchStatisticsReport, RetailPlayerStatistics, RetailYards};

/// Longest believable single shot, in yards. Also bounds total travel per stroke.
const MAX_SHOT_YARDS: f32 = 500.0;
/// Longest believable match, in seconds: a full card at the longest room timers.
const MAX_MATCH_SECONDS: u32 = 86_400;

/// Whether the player walked away (or stalled) rather than playing the card out.
const fn is_direct_forfeit(completion: StrokeCompletion) -> bool {
    matches!(
        completion,
        StrokeCompletion::GiveUp | StrokeCompletion::Disconnect | StrokeCompletion::TurnTimeout
    )
}

fn yards(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.min(MAX_SHOT_YARDS)
    } else {
        0.0
    }
}

/// What one settled match adds to a player's lifetime statistics.
///
/// `holes` is how many holes of the card this player reached; `report` is the player's own
/// `0x0006`, absent for a player who left before sending one.
#[must_use]
pub fn match_statistics_delta(
    player: &StrokePlayerResult,
    holes: u8,
    report: Option<&RetailMatchStatisticsReport>,
) -> MatchStatisticsDelta {
    let completion = player.completion();
    let total_strokes = u32::from(player.strokes());
    // SuperSS counts a quitter's match as played and quit, a dropped one as played and
    // disconnected (`GAME/game.cpp:1314-1327`); a stalled player is dropped the same way
    // (`GAME/versus_base.cpp:908-969`).
    let games_quit = u32::from(completion == StrokeCompletion::GiveUp);
    let disconnects = u32::from(matches!(
        completion,
        StrokeCompletion::Disconnect | StrokeCompletion::TurnTimeout
    ));
    // A quitter who had already finished the card keeps its holes and score, as SuperSS saves
    // a quitter's score (`GAME/game.cpp:1329`).
    let holes = if is_direct_forfeit(completion) && player.score().is_none() {
        0
    } else {
        u32::from(holes)
    };
    let mut delta = MatchStatisticsDelta {
        strokes: total_strokes,
        holes,
        score: player.score().map_or(0, i32::from),
        games_played: 1,
        games_quit,
        disconnects,
        ..MatchStatisticsDelta::default()
    };
    let Some(report) = report else {
        return delta;
    };
    let putts = report.putts.min(total_strokes);
    let completed = report.holes_completed.min(holes);
    let play_time = report.play_time_seconds.min(MAX_MATCH_SECONDS);
    // Truncation is intended: the bound is a whole number of yards.
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let max_distance = total_strokes.saturating_mul(MAX_SHOT_YARDS as u32);
    delta.strokes = total_strokes - putts;
    delta.putts = putts;
    delta.play_time_seconds = play_time;
    delta.shot_time_seconds = report.shot_time_seconds.min(play_time);
    delta.pangya_shots = report.pangya_shots.min(total_strokes);
    delta.timeouts = report.timeouts.min(total_strokes);
    delta.out_of_bounds = report.out_of_bounds.min(total_strokes);
    delta.distance = report.distance.min(max_distance);
    delta.holes_unfinished = holes - completed;
    delta.hole_in_ones = report.hole_in_ones.min(completed);
    delta.albatrosses = report.albatrosses.min(completed);
    delta.bunkers = u32::from(report.bunkers).min(total_strokes);
    delta.fairways = report.fairways.min(holes);
    delta.putt_ins = report.putt_ins.min(completed);
    delta.best_drive = yards(report.best_drive);
    delta.best_long_putt = yards(report.best_long_putt);
    delta.best_chip_in = yards(report.best_chip_in);
    delta
}

/// Whether this settled player's statistics are recorded on their behalf at settlement rather
/// than from their own `0x0006`: a player who walked away never sends one.
#[must_use]
pub const fn recorded_at_settlement(player: &StrokePlayerResult) -> bool {
    is_direct_forfeit(player.completion())
}

fn narrow(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Projects lifetime totals into the client's statistics record.
#[must_use]
pub fn retail_statistics(
    totals: &PlayerStatistics,
    level: PlayerLevel,
    pang: u64,
) -> RetailPlayerStatistics {
    RetailPlayerStatistics {
        total_shots: narrow(totals.strokes),
        total_putts: narrow(totals.putts),
        play_time_seconds: narrow(totals.play_time_seconds),
        shot_time_seconds: narrow(totals.shot_time_seconds),
        longest_drive: RetailYards::new(totals.best_drive),
        pangya_shots: narrow(totals.pangya_shots),
        timeouts: narrow(totals.timeouts),
        out_of_bounds: narrow(totals.out_of_bounds),
        total_distance: narrow(totals.distance),
        total_holes: narrow(totals.holes),
        unfinished_holes: narrow(totals.holes_unfinished),
        hole_in_ones: narrow(totals.hole_in_ones),
        bunkers: u16::try_from(totals.bunkers).unwrap_or(u16::MAX),
        fairways: narrow(totals.fairways),
        albatrosses: narrow(totals.albatrosses),
        putt_ins: narrow(totals.putt_ins),
        longest_putt: RetailYards::new(totals.best_long_putt),
        longest_chip_in: RetailYards::new(totals.best_chip_in),
        // The record carries the experience within the level, as SuperSS-Dev's `UserInfo`
        // does (`player_info.cpp:2093-2118`), and the level as its rank byte.
        experience: level.experience,
        level: level.level,
        total_score: i32::try_from(totals.score).unwrap_or(if totals.score < 0 {
            i32::MIN
        } else {
            i32::MAX
        }),
        games_played: narrow(totals.games_played),
        games_quit: narrow(totals.games_quit),
        pang,
    }
}

#[cfg(test)]
mod tests {
    use pangya_domain::{
        AccountId, MatchResultKey, ServerBalances, StrokeParticipant, StrokePlace,
        StrokePlayerCommit, StrokeReward, StrokeRosterOrder,
    };
    use uuid::Uuid;

    use super::*;

    fn player(
        strokes: u16,
        completion: StrokeCompletion,
        score: Option<i16>,
    ) -> StrokePlayerResult {
        let participant = StrokeParticipant::new(
            AccountId::new(7).expect("account"),
            StrokeRosterOrder::First,
            MatchResultKey::new(Uuid::from_u128(1)),
        );
        let commit = StrokePlayerCommit::new(participant, strokes, StrokePlace::First, completion)
            .expect("player");
        StrokePlayerResult::new(
            commit,
            StrokeReward::from_persisted(score, 0, 0),
            ServerBalances::from_persisted(0, 0),
        )
    }

    fn report() -> RetailMatchStatisticsReport {
        RetailMatchStatisticsReport {
            strokes: 6,
            putts: 3,
            play_time_seconds: 400,
            shot_time_seconds: 90,
            best_drive: 248.5,
            pangya_shots: 2,
            timeouts: 0,
            out_of_bounds: 1,
            distance: 700,
            holes: 3,
            hole_in_ones: 0,
            bunkers: 1,
            fairways: 2,
            albatrosses: 0,
            holes_completed: 3,
            putt_ins: 2,
            best_long_putt: 9.0,
            best_chip_in: 0.0,
        }
    }

    #[test]
    fn a_finisher_takes_score_strokes_and_holes_from_the_settlement_and_the_rest_from_the_report() {
        let delta = match_statistics_delta(
            &player(9, StrokeCompletion::Holed, Some(-3)),
            3,
            Some(&report()),
        );
        assert_eq!(
            (
                delta.strokes,
                delta.putts,
                delta.holes,
                delta.score,
                delta.games_played
            ),
            (6, 3, 3, -3, 1)
        );
        assert_eq!(
            (
                delta.pangya_shots,
                delta.out_of_bounds,
                delta.fairways,
                delta.putt_ins
            ),
            (2, 1, 2, 2)
        );
        assert_eq!((delta.holes_unfinished, delta.best_drive), (0, 248.5));
    }

    #[test]
    fn a_report_cannot_claim_more_than_the_settlement_allows() {
        let inflated = RetailMatchStatisticsReport {
            putts: 50,
            pangya_shots: 50,
            fairways: 50,
            holes_completed: 50,
            putt_ins: 50,
            hole_in_ones: 50,
            distance: u32::MAX,
            play_time_seconds: u32::MAX,
            shot_time_seconds: u32::MAX,
            best_drive: f32::INFINITY,
            best_long_putt: f32::NAN,
            best_chip_in: 10_000.0,
            ..report()
        };
        let delta = match_statistics_delta(
            &player(4, StrokeCompletion::Holed, Some(0)),
            1,
            Some(&inflated),
        );
        assert_eq!((delta.strokes, delta.putts, delta.pangya_shots), (0, 4, 4));
        assert_eq!(
            (delta.fairways, delta.putt_ins, delta.hole_in_ones),
            (1, 1, 1)
        );
        assert_eq!(delta.distance, 2_000);
        assert_eq!(
            (delta.play_time_seconds, delta.shot_time_seconds),
            (86_400, 86_400)
        );
        assert_eq!(
            (delta.best_drive, delta.best_long_putt, delta.best_chip_in),
            (0.0, 0.0, 500.0)
        );
    }

    #[test]
    fn walking_away_counts_as_played_and_quit_or_disconnected_without_holes() {
        let quit = match_statistics_delta(&player(2, StrokeCompletion::GiveUp, None), 2, None);
        assert_eq!(
            (
                quit.games_played,
                quit.games_quit,
                quit.disconnects,
                quit.holes,
                quit.score
            ),
            (1, 1, 0, 0, 0)
        );
        for completion in [StrokeCompletion::Disconnect, StrokeCompletion::TurnTimeout] {
            let dropped = match_statistics_delta(&player(2, completion, None), 2, None);
            assert_eq!((dropped.games_quit, dropped.disconnects), (0, 1));
            assert!(recorded_at_settlement(&player(2, completion, None)));
        }
        assert!(!recorded_at_settlement(&player(
            2,
            StrokeCompletion::Holed,
            Some(0)
        )));
    }

    #[test]
    fn a_quitter_who_finished_the_card_keeps_its_holes_and_score() {
        let quit = match_statistics_delta(&player(11, StrokeCompletion::GiveUp, Some(-1)), 3, None);
        assert_eq!(
            (quit.games_quit, quit.holes, quit.score, quit.strokes),
            (1, 3, -1, 11)
        );
    }

    #[test]
    fn totals_project_into_the_client_record() {
        let totals = PlayerStatistics {
            strokes: 120,
            putts: 40,
            holes: 18,
            score: -4,
            games_played: 2,
            games_quit: 1,
            best_drive: 260.0,
            bunkers: u64::from(u32::MAX),
            ..PlayerStatistics::default()
        };
        // 900 total: Rookie F..A take 390, Beginner E 105, D 125, C 145; 135 into Beginner B.
        let record = retail_statistics(&totals, PlayerLevel::from_total_experience(900), 1_500);
        assert_eq!(
            (
                record.total_shots,
                record.total_putts,
                record.total_holes,
                record.total_score
            ),
            (120, 40, 18, -4)
        );
        assert_eq!((record.games_played, record.games_quit), (2, 1));
        assert_eq!(record.longest_drive.get(), 260.0);
        assert_eq!(record.bunkers, u16::MAX);
        assert_eq!(
            (record.experience, record.level, record.pang),
            (135, 9, 1_500)
        );
    }
}
