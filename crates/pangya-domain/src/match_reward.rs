//! The `retail-v1` match reward: Pang and experience as SuperSS-Dev pays them.
//!
//! Every citation is to `Acrisio-Filho--SuperSS-Dev/Server Lib/Game Server/`. The arithmetic
//! deliberately keeps SuperSS's single-precision float steps and its truncation after each one,
//! so the same inputs give the same figures as the reference.
//!
//! - **Experience** is the server's own figure. Versus pays `players × holes × stars`, scaled by
//!   the rates and then by `1 − 0.1 × place` (`GAME/versus.cpp:346-375`); a tournament pays the
//!   same without a placement factor (`GAME/tourney.cpp:513-567`, whose `i / size` factor is
//!   always one); Practice pays one per hole (`GAME/practice.cpp:277-301`); a Grand Prix pays a
//!   per-card amount by hole count (`GAME/grand_prix.cpp:1422-1477`). A hole sequence of one
//!   whose hole was not holed counts as none, and level 70 earns nothing. Match (team) play pays
//!   Versus's figure without the placement factor, and the losing team keeps `1 − 0.4` of it
//!   (`GAME/match.cpp:1128-1166`).
//! - **Pang** starts from the client's own cumulative shot-sync Pang and bonus Pang, which
//!   SuperSS stores as reported (`GAME/versus_base.cpp:3312-3313`). The server adds the
//!   course's clear bonus when the last hole is cleared (`UTIL/map.cpp:95-162`, `:258-276`; a
//!   Match pays it to both teams once its last hole is played, `GAME/match.cpp:399-426`) and
//!   scales the bonus by the rates (`GAME/game.cpp:1253-1265`); Practice keeps a third (a sixth
//!   in Hole Repeat) and a Rookie Grand Prix a third (`GAME/practice.cpp:94-115`,
//!   `GAME/grand_prix.cpp:672-676`). The caller bounds the client's figures before they reach
//!   this function.
//!
//! Per-player item and card rates are not inputs. Card bonuses are paid on top of the settled
//! reward by their own step ([`crate::CardRates`]); every item rate here is SuperSS's neutral
//! 100.

/// Ledger and match reason recorded for this formula.
pub const RETAIL_REWARD_FORMULA: &str = "retail-v1";

/// A rate of 100 percent: SuperSS's neutral server and item rate.
pub const NEUTRAL_RATE_PERCENT: u32 = 100;

/// Experience stops at the last level (`GAME/versus.cpp:369`, "o último level não ganha exp").
pub const LAST_LEVEL: u8 = 70;

/// Shuffle-course rooms add ten points to the Pang rate (`GAME/game.cpp:1262`).
const SHUFFLE_PANG_BONUS_PERCENT: u32 = 10;

/// SuperSS's `TRANSF_SERVER_RATE_VALUE` (`TYPE/game_type.hpp:57`): a percentage as a factor, with
/// zero and below read as one.
fn rate_factor(percent: u32) -> f32 {
    if percent == 0 {
        1.0
    } else {
        // Rates are configured percentages; f32 holds every value a server would set exactly.
        #[allow(clippy::cast_precision_loss)]
        let percent = percent as f32;
        percent / 100.0
    }
}

/// `(int)value` in C++ for the non-negative magnitudes this formula produces.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn truncate(value: f32) -> u64 {
    if value.is_finite() && value > 0.0 {
        value as u64
    } else {
        0
    }
}

/// A `u64` reward figure as SuperSS's float arithmetic sees it.
#[allow(clippy::cast_precision_loss)]
fn float(value: u64) -> f32 {
    value as f32
}

/// The kind of game a reward settles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailRewardMode {
    /// A versus (stroke) room.
    Versus,
    /// A team Match room. Set the context's mode with `lost: false`; each player's
    /// [`RetailRewardEvidence::team_lost`] decides it per seat.
    Match {
        /// The player's team lost; a draw loses for nobody (`GAME/match.cpp:1140-1141`).
        lost: bool,
    },
    /// A Practice card; Hole Repeat keeps a sixth of the Pang instead of a third.
    Practice {
        /// The room repeats one hole.
        hole_repeat: bool,
    },
    /// A tournament card.
    Tourney,
    /// A Grand Prix card; a Rookie event pays less of both.
    GrandPrix {
        /// The event is on the Rookie tab and is a normal (not special) Grand Prix.
        rookie: bool,
    },
}

