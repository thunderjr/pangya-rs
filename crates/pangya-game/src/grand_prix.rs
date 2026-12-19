//! The AI field of a Grand Prix (issue #16).
//!
//! A Grand Prix is played against up to 29 AI golfers whose whole cards are drawn when the
//! match starts and sent to the client up front (`0x0256`); the client plays them back beside
//! the player, and the server ranks the player among them at the finish. This ports SuperSS-Dev's
//! `GrandPrix::init_bots` (`Game Server/GAME/grand_prix.cpp:1053-1354`) and its ranking
//! (`requestCalculeRankPlace`, `:881-895`, with `Game::sort_player_rank`, `game.cpp:3334-3340`).
//!
//! Two inputs SuperSS reads from data this server does not catalog are fixed instead:
//! - each hole's score range, which SuperSS takes from `Course.iff`'s per-hole
//!   `par_score_hole`: here an eagle is the best a hole allows and a triple bogey the worst;
//! - the hole's wind and weather, which only weight how a card's strokes are spread over its
//!   holes: here every hole is calm and dry.

use pangya_data::{GrandPrixClock, GrandPrixEvent};
use pangya_protocol::RetailGrandPrixBotHole;
use rand::Rng;

/// Golfers in a full Grand Prix field, players and AI together (`grand_prix.cpp:1059-1064`).
pub(crate) const FIELD_SIZE: usize = 30;
/// Best score a hole allows against par, standing in for `Course.iff`'s `range_score[0]`.
const HOLE_BEST: i32 = -2;
/// Worst score a hole allows against par, standing in for `total_shot - par`.
const HOLE_WORST: i32 = 3;

/// One AI golfer's drawn card.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GrandPrixBot {
    /// `GrandPrixAIOptionalData` id.
    pub(crate) id: u32,
    /// Its holes, in play order.
    pub(crate) holes: Vec<RetailGrandPrixBotHole>,
    /// Total score against par.
    pub(crate) score: i32,
    /// Total pang earned.
    pub(crate) pang: u64,
}

/// How a golfer's card leans (SuperSS `Bot::eTYPE_SCORE`): toward the event's best, middle or
/// worst score.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Lean {
    Best,
    Middle,
    Worst,
}

/// The event's three AI totals, scaled to the room's average score
/// (`lambdaBotScoreByFactorAvgScoreRoom`, `grand_prix.cpp:1088-1116`): a stronger room gets
/// stronger golfers.
fn scaled_scores(event: &GrandPrixEvent, room_average: f32) -> (i32, i32, i32) {
    let (best, middle, worst) = event.bot_scores;
    let holes = if event.hole_count == 0 {
        18.0
    } else {
        f32::from(event.hole_count)
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "AI totals are small whole numbers of strokes"
    )]
    let mean = (best + middle + worst) as f32 / 3.0 * 1.7;
    let factor = ((18.0 / holes) * mean + 72.0 - room_average + 180.0) / 180.0;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "rounded stroke totals stay far inside i32"
    )]
    let scale = |score: i32| -> i32 {
        if score == 0 {
            if factor <= 0.8 {
                1
            } else if factor >= 1.4 {
                -1
            } else {
                0
            }
        } else if score < 0 {
            (score as f32 * factor).round() as i32
        } else {
            let divisor = if factor == 0.0 { 0.001 } else { factor };
            (score as f32 / divisor).round() as i32
        }
    };
    (scale(best), scale(middle), scale(worst))
}

/// Draws `count` distinct AI golfers, preferring the event's class and topping up from the
/// others in table order when it has too few (`grand_prix.cpp:1120-1146`).
fn draw_golfers(golfers: &[(u32, u32)], class: u32, count: usize, rng: &mut impl Rng) -> Vec<u32> {
    let mut pool: Vec<u32> = golfers
        .iter()
        .filter(|(_, golfer_class)| *golfer_class == class)
        .map(|(id, _)| *id)
        .collect();
    if pool.len() < count {
        let missing = count - pool.len();
        pool.extend(
            golfers
                .iter()
                .filter(|(_, golfer_class)| *golfer_class != class)
                .map(|(id, _)| *id)
                .take(missing),
        );
    }
    let mut drawn = Vec::with_capacity(count.min(pool.len()));
    while drawn.len() < count && !pool.is_empty() {
        drawn.push(pool.swap_remove(rng.gen_range(0..pool.len())));
    }
    drawn
}