/// What a course contributes to its rewards.
///
/// The Pang rate is kept as its `f32` bits so the value compares, hashes and persists exactly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCourseReward {
    /// Difficulty stars, `Course.iff` `star.star_num` (`TYPE/data_iff.h`, `struct Course`).
    pub star_num: u8,
    pang_rate_bits: u32,
    /// Clear bonus per hole (`UTIL/map.cpp:95-162`).
    pub clear_bonus: u32,
}

impl RetailCourseReward {
    /// A course's stars, `Course.iff` `rate_pang` and clear bonus.
    #[must_use]
    pub const fn new(star_num: u8, pang_rate: f32, clear_bonus: u32) -> Self {
        Self {
            star_num,
            pang_rate_bits: pang_rate.to_bits(),
            clear_bonus,
        }
    }

    /// A course with no stars, a neutral Pang rate and its reference clear bonus.
    #[must_use]
    pub const fn plain(course: u8) -> Self {
        Self::new(0, 1.0, clear_bonus(course))
    }

    /// `Course.iff` `rate_pang`; anything below one counts as one (`GAME/game.cpp:1259`).
    #[must_use]
    pub const fn pang_rate(self) -> f32 {
        f32::from_bits(self.pang_rate_bits)
    }

    /// The same course with another Pang rate.
    #[must_use]
    pub const fn with_pang_rate(self, pang_rate: f32) -> Self {
        Self {
            pang_rate_bits: pang_rate.to_bits(),
            ..self
        }
    }

    /// `1 + stars / 10` (`UTIL/map.cpp:93`).
    #[must_use]
    pub fn stars(self) -> f32 {
        1.0 + f32::from(self.star_num) / 10.0
    }
}

/// Clear bonus per hole of a course, by its zero-based wire ordinal (`UTIL/map.cpp:95-162`,
/// ordinals from `TYPE/pangya_game_st.h:2335-2359`). A course SuperSS does not list pays none.
#[must_use]
pub const fn clear_bonus(course: u8) -> u32 {
    match course {
        0 | 11 | 14 | 15 => 20,      // Blue Lagoon, Pink Wind, Ice Spa, Lost Seaway
        5 => 24,                     // West Wiz
        8 | 10 | 16 | 19..=21 => 40, // Ice Cannon, Shining Sand, Eastern Valley, Wiz City, Abbot Mine, Mystic Ruins
        1 | 6 => 50,                 // Blue Water, Blue Moon
        2 | 9 => 55,                 // Sepia Wind, White Wiz
        4 => 65,                     // Wiz Wiz
        7 | 18 => 70,                // Silvia Cannon, Ice Inferno
        3 | 13 => 80,                // Wind Hill, Deep Inferno
        17 => 360,                   // Chronicle 1 Chaos
        _ => 0,                      // Grand Zodiac and anything unlisted
    }
}

/// Server-wide rates in percent, artifacts included (`GAME/room.cpp:3694-3707`,
/// `GAME/game.cpp:835-866`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRewardRates {
    /// Experience rate.
    pub experience_percent: u32,
    /// Pang rate.
    pub pang_percent: u32,
}

impl Default for RetailRewardRates {
    fn default() -> Self {
        Self {
            experience_percent: NEUTRAL_RATE_PERCENT,
            pang_percent: NEUTRAL_RATE_PERCENT,
        }
    }
}

/// Everything one player's reward depends on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRewardInput {
    /// The kind of game.
    pub mode: RetailRewardMode,
    /// The course.
    pub course: RetailCourseReward,
    /// Holes on the card.
    pub hole_count: u8,
    /// Players the match started with, the reference's `m_player_order.size()`.
    pub players: u8,
    /// Zero-based finishing place.
    pub place: u8,
    /// The sequence number of the hole the player reached, zero if they never holed the first.
    pub holes_reached: u8,
    /// The player's level as the match ends.
    pub level: u8,
    /// The client's cumulative shot-sync Pang, already bounded by the caller.
    pub client_pang: u64,
    /// The client's cumulative shot-sync bonus Pang, already bounded by the caller.
    pub client_bonus_pang: u64,
    /// The player cleared the last hole with the client's clear-bonus flag set.
    pub cleared: bool,
    /// The room shuffles its course.
    pub shuffle: bool,
    /// Server rates.
    pub rates: RetailRewardRates,
}

/// The reward contract a match settles under, fixed when it begins.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RewardFormula {
    /// The original synthetic contracts, `solo-v1` and `stroke-two-v1`.
    #[default]
    Legacy,
    /// [`retail_reward_v1`].
    RetailV1,
}

/// What the server knows of a match's reward terms: the same for every player in it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRewardContext {
    /// The kind of game.
    pub mode: RetailRewardMode,
    /// The course.
    pub course: RetailCourseReward,
    /// The room shuffles its course.
    pub shuffle: bool,
    /// Server rates.
    pub rates: RetailRewardRates,
    /// Players in the tournament a solo card belongs to, which its experience scales with
    /// (`GAME/tourney.cpp:530`); one for Practice and the Grand Prix. A stroke match counts its
    /// own roster instead.
    pub card_field: u8,
}

/// One player's play as the match ends: how far they got and the client's bounded Pang.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailRewardEvidence {
    /// The sequence number of the hole reached, zero if the first was never holed.
    pub holes_reached: u8,
    /// Cumulative shot-sync Pang, after the server's bounds. The client's own field is a
    /// `u32` (SuperSS-Dev `ShotSyncData`).
    pub client_pang: u32,
    /// Cumulative shot-sync bonus Pang, after the server's bounds.
    pub client_bonus_pang: u32,
    /// The last hole was cleared with the client's clear-bonus flag.
    pub cleared: bool,
    /// Pang the server's bounds removed from the client's figures, kept for the record.
    pub pang_clamped: u32,
    /// The player's team lost a Match; ignored in every other mode.
    pub team_lost: bool,
}

impl RetailRewardContext {
    /// One player's complete reward input.
    #[must_use]
    pub const fn input(
        self,
        hole_count: u8,
        players: u8,
        place: u8,
        level: u8,
        evidence: RetailRewardEvidence,
    ) -> RetailRewardInput {
        let mode = match self.mode {
            RetailRewardMode::Match { .. } => RetailRewardMode::Match {
                lost: evidence.team_lost,
            },
            mode => mode,
        };
        RetailRewardInput {
            mode,
            course: self.course,
            hole_count,
            players,
            place,
            holes_reached: evidence.holes_reached,
            level,
            client_pang: evidence.client_pang as u64,
            client_bonus_pang: evidence.client_bonus_pang as u64,
            cleared: evidence.cleared,
            shuffle: self.shuffle,
            rates: self.rates,
        }
    }
}

/// One player's settled `retail-v1` reward.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailReward {
    /// Pang from play.
    pub pang: u64,
    /// Bonus Pang: the client's bonus, the clear bonus and every rate's gain.
    pub bonus_pang: u64,
    /// Experience.
    pub experience: u64,
}

impl RetailReward {
    /// Pang credited: play plus bonus (`GAME/game.cpp:1409-1416`).
    #[must_use]
    pub const fn total_pang(self) -> u64 {
        self.pang.saturating_add(self.bonus_pang)
    }
}

/// Settles one player's `retail-v1` reward.
#[must_use]
pub fn retail_reward_v1(input: RetailRewardInput) -> RetailReward {
    let (pang, bonus_pang) = pang(input);
    RetailReward {
        pang,
        bonus_pang,
        experience: experience(input),
    }
}