/// The card a field is drawn for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FieldCard<'a> {
    /// Course ordinal.
    pub(crate) course: u32,
    /// Hole numbers, in play order.
    pub(crate) holes: &'a [u8],
    /// Each hole's par.
    pub(crate) par: u8,
}

/// Draws the AI field for `players` golfers on `card`, the field sorted best first.
pub(crate) fn simulate_field(
    event: &GrandPrixEvent,
    golfers: &[(u32, u32)],
    players: usize,
    room_average: f32,
    card: FieldCard<'_>,
    rng: &mut impl Rng,
) -> Vec<GrandPrixBot> {
    let FieldCard { course, holes, par } = card;
    if players >= FIELD_SIZE || holes.is_empty() {
        return Vec::new();
    }
    let (best, middle, worst) = scaled_scores(event, room_average);
    let par = i32::from(par);
    let hole_count = i32::try_from(holes.len()).unwrap_or(i32::MAX);
    let mut field: Vec<GrandPrixBot> =
        draw_golfers(golfers, event.class, FIELD_SIZE - players, rng)
            .into_iter()
            .map(|id| {
                let lean = if rng.gen_range(0..5) == 0 {
                    Lean::Best
                } else if rng.gen_range(0..3) == 0 {
                    Lean::Middle
                } else {
                    Lean::Worst
                };
                let target = match lean {
                    Lean::Best => best + rng.gen_range(0..3),
                    Lean::Middle => middle + rng.gen_range(0..=6) - 3,
                    Lean::Worst => worst + rng.gen_range(0..=5) - 3,
                };
                let mut card = GrandPrixBot {
                    id,
                    holes: Vec::with_capacity(holes.len()),
                    score: 0,
                    pang: 0,
                };
                for (index, hole) in holes.iter().enumerate() {
                    let remaining = hole_count - i32::try_from(index).unwrap_or(i32::MAX);
                    let score = hole_score(
                        par,
                        remaining,
                        target - card.score,
                        event.short_game,
                        lean,
                        rng,
                    );
                    let pang = rng.gen_range(0..351);
                    let bonus_pang = rng.gen_range(0..200);
                    card.holes.push(RetailGrandPrixBotHole {
                        course,
                        hole: u32::from(*hole),
                        score,
                        pang,
                        bonus_pang,
                    });
                    card.score += score;
                    card.pang += pang + bonus_pang;
                }
                card
            })
            .collect();
    field.sort_by(|left, right| {
        left.score
            .cmp(&right.score)
            .then_with(|| right.pang.cmp(&left.pang))
    });
    field
}

/// One hole's score against par, spreading what is left of the golfer's target over the holes
/// left (`grand_prix.cpp:1197-1290`).
fn hole_score(
    par: i32,
    remaining: i32,
    still_to_score: i32,
    short_game: bool,
    lean: Lean,
    rng: &mut impl Rng,
) -> i32 {
    let remaining = remaining.max(1);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        reason = "stroke counts are small"
    )]
    let strokes = ((remaining * par + still_to_score) as f32 / remaining as f32).round() as i32;
    let fewest = par + if short_game { -2 } else { HOLE_BEST };
    let most = par + HOLE_WORST;
    if fewest >= strokes {
        return fewest - par;
    }
    if strokes >= most {
        return most - par;
    }
    let below = strokes - fewest;
    let above = most - strokes;
    // SuperSS weighs each lean by the room the hole leaves it, tripled for the golfer's own
    // lean; its wind and rain factors are left out (see the module notes).
    let weight = |own: Lean| -> u32 { if own == lean { 3 } else { 1 } };
    let mut choices: Vec<(Lean, u32)> = Vec::with_capacity(3);
    if strokes < par {
        choices.push((
            Lean::Best,
            u32::try_from(above).unwrap_or(0) * weight(Lean::Best),
        ));
    }
    choices.push((
        Lean::Middle,
        u32::try_from(strokes).unwrap_or(0) * weight(Lean::Middle),
    ));
    choices.push((
        Lean::Worst,
        u32::try_from(below).unwrap_or(0) * weight(Lean::Worst),
    ));
    let total: u32 = choices.iter().map(|(_, weight)| weight).sum();
    if total == 0 {
        return strokes - par;
    }
    let mut ticket = rng.gen_range(0..total);
    let pick = choices
        .iter()
        .find(|(_, weight)| {
            if ticket < *weight {
                true
            } else {
                ticket -= weight;
                false
            }
        })
        .map_or(Lean::Middle, |(lean, _)| *lean);
    match pick {
        Lean::Best => strokes - rng.gen_range(0..=below) - par,
        Lean::Middle => strokes - par,
        Lean::Worst => strokes + rng.gen_range(0..=above) - par,
    }
}

/// The player's finishing position among the AI field: lower score first, more pang breaking
/// a tie, the player ahead of a golfer it ties exactly.
pub(crate) fn finishing_position(field: &[GrandPrixBot], score: i32, pang: u64) -> u32 {
    let ahead = field
        .iter()
        .filter(|golfer| golfer.score < score || (golfer.score == score && golfer.pang > pang))
        .count();
    u32::try_from(ahead + 1).unwrap_or(u32::MAX)
}

/// Which Grand Prix event types are on and the clock the schedule follows (issue #16).
///
/// SuperSS keeps the active event types as a bit field, bit `n - 1` for type `n`, on by default
/// for type 1 (`Projeto IOCP/TYPE/pangya_st.h:219-253`, `game_server.cpp:5002`), and reads the
/// schedule against the server's local time (`channel.cpp:4378-4395`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GrandPrixSchedule {
    /// Active event types, bit `n - 1` for type `n`.
    pub event_types: u16,
    /// Offset of the schedule's clock from UTC, in minutes.
    pub utc_offset_minutes: i32,
}

impl Default for GrandPrixSchedule {
    fn default() -> Self {
        Self {
            event_types: 1,
            utc_offset_minutes: 0,
        }
    }
}

impl GrandPrixSchedule {
    /// The active event types, lowest first, as `0x0250` lists them
    /// (`getValueBitGrandPrixEvent`).
    #[must_use]
    pub fn active_types(self) -> Vec<u32> {
        (0..16)
            .filter(|bit| (self.event_types >> bit) & 1 == 1)
            .map(|bit| bit + 1)
            .collect()
    }

    /// Whether an event of `event_type` may be entered: type 0 always, any other only while its
    /// bit is on (`checkBitGrandPrixEvent`, `channel.cpp:4460-4465`).
    #[must_use]
    pub fn admits(self, event_type: u32) -> bool {
        event_type == 0
            || (1..=16).contains(&event_type) && (self.event_types >> (event_type - 1)) & 1 == 1
    }

    /// Seconds since midnight on the schedule's clock.
    #[must_use]
    pub fn seconds_of_day(self, now: std::time::SystemTime) -> u32 {
        let unix = now
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let unix = i64::try_from(unix).unwrap_or(i64::MAX);
        let local = unix.saturating_add(i64::from(self.utc_offset_minutes) * 60);
        u32::try_from(local.rem_euclid(DAY_SECONDS)).unwrap_or(0)
    }
}

/// Seconds in a day.
const DAY_SECONDS: i64 = 86_400;

/// An event's open and start times in seconds since midnight, `None` when unset. A start just
/// after midnight of an event that opens at 23h falls on the next day (`channel.cpp:4386-4387`).
fn window(event: &GrandPrixEvent) -> (Option<u32>, Option<u32>) {
    let seconds =
        |clock: GrandPrixClock| u32::from(clock.hour) * 3600 + u32::from(clock.minute) * 60;
    let open = (!event.open.is_empty()).then(|| seconds(event.open));
    let start = (!event.start.is_empty()).then(|| {
        let next_day = event.open.hour >= 23 && event.start.hour <= 1;
        seconds(event.start) + if next_day { 86_400 } else { 0 }
    });
    (open, start)
}

/// Whether a scheduled event takes entrants at `now` seconds into the day: from its open time
/// up to its start (`channel::requestEnterRoomGrandPrix`, `channel.cpp:4378-4395`).
#[must_use]
pub(crate) fn entry_open(event: &GrandPrixEvent, now: u32) -> bool {
    let (open, start) = window(event);
    open.is_none_or(|open| now >= open) && start.is_none_or(|start| now <= start)
}

/// Seconds from `now` to the event's start, zero once it is due or when it has none
/// (`RoomGrandPrix::RoomGrandPrix`, `room_grand_prix.cpp:44-63`).
#[must_use]
pub(crate) fn seconds_to_start(event: &GrandPrixEvent, now: u32) -> u32 {
    window(event).1.map_or(0, |start| start.saturating_sub(now))
}