fn clear_bonus_pang(input: RetailRewardInput) -> u64 {
    if !input.cleared {
        return 0;
    }
    let per_card = u64::from(input.course.clear_bonus) * u64::from(input.hole_count);
    match input.mode {
        // `Map::calculeClearVS` (`UTIL/map.cpp:258-260`).
        RetailRewardMode::Versus => per_card * u64::from(input.players.saturating_sub(1)),
        // `Map::calculeClearMatch` (`UTIL/map.cpp:262-264`).
        RetailRewardMode::Match { .. } => per_card,
        // `Map::calculeClear30s` (`UTIL/map.cpp:266-274`), used by Practice, tournaments and the
        // Grand Prix (`GAME/practice.cpp:353-364`, `GAME/tourney_base.cpp:2259-2271`,
        // `GAME/grand_prix.cpp:946`).
        _ => per_card / 2,
    }
}

fn pang(input: RetailRewardInput) -> (u64, u64) {
    let course_rate = if input.course.pang_rate() >= 1.0 {
        input.course.pang_rate()
    } else {
        1.0
    };
    let server_pang = input.rates.pang_percent.saturating_add(if input.shuffle {
        SHUFFLE_PANG_BONUS_PERCENT
    } else {
        0
    });
    let rate = rate_factor(NEUTRAL_RATE_PERCENT) * rate_factor(server_pang) * course_rate;
    let pang = input.client_pang;
    let bonus = input
        .client_bonus_pang
        .saturating_add(clear_bonus_pang(input));
    let bonus = truncate((float(pang) * rate - float(pang)) + float(bonus) * rate);
    let share = match input.mode {
        RetailRewardMode::Practice { hole_repeat: true } => Some(1.0 / 6.0),
        RetailRewardMode::Practice { hole_repeat: false }
        | RetailRewardMode::GrandPrix { rookie: true } => Some(1.0 / 3.0),
        RetailRewardMode::Versus
        | RetailRewardMode::Match { .. }
        | RetailRewardMode::Tourney
        | RetailRewardMode::GrandPrix { rookie: false } => None,
    };
    match share {
        Some(share) => (
            truncate(float(pang) * share),
            truncate(float(bonus) * share),
        ),
        None => (pang, bonus),
    }
}