/// Seconds until the next countdown notice when `remaining` are left: every half minute down
/// to forty seconds, then every ten down to eleven, then every second, landing on round
/// numbers (`RoomGrandPrix::count_down_to_start`, `room_grand_prix.cpp:660-712`).
#[must_use]
pub(crate) fn countdown_step(remaining: u32) -> u32 {
    let round = |interval: u32| match remaining % interval {
        0 => interval,
        rest => rest,
    };
    if remaining >= 40 {
        round(30)
    } else if remaining >= 11 {
        round(10)
    } else {
        1
    }
}

/// A player's overall place in a Grand Prix with other players: AI golfers and players ahead
/// on score, then on pang, with an exact tie going to the earlier seat
/// (`GrandPrix::requestCalculeRankPlace`, `grand_prix.cpp:881-895`).
pub(crate) fn field_position(
    field: &[GrandPrixBot],
    players: &[(u32, i32, u64)],
    own: (u32, i32, u64),
) -> u32 {
    let (seat, score, pang) = own;
    let players_ahead = players
        .iter()
        .filter(|(other, other_score, other_pang)| {
            *other != seat
                && (*other_score < score
                    || (*other_score == score
                        && (*other_pang > pang || (*other_pang == pang && *other < seat))))
        })
        .count();
    finishing_position(field, score, pang).saturating_add(u32::try_from(players_ahead).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_types_list_each_set_bit_and_type_zero_is_always_admitted() {
        let schedule = GrandPrixSchedule {
            event_types: 0b101,
            utc_offset_minutes: 0,
        };
        assert_eq!(schedule.active_types(), [1, 3]);
        assert!(schedule.admits(0) && schedule.admits(1) && schedule.admits(3));
        assert!(!schedule.admits(2) && !schedule.admits(17));
    }

    #[test]
    fn seconds_of_day_follow_the_schedule_offset() {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(86_400 * 3 + 3_600);
        let utc = GrandPrixSchedule::default();
        assert_eq!(utc.seconds_of_day(at), 3_600);
        let behind = GrandPrixSchedule {
            utc_offset_minutes: -180,
            ..utc
        };
        assert_eq!(behind.seconds_of_day(at), 86_400 - 2 * 3_600);
    }

    fn scheduled(open: (u16, u16), start: (u16, u16)) -> GrandPrixEvent {
        GrandPrixEvent {
            open: GrandPrixClock {
                hour: open.0,
                minute: open.1,
            },
            start: GrandPrixClock {
                hour: start.0,
                minute: start.1,
            },
            ..event((-3, 0, 3), 3)
        }
    }

    #[test]
    fn entry_is_open_from_the_open_time_to_the_start() {
        let event = scheduled((10, 0), (10, 10));
        assert!(!entry_open(&event, 9 * 3_600 + 59 * 60));
        assert!(entry_open(&event, 10 * 3_600));
        assert!(entry_open(&event, 10 * 3_600 + 600));
        assert!(!entry_open(&event, 10 * 3_600 + 601));
        assert_eq!(seconds_to_start(&event, 10 * 3_600 + 5 * 60), 300);
        assert_eq!(seconds_to_start(&event, 11 * 3_600), 0);
    }

    #[test]
    fn a_start_after_midnight_belongs_to_the_next_day() {
        let event = scheduled((23, 50), (0, 30));
        assert!(entry_open(&event, 23 * 3_600 + 55 * 60));
        assert_eq!(seconds_to_start(&event, 23 * 3_600 + 55 * 60), 35 * 60);
        assert!(!entry_open(&event, 12 * 3_600));
    }

    #[test]
    fn an_unscheduled_event_is_always_open_and_due() {
        let event = scheduled((0, 0), (0, 0));
        assert!(entry_open(&event, 12 * 3_600));
        assert_eq!(seconds_to_start(&event, 12 * 3_600), 0);
    }

    #[test]
    fn countdown_lands_on_round_numbers() {
        let mut remaining = 125;
        let mut notices = Vec::new();
        while remaining > 0 {
            notices.push(remaining);
            remaining -= countdown_step(remaining);
        }
        assert_eq!(
            notices,
            [125, 120, 90, 60, 30, 20, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1]
        );
    }

    #[test]
    fn field_position_counts_golfers_and_players_ahead() {
        let golfer = |score: i32, pang: u64| GrandPrixBot {
            id: 0,
            holes: Vec::new(),
            score,
            pang,
        };
        let field = [golfer(-2, 0), golfer(1, 0)];
        let players = [(1, 0, 100), (2, 0, 100), (3, -5, 0)];
        // Seat 3 leads everyone; seats 1 and 2 tie and the earlier seat goes first.
        assert_eq!(field_position(&field, &players, players[2]), 1);
        assert_eq!(field_position(&field, &players, players[0]), 3);
        assert_eq!(field_position(&field, &players, players[1]), 4);
    }
    use rand::SeedableRng as _;

    fn event(bot_scores: (i32, i32, i32), hole_count: u8) -> GrandPrixEvent {
        GrandPrixEvent {
            type_id: 0x100,
            link: 0x100,
            event_type: 0,
            hole_seconds: 0,
            name: "Rookie Cup".into(),
            ticket: (0, 0),
            natural_wind: false,
            short_game: false,
            rule: 0,
            course: 0,
            hole_mode: 0,
            hole_count,
            level: (0, 0),
            average_score: (0, 0),
            bot_scores,
            class: 1,
            rewards: Vec::new(),
            open: pangya_data::GrandPrixClock::default(),
            start: pangya_data::GrandPrixClock::default(),
            requires_clear: 0,
            locked: false,
        }
    }

    fn golfers() -> Vec<(u32, u32)> {
        (1..=40)
            .map(|id| (id, if id <= 20 { 1 } else { 2 }))
            .collect()
    }

    #[test]
    fn one_player_meets_twenty_nine_distinct_golfers_of_the_events_class_first() {
        let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(7);
        let field = simulate_field(
            &event((-1, 4, 12), 6),
            &golfers(),
            1,
            72.0,
            FieldCard {
                course: 0,
                holes: &[1, 2, 3, 4, 5, 6],
                par: 4,
            },
            &mut rng,
        );
        assert_eq!(field.len(), 29);
        let mut ids: Vec<u32> = field.iter().map(|golfer| golfer.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 29, "no golfer twice");
        assert!(
            (1..=20).all(|id| ids.contains(&id)),
            "every class-1 golfer is drawn first"
        );
    }

    #[test]
    fn every_card_covers_the_holes_within_their_range_and_sums_its_score() {
        let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(11);
        let holes = [3, 4, 5];
        let field = simulate_field(
            &event((0, 5, 10), 3),
            &golfers(),
            1,
            0.0,
            FieldCard {
                course: 6,
                holes: &holes,
                par: 4,
            },
            &mut rng,
        );
        for golfer in &field {
            assert_eq!(
                golfer
                    .holes
                    .iter()
                    .map(|hole| hole.hole)
                    .collect::<Vec<_>>(),
                [3, 4, 5]
            );
            assert!(golfer.holes.iter().all(|hole| hole.course == 6));
            assert!(
                golfer
                    .holes
                    .iter()
                    .all(|hole| (HOLE_BEST..=HOLE_WORST).contains(&hole.score))
            );
            assert_eq!(
                golfer.score,
                golfer.holes.iter().map(|hole| hole.score).sum::<i32>()
            );
        }
        assert!(
            field.windows(2).all(|pair| pair[0].score <= pair[1].score),
            "sorted best first"
        );
    }

    #[test]
    fn a_full_field_has_no_ai() {
        let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(1);
        assert!(
            simulate_field(
                &event((0, 5, 10), 3),
                &golfers(),
                30,
                72.0,
                FieldCard {
                    course: 0,
                    holes: &[1],
                    par: 4
                },
                &mut rng
            )
            .is_empty()
        );
    }

    #[test]
    fn the_position_counts_golfers_ahead_by_score_then_pang() {
        let golfer = |score: i32, pang: u64| GrandPrixBot {
            id: 1,
            holes: Vec::new(),
            score,
            pang,
        };
        let field = [
            golfer(-3, 0),
            golfer(-1, 500),
            golfer(-1, 100),
            golfer(2, 0),
        ];
        assert_eq!(finishing_position(&field, -5, 0), 1);
        assert_eq!(finishing_position(&field, -1, 300), 3);
        assert_eq!(finishing_position(&field, 9, 0), 5);
    }

    #[test]
    fn a_weak_room_softens_and_a_strong_room_sharpens_the_field() {
        let weak = scaled_scores(&event((-4, 4, 10), 18), 90.0);
        let strong = scaled_scores(&event((-4, 4, 10), 18), 60.0);
        assert!(
            weak.0 > strong.0 || weak.2 > strong.2,
            "{weak:?} vs {strong:?}"
        );
    }
}