fn experience(input: RetailRewardInput) -> u64 {
    if input.level >= LAST_LEVEL {
        return 0;
    }
    let rates = rate_factor(NEUTRAL_RATE_PERCENT) * rate_factor(input.rates.experience_percent);
    let holes = u64::from(input.holes_reached);
    let players = u64::from(input.players);
    match input.mode {
        RetailRewardMode::Versus => {
            let exp = truncate(float(players * holes) * input.course.stars());
            let exp = truncate(float(exp) * rates);
            truncate(float(exp) * (1.0 - f32::from(input.place) * 0.1))
        }
        RetailRewardMode::Tourney => {
            let exp = truncate(float(players * holes) * input.course.stars());
            truncate(float(exp) * rates)
        }
        // `Match::requestFinishExpGame` (`GAME/match.cpp:1128-1166`): the losing team's
        // factor is the float `1.f - 0.4f`, kept as is.
        RetailRewardMode::Match { lost } => {
            let exp = truncate(float(players * holes) * input.course.stars());
            let exp = truncate(float(exp) * rates);
            let share = if lost { 1.0_f32 - 0.4_f32 } else { 1.0 };
            truncate(float(exp) * share)
        }
        // Practice ignores the course's stars and the field (`GAME/practice.cpp:280-297`).
        RetailRewardMode::Practice { .. } => truncate(
            float(holes)
                * rate_factor(input.rates.experience_percent)
                * rate_factor(NEUTRAL_RATE_PERCENT),
        ),
        RetailRewardMode::GrandPrix { rookie } => {
            // Only a finished card is paid (`GAME/grand_prix.cpp:1460-1462`).
            if input.holes_reached < input.hole_count {
                return 0;
            }
            let base: u64 = match input.hole_count {
                3 => 6,
                6 => 11,
                9 => 17,
                18 => 22,
                _ => 7,
            };
            let stars = input.course.stars().max(1.1);
            let stars = (stars - 1.1) * 0.375 + 1.0;
            let mut exp = truncate(float(base) * stars);
            if rookie {
                exp = truncate(float(exp) * 0.92);
            }
            // SuperSS applies the rates inside its per-player loop to the shared figure, so a
            // later player's rates compound on an earlier one's; each player's own rates once
            // is what it means.
            truncate(float(exp) * rates)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn versus(players: u8, place: u8, holes: u8) -> RetailRewardInput {
        RetailRewardInput {
            mode: RetailRewardMode::Versus,
            course: RetailCourseReward::new(1, 1.0, 20),
            hole_count: holes,
            players,
            place,
            holes_reached: holes,
            level: 10,
            client_pang: 500,
            client_bonus_pang: 30,
            cleared: false,
            shuffle: false,
            rates: RetailRewardRates::default(),
        }
    }

    /// `(int)(4 × 18 × 1.1)` = 79, then −10% per place, truncated.
    #[test]
    fn versus_experience_follows_field_holes_stars_and_place() {
        let places: Vec<u64> = (0..4)
            .map(|place| retail_reward_v1(versus(4, place, 18)).experience)
            .collect();
        assert_eq!(places, [79, 71, 63, 55]);
    }

    #[test]
    fn versus_server_rate_scales_experience_before_place() {
        let mut input = versus(2, 1, 9);
        input.rates.experience_percent = 200;
        // (int)(2 × 9 × 1.1) = 19; × 2 = 38; × 0.9 = 34.
        assert_eq!(retail_reward_v1(input).experience, 34);
    }

    fn team_match(players: u8, place: u8, holes: u8, lost: bool) -> RetailRewardInput {
        RetailRewardInput {
            mode: RetailRewardMode::Match { lost },
            ..versus(players, place, holes)
        }
    }

    /// `(int)(4 × 18 × 1.1)` = 79 whatever the place; the losing team keeps `(int)(79 × 0.6)`.
    #[test]
    fn match_experience_ignores_place_and_cuts_the_losing_team() {
        let won: Vec<u64> = (0..4)
            .map(|place| retail_reward_v1(team_match(4, place, 18, false)).experience)
            .collect();
        assert_eq!(won, [79; 4]);
        assert_eq!(retail_reward_v1(team_match(4, 3, 18, true)).experience, 47);
    }

    #[test]
    fn match_rates_apply_before_the_losing_cut() {
        let mut input = team_match(2, 0, 9, true);
        input.rates.experience_percent = 200;
        // (int)(2 × 9 × 1.1) = 19; × 2 = 38; × 0.6 = 22.
        assert_eq!(retail_reward_v1(input).experience, 22);
    }

    #[test]
    fn match_clear_bonus_is_per_hole_without_opponents() {
        let mut input = team_match(4, 0, 9, true);
        input.cleared = true;
        // 20 × 9 = 180 on top of the client's 30, and the Pang is not shared.
        let reward = retail_reward_v1(input);
        assert_eq!((reward.pang, reward.bonus_pang), (500, 210));
    }

    #[test]
    fn a_match_context_takes_each_seats_loss_from_its_evidence() {
        let context = RetailRewardContext {
            mode: RetailRewardMode::Match { lost: false },
            course: RetailCourseReward::new(1, 1.0, 20),
            shuffle: false,
            rates: RetailRewardRates::default(),
            card_field: 1,
        };
        let lost = RetailRewardEvidence {
            team_lost: true,
            ..RetailRewardEvidence::default()
        };
        assert_eq!(
            context.input(3, 4, 0, 10, lost).mode,
            RetailRewardMode::Match { lost: true }
        );
        assert_eq!(
            context
                .input(3, 4, 0, 10, RetailRewardEvidence::default())
                .mode,
            RetailRewardMode::Match { lost: false }
        );
        let versus = RetailRewardContext {
            mode: RetailRewardMode::Versus,
            ..context
        };
        assert_eq!(
            versus.input(3, 4, 0, 10, lost).mode,
            RetailRewardMode::Versus
        );
    }

    #[test]
    fn the_last_level_earns_no_experience() {
        let mut input = versus(4, 0, 18);
        input.level = LAST_LEVEL;
        assert_eq!(retail_reward_v1(input).experience, 0);
    }

    #[test]
    fn a_player_who_never_holed_the_first_hole_earns_no_versus_experience() {
        let mut input = versus(4, 0, 18);
        input.holes_reached = 0;
        assert_eq!(retail_reward_v1(input).experience, 0);
    }

    #[test]
    fn neutral_rates_leave_client_pang_as_reported() {
        let reward = retail_reward_v1(versus(2, 0, 3));
        assert_eq!((reward.pang, reward.bonus_pang), (500, 30));
        assert_eq!(reward.total_pang(), 530);
    }

    #[test]
    fn versus_clear_bonus_scales_with_holes_and_opponents() {
        let mut input = versus(3, 0, 9);
        input.cleared = true;
        // 20 × 9 × (3 − 1) = 360 on top of the client's 30.
        assert_eq!(retail_reward_v1(input).bonus_pang, 390);
    }

    #[test]
    fn pang_rate_gain_is_paid_as_bonus() {
        let mut input = versus(2, 0, 3);
        input.rates.pang_percent = 150;
        // (500 × 1.5 − 500) + 30 × 1.5 = 250 + 45.
        let reward = retail_reward_v1(input);
        assert_eq!((reward.pang, reward.bonus_pang), (500, 295));
    }

    #[test]
    fn course_pang_rate_and_shuffle_compound() {
        let mut input = versus(2, 0, 3);
        input.course = input.course.with_pang_rate(1.1);
        input.shuffle = true;
        input.client_bonus_pang = 0;
        // (500 × 1.1 × 1.1 − 500) = 105 in f32.
        assert_eq!(retail_reward_v1(input).bonus_pang, 105);
    }

    #[test]
    fn a_course_rate_below_one_counts_as_one() {
        let mut input = versus(2, 0, 3);
        input.course = input.course.with_pang_rate(0.5);
        assert_eq!(retail_reward_v1(input).bonus_pang, 30);
    }

    #[test]
    fn practice_pays_a_hole_each_and_a_third_of_the_pang() {
        let mut input = versus(1, 0, 9);
        input.mode = RetailRewardMode::Practice { hole_repeat: false };
        input.cleared = true;
        let reward = retail_reward_v1(input);
        assert_eq!(reward.experience, 9);
        // Bonus: 30 + 20 × 9 / 2 = 120; a third of each.
        assert_eq!((reward.pang, reward.bonus_pang), (166, 40));
    }

    #[test]
    fn hole_repeat_keeps_a_sixth_of_the_pang() {
        let mut input = versus(1, 0, 3);
        input.mode = RetailRewardMode::Practice { hole_repeat: true };
        let reward = retail_reward_v1(input);
        assert_eq!((reward.pang, reward.bonus_pang), (83, 5));
    }

    #[test]
    fn tourney_has_no_place_factor() {
        let mut input = versus(4, 3, 18);
        input.mode = RetailRewardMode::Tourney;
        assert_eq!(retail_reward_v1(input).experience, 79);
    }

    #[test]
    fn grand_prix_pays_its_card_table_compressed_by_stars() {
        let mut input = versus(1, 0, 18);
        input.mode = RetailRewardMode::GrandPrix { rookie: false };
        input.course.star_num = 5;
        // stars 1.5 → (1.5 − 1.1) × 0.375 + 1 = 1.15; (int)(22 × 1.15) = 25.
        assert_eq!(retail_reward_v1(input).experience, 25);
        input.mode = RetailRewardMode::GrandPrix { rookie: true };
        // (int)(25 × 0.92) = 23, and a third of the Pang.
        let reward = retail_reward_v1(input);
        assert_eq!(reward.experience, 23);
        assert_eq!(reward.pang, 166);
    }

    #[test]
    fn an_unfinished_grand_prix_card_earns_no_experience() {
        let mut input = versus(1, 0, 9);
        input.mode = RetailRewardMode::GrandPrix { rookie: false };
        input.holes_reached = 8;
        assert_eq!(retail_reward_v1(input).experience, 0);
    }

    #[test]
    fn clear_bonus_table_matches_the_reference() {
        assert_eq!(clear_bonus(0), 20);
        assert_eq!(clear_bonus(3), 80);
        assert_eq!(clear_bonus(17), 360);
        assert_eq!(clear_bonus(64), 0);
        assert_eq!(clear_bonus(12), 0);
    }
}
