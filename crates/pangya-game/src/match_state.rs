//! Pure, deterministic state for the local synthetic solo card.
//!
//! A room actor is the sole owner of this value. It contains no clock, I/O, repository,
//! synchronization, or client-provided reward/score state.

use std::time::Duration;

use pangya_domain::{
    AbortMatch, AccountId, BeginSoloMatch, CommitSoloHole, MatchAbortReason, MatchId,
    MatchResultKey, MatchSeed, SoloMatchResult, StrokeCount, Weather, WindConditions,
};
use pangya_protocol::{ShotAction, ShotResult};

use crate::reward_tally::{PangTally, RetailRewardConfig, ShotPangSample};
use rand::{RngCore as _, SeedableRng as _};
use rand_chacha::ChaCha12Rng;
use thiserror::Error;

/// Loading may never reserve a room for longer than this hard cap.
pub const LOADING_TIMEOUT_HARD_CAP: Duration = Duration::from_secs(300);
/// The gameplay protocol and state machine cap a solo hole at thirty strokes.
pub const MAX_SOLO_STROKES: u8 = 30;

/// Stable deterministic weather and wind for a persisted match seed.
///
/// This algorithm is part of the persisted match contract: initialize the explicitly pinned
/// `rand_chacha` 0.3 `ChaCha12Rng` directly from the 32 seed bytes, extract three consecutive
/// little-endian RNG `u32` values through `next_u32`, then use fixed modulo reductions of 3,
/// 151, and 360 for weather, speed tenths, and angle degrees respectively. The small modulo bias
/// is intentional and must not be replaced by distribution helpers whose extraction may change.
///
/// These persisted conditions are not what a retail client is shown: its per-hole wind comes
/// from [`retail_hole_wind`].
///
/// # Errors
/// Returns [`SoloMatchError::DeterministicConditionsInvariant`] if the fixed reductions no longer
/// satisfy the checked wind domain bounds.
pub fn deterministic_conditions(
    seed: MatchSeed,
) -> Result<(Weather, WindConditions), SoloMatchError> {
    let mut rng = ChaCha12Rng::from_seed(*seed.as_bytes());
    let weather = match rng.next_u32() % 3 {
        0 => Weather::Clear,
        1 => Weather::Cloudy,
        _ => Weather::Rain,
    };
    let speed_tenths = (rng.next_u32() % 151) as u16;
    let angle_degrees = (rng.next_u32() % 360) as u16;
    // Both modulo ranges are subsets of the current domain constructor bounds. Propagate an
    // explicit invariant failure rather than silently substituting different persisted input if
    // those bounds ever change.
    let wind = WindConditions::new(speed_tenths, angle_degrees)
        .map_err(|_| SoloMatchError::DeterministicConditionsInvariant)?;
    Ok((weather, wind))
}

/// Number of retail wind strengths a hole is drawn from: wire `0..=8`, shown as 1–9 m.
///
/// SuperSS-Dev `GAME/course.cpp:35` defaults `m_wind_range` to `{ 0, 9 }` and
/// `Course::shuffleWind` (`GAME/course.cpp:128-151`) draws `range[0] + rand % (range[1] -
/// range[0])`. The value is zero-based: `GAME/versus_base.cpp:360` logs it as `wind + 1` metres,
/// and the Grand Prix "only 1 m" rule (`GAME/course.cpp:391`) narrows the range to `{ 0, 1 }`.
pub const RETAIL_WIND_STRENGTHS: u8 = 9;
/// Number of retail wind headings: wire `0..=254`, a fraction of a full turn, not degrees.
///
/// SuperSS-Dev `TYPE/hole_type.hpp:22` sets `LIMIT_DEGREE = 255` and `Course::shuffleWind`
/// draws `rand % LIMIT_DEGREE` (`GAME/course.cpp:148`); pangbox draws `rand.Intn(256)`
/// (`game/room/room.go:905`). Both put the value straight into `0x005B`'s `u16`.
pub const RETAIL_WIND_HEADINGS: u8 = 255;

/// Orchid Blossom artifact: wind of 1–8 m (SuperSS-Dev `GAME/course.cpp:20`, `:365-367`).
pub const ARTIFACT_ORCHID_BLOSSOM: u32 = 0x1A00_01A4;
/// Penne Abacus artifact: odd wind only (`GAME/course.cpp:21`, `:368-370`).
pub const ARTIFACT_PENNE_ABACUS: u32 = 0x1A00_01A6;
/// Titan Windmill artifact: even wind only (`GAME/course.cpp:22`, `:371-373`).
pub const ARTIFACT_TITAN_WINDMILL: u32 = 0x1A00_01A8;
/// Grand Prix rule: every hole blows 1 m (`GAME/course.cpp:24`, `:390-392`).
pub const GRAND_PRIX_RULE_ONLY_1M: u32 = 0x1A00_0265;
/// Grand Prix rule: super wind of 10–15 m (`GAME/course.cpp:25`, `:393-396`).
pub const GRAND_PRIX_RULE_SUPER_WIND: u32 = 0x1A00_0266;
/// Grand Prix rule: wind of 3–5 m (`GAME/course.cpp:28`, `:400-403`).
pub const GRAND_PRIX_RULE_WIND_3M_TO_5M: u32 = 0x1A00_028F;
/// Grand Prix rule: wind of 7–9 m (`GAME/course.cpp:29`, `:404-406`).
pub const GRAND_PRIX_RULE_WIND_7M_TO_9M: u32 = 0x1A00_0290;

/// Which displayed wind strengths (`strength + 1` metres) a range keeps.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum WindParity {
    #[default]
    Any,
    /// Odd metres only (`m_wind_flag == 1`).
    Odd,
    /// Even metres only (`m_wind_flag == 2`).
    Even,
}

/// The zero-based wind strengths one room's holes are drawn from.
///
/// A port of SuperSS-Dev `Course::init_hole` (`GAME/course.cpp:364-418`) and
/// `Course::shuffleWind` (`:128-151`). Strengths run from `low` up to, not including, `high`,
/// optionally restricted to odd or even metres.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindRange {
    low: u8,
    high: u8,
    parity: WindParity,
}

impl Default for WindRange {
    fn default() -> Self {
        Self::RETAIL_DEFAULT
    }
}

impl WindRange {
    /// 1–9 m, any strength: SuperSS-Dev `m_wind_range{ 0, 9 }` (`GAME/course.cpp:35`).
    pub const RETAIL_DEFAULT: Self = Self {
        low: 0,
        high: RETAIL_WIND_STRENGTHS,
        parity: WindParity::Any,
    };

    /// The range a room's holes are drawn from.
    ///
    /// `artifact_id` is the room's artifact, which for a Grand Prix room is the event's rule
    /// (SuperSS-Dev `GAME/channel.cpp:4491` stores `gp->rule` as the room's artifact, and so
    /// does this server). The artifact applies first; a Grand Prix rule then overrides it; a
    /// room outside a Grand Prix in a rookie channel is capped at 1–5 m instead
    /// (`GAME/course.cpp:418-419`, fed from `GAME/channel.cpp:981-983`).
    #[must_use]
    pub const fn for_room(artifact_id: u32, grand_prix: bool, rookie_channel: bool) -> Self {
        let mut range = Self::RETAIL_DEFAULT;
        match artifact_id {
            ARTIFACT_ORCHID_BLOSSOM => range.high = 8,
            ARTIFACT_PENNE_ABACUS => range.parity = WindParity::Odd,
            ARTIFACT_TITAN_WINDMILL => range.parity = WindParity::Even,
            _ => {}
        }
        if grand_prix {
            match artifact_id {
                GRAND_PRIX_RULE_ONLY_1M => range.high = 1,
                GRAND_PRIX_RULE_SUPER_WIND => {
                    range.low = 9;
                    range.high = 15;
                }
                GRAND_PRIX_RULE_WIND_3M_TO_5M => {
                    range.low = 2;
                    range.high = 5;
                }
                GRAND_PRIX_RULE_WIND_7M_TO_9M => range.low = 6,
                _ => {}
            }
        } else if rookie_channel {
            range.high = 5;
        }
        range
    }

    /// Whether `strength` (zero-based) can be drawn from this range.
    #[must_use]
    pub const fn contains(self, strength: u8) -> bool {
        if strength < self.low || strength >= self.high {
            return false;
        }
        // The client shows `strength + 1` metres; `shuffleWind` redraws until that is odd or
        // even (`GAME/course.cpp:134-139`).
        match self.parity {
            WindParity::Any => true,
            WindParity::Odd => strength.is_multiple_of(2),
            WindParity::Even => !strength.is_multiple_of(2),
        }
    }

    /// Picks the `index % count`-th allowed strength, which is uniform over the allowed set
    /// just as SuperSS's redraw loop is. Falls back to the lowest strength if the range is
    /// ever empty, which no reference combination produces.
    fn pick(self, index: u32) -> u8 {
        let allowed = || (self.low..self.high).filter(|strength| self.contains(*strength));
        let count = allowed().count();
        let Ok(count) = u32::try_from(count) else {
            return self.low;
        };
        if count == 0 {
            return self.low;
        }
        allowed().nth((index % count) as usize).unwrap_or(self.low)
    }
}

/// The wind one hole of a retail card is played under, in `0x005B`'s own units.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HoleWindDraw {
    strength: u8,
    heading: u8,
}

impl HoleWindDraw {
    /// Zero-based wind strength; the client shows `strength + 1` metres.
    #[must_use]
    pub const fn strength(self) -> u8 {
        self.strength
    }

    /// Bearing in 255ths of a turn.
    #[must_use]
    pub const fn heading(self) -> u8 {
        self.heading
    }
}

/// First `ChaCha` stream used for per-hole wind; stream zero belongs to
/// [`deterministic_conditions`] and must stay untouched.
const RETAIL_WIND_STREAM_BASE: u64 = 0x5749_4e44_0000_0000;

/// Draws the wind for one hole of a retail card.
///
/// Every reference server draws a fresh strength and bearing for each hole
/// (SuperSS-Dev `GAME/course.cpp:520-526` calls `shuffleWind` once per hole; pangbox draws in
/// every `startHole`, `game/room/room.go:901-906`). The draw is keyed by the match seed and the
/// one-based hole, so every player in a match — and a hole re-sent after a reconnect — sees the
/// same wind, while different holes are independent. Natural wind does not change the draw:
/// SuperSS only uses that room flag for the client's wind-rose display and map statistics
/// (`GAME/channel.cpp:1478-1481`, `GAME/game.cpp:1811-1824`). `range` narrows the strength as
/// the room's artifact, Grand Prix rule or channel requires.
#[must_use]
pub fn retail_hole_wind(seed: MatchSeed, hole: u8, range: WindRange) -> HoleWindDraw {
    let mut rng = ChaCha12Rng::from_seed(*seed.as_bytes());
    rng.set_stream(RETAIL_WIND_STREAM_BASE | u64::from(hole));
    let strength = range.pick(rng.next_u32());
    let heading = (rng.next_u32() % u32::from(RETAIL_WIND_HEADINGS)) as u8;
    HoleWindDraw { strength, heading }
}

/// SuperSS-Dev's default server rain rate (`pangya_config.ChuvaRate DEFAULT 100`,
/// `bk-squema-postgres.sql`).
pub const SERVER_RAIN_RATE: u32 = 100;

/// What decides a card's rain: the room's rain rate and whether rain carries to the next hole.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RainTerms {
    /// Rain weight against four clear weights of `1000 − rate` (`GAME/course.cpp:432-439`):
    /// the server rate plus every player's rain-rate effects (`GAME/game.cpp:650-745`).
    pub rate: u32,
    /// A rainy hole is followed by another rainy hole (`GAME/game.cpp:760-830`).
    pub persist: bool,
}

impl Default for RainTerms {
    fn default() -> Self {
        Self {
            rate: SERVER_RAIN_RATE,
            persist: false,
        }
    }
}

/// Special card effect that adds its amount to the room's rain rate (`GAME/game.cpp:709-722`).
pub const CARD_EFFECT_RAIN_RATE: u16 = 19;
/// Special card effect that carries a hole's rain to the next (`GAME/game.cpp:817-830`).
pub const CARD_EFFECT_RAIN_PERSISTS: u16 = 31;

impl RainTerms {
    /// Adds one player's running special cards: each rain-rate card adds its amount, and any
    /// persisting card makes rain persist for the whole card.
    pub fn add_cards(&mut self, cards: impl IntoIterator<Item = (u16, u16)>) {
        for (effect, amount) in cards {
            match effect {
                CARD_EFFECT_RAIN_RATE => self.rate = self.rate.saturating_add(u32::from(amount)),
                CARD_EFFECT_RAIN_PERSISTS => self.persist = true,
                _ => {}
            }
        }
    }
}

/// Devil Wings, one per character (SuperSS-Dev `GAME/game.cpp:75`): +10 rain rate, and rain
/// persists.
const DEVIL_WINGS: [u32; 13] = [
    0x0801_6801,
    0x0805_8801,
    0x0809_8801,
    0x080d_c801,
    0x0811_8801,
    0x0816_0801,
    0x0819_0801,
    0x081e_2801,
    0x0821_4801,
    0x0825_4801,
    0x082d_480d,
    0x0831_4801,
    0x0839_c801,
];
/// Obsidian Wings (`GAME/game.cpp:76`): +10, persists.
const OBSIDIAN_WINGS: [u32; 14] = [
    0x0801_680c,
    0x0805_880c,
    0x0809_880c,
    0x080d_c80c,
    0x0811_880c,
    0x0816_080c,
    0x0819_080c,
    0x081e_280c,
    0x0821_480c,
    0x0825_480c,
    0x0829_480c,
    0x082d_4806,
    0x0831_480a,
    0x0839_c80a,
];
/// Corrupt Wings (`GAME/game.cpp:77`): +15, persists.
const CORRUPT_WINGS: [u32; 14] = [
    0x0801_6810,
    0x0805_8810,
    0x0809_8810,
    0x080d_c810,
    0x0811_8810,
    0x0816_0810,
    0x0819_0810,
    0x081e_2810,
    0x0821_4810,
    0x0825_4810,
    0x0829_4812,
    0x082d_4803,
    0x0831_480d,
    0x0839_c80d,
];
/// Hasegawa Chirain (`GAME/game.cpp:78`): +10, persists.
const HASEGAWA_CHIRAIN: [u32; 2] = [0x0819_0809, 0x0825_4808];
/// Hat Spooky Halloween (`GAME/game.cpp:79`): +10, persists. SuperSS notes it was meant for the
/// Halloween season only but applies it all year, and so does this port.
const HAT_SPOOKY_HALLOWEEN: [u32; 10] = [
    0x0801_880b,
    0x0805_a832,
    0x0809_a835,
    0x080d_084c,
    0x0811_a831,
    0x0815_a062,
    0x0818_e05c,
    0x081d_8837,
    0x0821_2059,
    0x0825_2026,
];
/// Poltergeist mascot: +10 (`GAME/game.cpp:725-733`; the same Halloween note).
const MASCOT_POLTERGEIST: u32 = 0x4000_0029;
/// Big Black Papel caddie: +10 (`GAME/game.cpp:735-743`).
const CADDIE_BIG_BLACK_PAPEL: u32 = 0x1C00_000E;

impl RainTerms {
    /// Adds one player's equipment, as `Game::initPlayersItemRainRate` and
    /// `initPlayersItemRainPersistNextHole` read it (`GAME/game.cpp:650-830`): each listed
    /// character part, the Poltergeist mascot and the Big Black Papel caddie add to the rate,
    /// and any of the wings, Hasegawa Chirain or the Spooky Halloween hat makes rain persist.
    pub fn add_equipment(&mut self, parts: &[u32], caddie: Option<u32>, mascot: Option<u32>) {
        let worn = |set: &[u32]| parts.iter().any(|part| set.contains(part));
        for (set, points, persists) in [
            (&DEVIL_WINGS[..], 10, true),
            (&OBSIDIAN_WINGS[..], 10, true),
            (&CORRUPT_WINGS[..], 15, true),
            (&HASEGAWA_CHIRAIN[..], 10, true),
            (&HAT_SPOOKY_HALLOWEEN[..], 10, true),
        ] {
            if worn(set) {
                self.rate = self.rate.saturating_add(points);
                self.persist |= persists;
            }
        }
        if mascot == Some(MASCOT_POLTERGEIST) {
            self.rate = self.rate.saturating_add(10);
        }
        if caddie == Some(CADDIE_BIG_BLACK_PAPEL) {
            self.rate = self.rate.saturating_add(10);
        }
    }
}

/// `ChaCha` stream used for a card's weather; distinct from stream zero and the wind streams.
const RETAIL_WEATHER_STREAM: u64 = 0x5745_4154_4845_5200;

/// Draws a whole card's weather, one entry per hole; holes past the card are clear.
///
/// A port of SuperSS-Dev `Course::init_hole` (`GAME/course.cpp:428-490`). Each hole spins a
/// lottery of four clear entries weighted `1000 − rate` (one if the rate reaches 1000, all of
/// it if the rate is zero) against one rain entry weighted `rate`. With rain persisting, a rainy
/// hole makes the next one rainy too, after which the hole draws normally again. A clear hole
/// right before a rainy one turns cloudy. Keyed by the match seed, so every player sees the
/// same sky.
#[must_use]
pub fn retail_card_weather(seed: MatchSeed, hole_count: u8, rain: RainTerms) -> [Weather; 18] {
    let mut rng = ChaCha12Rng::from_seed(*seed.as_bytes());
    rng.set_stream(RETAIL_WEATHER_STREAM);
    let clear = if rain.rate == 0 {
        1000
    } else if rain.rate < 1000 {
        1000 - rain.rate
    } else {
        1
    };
    let total = u64::from(clear) * 4 + u64::from(rain.rate);
    let mut card = [Weather::Clear; 18];
    let mut persisting = false;
    for hole in 0..usize::from(hole_count.min(18)) {
        let spin = u64::from(rng.next_u32()) % total;
        let mut weather = if spin < u64::from(clear) * 4 {
            Weather::Clear
        } else {
            Weather::Rain
        };
        if persisting || weather == Weather::Rain {
            if !persisting && weather == Weather::Rain && rain.persist {
                persisting = true;
            } else if persisting {
                weather = Weather::Rain;
                persisting = false;
            }
            if hole > 0 && card[hole - 1] == Weather::Clear {
                card[hole - 1] = Weather::Cloudy;
            }
        }
        card[hole] = weather;
    }
    card
}

/// Immutable, checked reservation used before calling `MatchRepository::begin_solo`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SoloStartPlan {
    begin: BeginSoloMatch,
    loading_timeout: Duration,
    max_strokes: u8,
    retail: Option<(pangya_domain::RetailRewardContext, RetailRewardConfig)>,
}

impl SoloStartPlan {
    /// Validates all local bounds and the deterministic conditions embedded in the begin request.
    ///
    /// # Errors
    /// Returns [`SoloMatchError::InvalidPlan`] for a zero/over-cap or sub-millisecond loading
    /// timeout, a stroke cap outside `1..=30`, or conditions that do not match the seed. Propagates
    /// [`SoloMatchError::DeterministicConditionsInvariant`] if seed derivation violates the checked
    /// wind domain bounds.
    pub fn new(
        begin: BeginSoloMatch,
        loading_timeout: Duration,
        max_strokes: u8,
    ) -> Result<Self, SoloMatchError> {
        let timeout_ms = loading_timeout.as_millis();
        let valid_timeout = !loading_timeout.is_zero()
            && loading_timeout <= LOADING_TIMEOUT_HARD_CAP
            && timeout_ms != 0
            && timeout_ms <= u128::from(u32::MAX);
        let expected = deterministic_conditions(begin.seed())?;
        if !valid_timeout
            || !(1..=MAX_SOLO_STROKES).contains(&max_strokes)
            || expected != (begin.weather(), begin.wind())
        {
            return Err(SoloMatchError::InvalidPlan);
        }
        Ok(Self {
            begin,
            loading_timeout,
            max_strokes,
            retail: None,
        })
    }

    /// The same plan settled under `retail-v1`: the begin request records the formula, and the
    /// card's shot-sync Pang is bounded by `config`.
    #[must_use]
    pub fn with_retail(
        mut self,
        context: pangya_domain::RetailRewardContext,
        config: RetailRewardConfig,
    ) -> Self {
        self.begin = self
            .begin
            .with_reward_formula(pangya_domain::RewardFormula::RetailV1);
        self.retail = Some((context, config));
        self
    }

    /// The `retail-v1` terms, when the card settles under them.
    #[must_use]
    pub const fn retail(&self) -> Option<(pangya_domain::RetailRewardContext, RetailRewardConfig)> {
        self.retail
    }

    /// Immutable repository begin request.
    #[must_use]
    pub const fn begin(&self) -> &BeginSoloMatch {
        &self.begin
    }

    /// Checked actor loading timeout.
    #[must_use]
    pub const fn loading_timeout(&self) -> Duration {
        self.loading_timeout
    }

    /// Checked authoritative stroke cap.
    #[must_use]
    pub const fn max_strokes(&self) -> u8 {
        self.max_strokes
    }
}

/// Public phase projection without exposing mutable implementation details.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SoloMatchPhase {
    /// No reserved, active, or unacknowledged aborted match.
    Open,
    /// A begin request is reserved while persistence is attempted.
    Starting,
    /// Begin was confirmed and loading is deadline-bound by the room actor.
    Loading,
    /// Waiting for the exact next action sequence.
    AwaitAction {
        /// Required action sequence.
        sequence: u32,
    },
    /// Waiting for the result matching the accepted action.
    AwaitResult {
        /// Required result sequence.
        sequence: u32,
    },
    /// The ball was holed or the authoritative stroke cap was reached.
    HoleComplete,
    /// A commit request has been prepared and awaits repository output.
    ResultsPendingCommit,
    /// An abort request remains available until explicitly acknowledged or room close.
    Aborted,
}

/// Whether a relay was newly accepted or was an exact idempotent replay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelayDisposition {
    /// State advanced and the server stroke/accounting rules were applied once.
    Accepted,
    /// The exact last accepted value was replayed; state and stroke count did not change.
    Duplicate,
}

/// Stable match transition rejection.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum SoloMatchError {
    /// Fixed RNG reductions no longer satisfy the checked wind domain bounds.
    #[error("deterministic solo conditions violate domain invariants")]
    DeterministicConditionsInvariant,
    /// The start plan violates a fixed local bound or deterministic condition.
    #[error("solo match start plan is invalid")]
    InvalidPlan,
    /// The command is invalid in the current phase.
    #[error("solo match command is invalid in the current phase")]
    InvalidPhase,
    /// Match or result identity did not exactly match the reservation.
    #[error("solo match identity does not match")]
    IdentityMismatch,
    /// Account identity did not match the authenticated room owner.
    #[error("solo match account does not match")]
    AccountMismatch,
    /// A shot sequence was skipped, stale, or did not match its pending action.
    #[error("solo shot sequence is invalid")]
    InvalidSequence,
    /// A repeated sequence carried different content.
    #[error("solo shot replay conflicts with accepted content")]
    ConflictingReplay,
    /// Loading progress was not exactly one hundred.
    #[error("solo loading progress must be exactly 100")]
    InvalidProgress,
    /// Checked stroke construction failed despite local bounds.
    #[error("solo stroke count is invalid")]
    InvalidStrokes,
    /// The caller is not an authenticated room member.
    #[error("solo command caller is not a room member")]
    NotMember,
    /// The caller is not the authoritative room owner.
    #[error("solo command requires the room owner")]
    NotOwner,
    /// Solo start requires exactly one room member.
    #[error("solo match requires exactly one room member")]
    NotSolo,
    /// A bounded actor queue was full.
    #[error("solo match command queue is full")]
    QueueFull,
    /// The owning room actor closed.
    #[error("solo match room is closed")]
    Closed,
    /// A bounded actor command deadline elapsed.
    #[error("solo match command timed out")]
    Timeout,
}

#[derive(Clone, Debug, PartialEq)]
enum ActivePhase {
    Starting,
    Loading,
    AwaitAction,
    AwaitResult(ShotAction),
    HoleComplete,
    ResultsPendingCommit,
}

#[derive(Clone, Debug, PartialEq)]
struct ActiveMatch {
    plan: SoloStartPlan,
    phase: ActivePhase,
    expected_sequence: u32,
    /// Strokes in the currently active hole.
    strokes: u8,
    /// Strokes accumulated across every completed and current hole.
    total_strokes: u16,
    /// One-based hole currently being played.
    current_hole: u8,
    last_action: Option<ShotAction>,
    last_result: Option<ShotResult>,
    /// The card's bounded shot-sync Pang.
    pang: PangTally,
}

/// Pure solo match aggregate owned exclusively by one room actor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SoloMatchState {
    active: Option<ActiveMatch>,
    pending_abort: Option<AbortMatch>,
}

impl SoloMatchState {
    /// Constructs open match state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active: None,
            pending_abort: None,
        }
    }

    /// Current stable phase projection.
    #[must_use]
    pub fn phase(&self) -> SoloMatchPhase {
        if self.pending_abort.is_some() {
            return SoloMatchPhase::Aborted;
        }
        self.active
            .as_ref()
            .map_or(SoloMatchPhase::Open, |active| match &active.phase {
                ActivePhase::Starting => SoloMatchPhase::Starting,
                ActivePhase::Loading => SoloMatchPhase::Loading,
                ActivePhase::AwaitAction => SoloMatchPhase::AwaitAction {
                    sequence: active.expected_sequence,
                },
                ActivePhase::AwaitResult(action) => SoloMatchPhase::AwaitResult {
                    sequence: action.sequence(),
                },
                ActivePhase::HoleComplete => SoloMatchPhase::HoleComplete,
                ActivePhase::ResultsPendingCommit => SoloMatchPhase::ResultsPendingCommit,
            })
    }

    /// Whether room mutations must be blocked until commit or abort acknowledgement.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.is_some() || self.pending_abort.is_some()
    }

    /// Immutable checked start plan while a match is reserved or active.
    #[must_use]
    pub fn start_plan(&self) -> Option<&SoloStartPlan> {
        self.active.as_ref().map(|active| &active.plan)
    }

    /// Immutable begin request while a match is reserved or active.
    #[must_use]
    pub fn begin(&self) -> Option<&BeginSoloMatch> {
        self.start_plan().map(SoloStartPlan::begin)
    }

    /// Loading duration when and only when the match is in Loading.
    #[must_use]
    pub fn loading_timeout(&self) -> Option<Duration> {
        self.active.as_ref().and_then(|active| {
            matches!(active.phase, ActivePhase::Loading).then_some(active.plan.loading_timeout())
        })
    }

    /// Reserves an immutable begin request without performing persistence.
    pub fn prepare_start(&mut self, plan: SoloStartPlan) -> Result<BeginSoloMatch, SoloMatchError> {
        if self.is_active() {
            return Err(SoloMatchError::InvalidPhase);
        }
        let begin = plan.begin().clone();
        self.active = Some(ActiveMatch {
            plan,
            phase: ActivePhase::Starting,
            expected_sequence: 1,
            strokes: 0,
            total_strokes: 0,
            current_hole: 1,
            last_action: None,
            last_result: None,
            pang: PangTally::default(),
        });
        Ok(begin)
    }

    /// Confirms the exact persisted reservation and enters deadline-bound loading.
    pub fn confirm_begin(
        &mut self,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), SoloMatchError> {
        let active = self.active.as_mut().ok_or(SoloMatchError::InvalidPhase)?;
        if active.phase != ActivePhase::Starting {
            return Err(SoloMatchError::InvalidPhase);
        }
        verify_ids(active, match_id, result_key)?;
        active.phase = ActivePhase::Loading;
        Ok(())
    }

    /// Cancels only the exact unpersisted start reservation and returns to Open.
    pub fn cancel_begin(
        &mut self,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), SoloMatchError> {
        let active = self.active.as_ref().ok_or(SoloMatchError::InvalidPhase)?;
        if active.phase != ActivePhase::Starting {
            return Err(SoloMatchError::InvalidPhase);
        }
        verify_ids(active, match_id, result_key)?;
        self.active = None;
        Ok(())
    }

    /// Accepts only canonical complete loading and begins sequence one.
    pub fn loading_complete(&mut self, progress: u8) -> Result<(), SoloMatchError> {
        if progress != 100 {
            return Err(SoloMatchError::InvalidProgress);
        }
        let active = self.active.as_mut().ok_or(SoloMatchError::InvalidPhase)?;
        if active.phase != ActivePhase::Loading {
            return Err(SoloMatchError::InvalidPhase);
        }
        active.phase = ActivePhase::AwaitAction;
        Ok(())
    }

    /// Accepts the expected validated action, or recognizes its exact idempotent replay.
    pub fn accept_action(
        &mut self,
        action: ShotAction,
    ) -> Result<RelayDisposition, SoloMatchError> {
        let active = self.active.as_mut().ok_or(SoloMatchError::InvalidPhase)?;
        let sequence = action.sequence();
        if active
            .last_action
            .is_some_and(|previous| previous.sequence() == sequence)
        {
            return if active
                .last_action
                .is_some_and(|previous| same_action(previous, action))
            {
                Ok(RelayDisposition::Duplicate)
            } else {
                Err(SoloMatchError::ConflictingReplay)
            };
        }
        if active.phase != ActivePhase::AwaitAction {
            return Err(SoloMatchError::InvalidPhase);
        }
        if sequence != active.expected_sequence {
            return Err(SoloMatchError::InvalidSequence);
        }
        active.last_action = Some(action);
        active.phase = ActivePhase::AwaitResult(action);
        Ok(RelayDisposition::Accepted)
    }

    /// Accepts one matching validated result and increments the server stroke exactly once.
    pub fn accept_result(
        &mut self,
        result: ShotResult,
    ) -> Result<RelayDisposition, SoloMatchError> {
        let active = self.active.as_mut().ok_or(SoloMatchError::InvalidPhase)?;
        let sequence = result.sequence();
        if active
            .last_result
            .is_some_and(|previous| previous.sequence() == sequence)
        {
            return if active
                .last_result
                .is_some_and(|previous| same_result(previous, result))
            {
                Ok(RelayDisposition::Duplicate)
            } else {
                Err(SoloMatchError::ConflictingReplay)
            };
        }
        let ActivePhase::AwaitResult(action) = active.phase else {
            return Err(SoloMatchError::InvalidPhase);
        };
        if sequence != action.sequence() {
            return Err(SoloMatchError::InvalidSequence);
        }
        let next_strokes = active
            .strokes
            .checked_add(1)
            .filter(|value| *value <= active.plan.max_strokes())
            .ok_or(SoloMatchError::InvalidStrokes)?;
        active.strokes = next_strokes;
        active.total_strokes = active
            .total_strokes
            .checked_add(1)
            .ok_or(SoloMatchError::InvalidStrokes)?;
        active.last_result = Some(result);
        if result.holed() {
            active.pang.mark_holed();
        }
        if result.holed() || next_strokes == active.plan.max_strokes() {
            active.phase = ActivePhase::HoleComplete;
        } else {
            active.expected_sequence = active
                .expected_sequence
                .checked_add(1)
                .ok_or(SoloMatchError::InvalidSequence)?;
            active.phase = ActivePhase::AwaitAction;
        }
        Ok(RelayDisposition::Accepted)
    }

    /// Marks the already-counted completed shot as holed without charging another stroke.
    ///
    /// Retail Practice reports shot physics first and sends its hole-finish frame afterwards.
    /// At that point the aggregate is waiting for the next action; treating the announcement as
    /// another result would score every hole one stroke too high.
    pub fn hole_out(&mut self) -> Result<RelayDisposition, SoloMatchError> {
        let active = self.active.as_mut().ok_or(SoloMatchError::InvalidPhase)?;
        if active.phase == ActivePhase::HoleComplete {
            return Ok(RelayDisposition::Duplicate);
        }
        if active.phase != ActivePhase::AwaitAction || active.strokes == 0 {
            return Err(SoloMatchError::InvalidPhase);
        }
        active.pang.mark_holed();
        active.phase = ActivePhase::HoleComplete;
        Ok(RelayDisposition::Accepted)
    }

    /// Advances a completed hole without committing the card.
    ///
    /// The returned request is present only for the final configured hole, making the aggregate's
    /// durable settlement boundary the whole card rather than one row per hole.
    pub fn finish_hole(&mut self) -> Result<Option<CommitSoloHole>, SoloMatchError> {
        let active = self.active.as_mut().ok_or(SoloMatchError::InvalidPhase)?;
        if active.phase != ActivePhase::HoleComplete {
            return Err(SoloMatchError::InvalidPhase);
        }
        if active.current_hole < active.plan.begin().config().hole_count() {
            active.current_hole = active
                .current_hole
                .checked_add(1)
                .ok_or(SoloMatchError::InvalidPhase)?;
            active.strokes = 0;
            active.expected_sequence = 1;
            active.last_action = None;
            active.last_result = None;
            active.phase = ActivePhase::AwaitAction;
            Ok(None)
        } else {
            let strokes = StrokeCount::new(active.total_strokes)
                .map_err(|_| SoloMatchError::InvalidStrokes)?;
            let begin = active.plan.begin();
            let commit = CommitSoloHole::new(
                begin.match_id(),
                begin.result_key(),
                begin.account_id(),
                begin.config(),
                strokes,
            );
            let commit = match active.plan.retail() {
                Some((context, _)) => {
                    commit.with_retail(context, active.pang.evidence(active.current_hole))
                }
                None => commit,
            };
            active.phase = ActivePhase::ResultsPendingCommit;
            Ok(Some(commit))
        }
    }

    /// Takes one shot sync's Pang into the card's bounded tally, returning what the bounds
    /// removed. A card not settled under `retail-v1` keeps no tally.
    pub fn report_pang(&mut self, sample: ShotPangSample) -> Result<u32, SoloMatchError> {
        let active = self.active.as_mut().ok_or(SoloMatchError::InvalidPhase)?;
        let Some((_, config)) = active.plan.retail() else {
            return Ok(0);
        };
        let hole_count = active.plan.begin().config().hole_count();
        Ok(active.pang.report(sample, config, hole_count))
    }

    /// Builds the whole-card commit request for callers that only invoke this at card end.
    pub fn prepare_finish(&mut self) -> Result<CommitSoloHole, SoloMatchError> {
        self.finish_hole()?.ok_or(SoloMatchError::InvalidPhase)
    }

    /// One-based hole currently being played.
    #[must_use]
    pub fn current_hole(&self) -> Option<u8> {
        self.active.as_ref().map(|active| active.current_hole)
    }

    /// Whole-card stroke total accumulated so far.
    #[must_use]
    pub fn total_strokes(&self) -> Option<u16> {
        self.active.as_ref().map(|active| active.total_strokes)
    }

    /// Applies only the exact trusted repository result, then clears the match to Open.
    pub fn apply_commit(
        &mut self,
        result: SoloMatchResult,
    ) -> Result<SoloMatchResult, SoloMatchError> {
        if let Some(abort) = self.pending_abort {
            if result.match_id() != abort.match_id() || result.result_key() != abort.result_key() {
                return Err(SoloMatchError::IdentityMismatch);
            }
            if result.account_id() != abort.account_id() {
                return Err(SoloMatchError::AccountMismatch);
            }
            self.pending_abort = None;
            return Ok(result);
        }
        let active = self.active.as_ref().ok_or(SoloMatchError::InvalidPhase)?;
        if active.phase != ActivePhase::ResultsPendingCommit {
            return Err(SoloMatchError::InvalidPhase);
        }
        let begin = active.plan.begin();
        if result.match_id() != begin.match_id() || result.result_key() != begin.result_key() {
            return Err(SoloMatchError::IdentityMismatch);
        }
        if result.account_id() != begin.account_id() {
            return Err(SoloMatchError::AccountMismatch);
        }
        if result.strokes().get() != active.total_strokes {
            return Err(SoloMatchError::InvalidStrokes);
        }
        self.active = None;
        Ok(result)
    }

    /// Atomically moves any noncommitted reservation/match into the idempotent abort side state.
    pub fn abort(&mut self, reason: MatchAbortReason) -> Option<AbortMatch> {
        if let Some(abort) = self.pending_abort {
            return Some(abort);
        }
        let active = self.active.take()?;
        let begin = active.plan.begin();
        let abort = AbortMatch::new(
            begin.match_id(),
            begin.result_key(),
            begin.account_id(),
            reason,
        );
        self.pending_abort = Some(abort);
        Some(abort)
    }

    /// Returns the retained idempotent abort request without mutation.
    #[must_use]
    pub const fn pending_abort(&self) -> Option<AbortMatch> {
        self.pending_abort
    }

    /// Acknowledges only the exact retained abort request and clears to Open.
    pub fn acknowledge_abort(&mut self, acknowledged: AbortMatch) -> Result<(), SoloMatchError> {
        match self.pending_abort {
            Some(expected) if expected == acknowledged => {
                self.pending_abort = None;
                Ok(())
            }
            Some(_) => Err(SoloMatchError::IdentityMismatch),
            None => Err(SoloMatchError::InvalidPhase),
        }
    }

    /// Authoritative participant of an active or retained aborted match.
    #[must_use]
    pub fn account_id(&self) -> Option<AccountId> {
        self.active
            .as_ref()
            .map(|active| active.plan.begin().account_id())
            .or_else(|| self.pending_abort.map(AbortMatch::account_id))
    }
}

fn verify_ids(
    active: &ActiveMatch,
    match_id: MatchId,
    result_key: MatchResultKey,
) -> Result<(), SoloMatchError> {
    let begin = active.plan.begin();
    if begin.match_id() == match_id && begin.result_key() == result_key {
        Ok(())
    } else {
        Err(SoloMatchError::IdentityMismatch)
    }
}

fn same_action(left: ShotAction, right: ShotAction) -> bool {
    left.sequence() == right.sequence()
        && left.club() == right.club()
        && left.power().to_bits() == right.power().to_bits()
        && left.angle().to_bits() == right.angle().to_bits()
        && left.spin().to_bits() == right.spin().to_bits()
        && left.curve().to_bits() == right.curve().to_bits()
}

fn same_result(left: ShotResult, right: ShotResult) -> bool {
    left.sequence() == right.sequence()
        && left.x().to_bits() == right.x().to_bits()
        && left.y().to_bits() == right.y().to_bits()
        && left.z().to_bits() == right.z().to_bits()
        && left.lie() == right.lie()
        && left.holed() == right.holed()
}

#[cfg(test)]
mod tests {
    use pangya_domain::{
        CatalogFingerprint, CourseId, MatchPlan, MatchResultKey, ServerBalances, SoloReward,
    };

    use pangya_protocol::Lie;
    use uuid::Uuid;

    use super::*;

    /// Every strength (shown in metres) a range can draw over many holes.
    fn drawn_metres(range: WindRange) -> std::collections::BTreeSet<u8> {
        let mut metres = std::collections::BTreeSet::new();
        for byte in 0..16_u8 {
            let seed = MatchSeed::new([byte; 32]);
            for hole in 1..=18 {
                metres.insert(retail_hole_wind(seed, hole, range).strength() + 1);
            }
        }
        metres
    }

    fn metres(values: &[u8]) -> std::collections::BTreeSet<u8> {
        values.iter().copied().collect()
    }

    #[test]
    fn default_room_draws_1_to_9_m() {
        assert_eq!(
            drawn_metres(WindRange::for_room(0, false, false)),
            metres(&[1, 2, 3, 4, 5, 6, 7, 8, 9])
        );
    }

    #[test]
    fn orchid_blossom_draws_1_to_8_m() {
        assert_eq!(
            drawn_metres(WindRange::for_room(ARTIFACT_ORCHID_BLOSSOM, false, false)),
            metres(&[1, 2, 3, 4, 5, 6, 7, 8])
        );
    }

    #[test]
    fn penne_abacus_draws_odd_metres() {
        assert_eq!(
            drawn_metres(WindRange::for_room(ARTIFACT_PENNE_ABACUS, false, false)),
            metres(&[1, 3, 5, 7, 9])
        );
    }

    #[test]
    fn titan_windmill_draws_even_metres() {
        assert_eq!(
            drawn_metres(WindRange::for_room(ARTIFACT_TITAN_WINDMILL, false, false)),
            metres(&[2, 4, 6, 8])
        );
    }

    #[test]
    fn grand_prix_only_1m_rule_draws_1_m() {
        assert_eq!(
            drawn_metres(WindRange::for_room(GRAND_PRIX_RULE_ONLY_1M, true, false)),
            metres(&[1])
        );
    }

    #[test]
    fn grand_prix_super_wind_rule_draws_10_to_15_m() {
        assert_eq!(
            drawn_metres(WindRange::for_room(GRAND_PRIX_RULE_SUPER_WIND, true, false)),
            metres(&[10, 11, 12, 13, 14, 15])
        );
    }

    #[test]
    fn grand_prix_3m_to_5m_rule_draws_3_to_5_m() {
        assert_eq!(
            drawn_metres(WindRange::for_room(
                GRAND_PRIX_RULE_WIND_3M_TO_5M,
                true,
                false
            )),
            metres(&[3, 4, 5])
        );
    }

    #[test]
    fn grand_prix_7m_to_9m_rule_draws_7_to_9_m() {
        assert_eq!(
            drawn_metres(WindRange::for_room(
                GRAND_PRIX_RULE_WIND_7M_TO_9M,
                true,
                false
            )),
            metres(&[7, 8, 9])
        );
    }

    #[test]
    fn grand_prix_without_a_wind_rule_keeps_the_default_range() {
        assert_eq!(
            WindRange::for_room(0x1A00_0269, true, false),
            WindRange::RETAIL_DEFAULT
        );
    }

    #[test]
    fn grand_prix_rule_ids_do_nothing_outside_a_grand_prix() {
        assert_eq!(
            WindRange::for_room(GRAND_PRIX_RULE_SUPER_WIND, false, false),
            WindRange::RETAIL_DEFAULT
        );
    }

    #[test]
    fn rookie_channel_draws_1_to_5_m() {
        assert_eq!(
            drawn_metres(WindRange::for_room(0, false, true)),
            metres(&[1, 2, 3, 4, 5])
        );
    }

    /// SuperSS applies the rookie cap only in the `else` of the Grand Prix branch.
    #[test]
    fn grand_prix_ignores_the_rookie_channel_cap() {
        assert_eq!(
            WindRange::for_room(GRAND_PRIX_RULE_SUPER_WIND, true, true),
            WindRange::for_room(GRAND_PRIX_RULE_SUPER_WIND, true, false)
        );
    }

    #[test]
    fn rookie_channel_with_odd_artifact_draws_odd_metres_up_to_5() {
        assert_eq!(
            drawn_metres(WindRange::for_room(ARTIFACT_PENNE_ABACUS, false, true)),
            metres(&[1, 3, 5])
        );
    }

    fn rainy_holes(card: &[Weather]) -> usize {
        card.iter()
            .filter(|weather| **weather == Weather::Rain)
            .count()
    }

    #[test]
    fn card_weather_is_stable_and_clear_past_the_card() {
        let seed = MatchSeed::new([9; 32]);
        let card = retail_card_weather(seed, 9, RainTerms::default());
        assert_eq!(card, retail_card_weather(seed, 9, RainTerms::default()));
        assert!(card[9..].iter().all(|weather| *weather == Weather::Clear));
    }

    /// At the default rate a hole rains `100 / (4 × 900 + 100)` ≈ 2.7% of the time.
    #[test]
    fn default_rain_rate_matches_the_reference_lottery() {
        let holes: usize = (0..=u8::MAX)
            .map(|byte| {
                rainy_holes(&retail_card_weather(
                    MatchSeed::new([byte; 32]),
                    18,
                    RainTerms::default(),
                ))
            })
            .sum();
        let share = holes as f64 / (256.0 * 18.0);
        assert!((0.015..0.045).contains(&share), "rain share {share}");
    }

    #[test]
    fn zero_rate_never_rains_and_a_full_rate_rains_far_more() {
        let none = RainTerms {
            rate: 0,
            persist: false,
        };
        let heavy = RainTerms {
            rate: 1000,
            persist: false,
        };
        let mut heavy_holes = 0;
        for byte in 0..64_u8 {
            let seed = MatchSeed::new([byte; 32]);
            assert_eq!(rainy_holes(&retail_card_weather(seed, 18, none)), 0);
            heavy_holes += rainy_holes(&retail_card_weather(seed, 18, heavy));
        }
        // One rain weight of 1000 against four of 1: nearly every hole.
        assert!(heavy_holes > 64 * 18 * 9 / 10, "{heavy_holes}");
    }

    #[test]
    fn the_hole_before_rain_turns_cloudy() {
        for byte in 0..=u8::MAX {
            let card = retail_card_weather(MatchSeed::new([byte; 32]), 18, RainTerms::default());
            for hole in 1..18 {
                if card[hole] == Weather::Rain {
                    assert_ne!(card[hole - 1], Weather::Clear, "{card:?}");
                }
            }
            for hole in 0..17 {
                if card[hole] == Weather::Cloudy {
                    assert_eq!(card[hole + 1], Weather::Rain, "{card:?}");
                }
            }
        }
    }

    #[test]
    fn persisting_rain_carries_to_the_next_hole() {
        let persist = RainTerms {
            rate: 300,
            persist: true,
        };
        let mut carried = 0;
        for byte in 0..=u8::MAX {
            let card = retail_card_weather(MatchSeed::new([byte; 32]), 18, persist);
            let plain = retail_card_weather(
                MatchSeed::new([byte; 32]),
                18,
                RainTerms {
                    persist: false,
                    ..persist
                },
            );
            assert!(rainy_holes(&card) >= rainy_holes(&plain));
            carried += rainy_holes(&card) - rainy_holes(&plain);
        }
        assert!(carried > 0);
    }

    #[test]
    fn rain_items_add_their_rate_and_wings_persist() {
        let mut rain = RainTerms::default();
        // Corrupt Wings and Hasegawa Chirain on one character, Big Black Papel as caddie.
        rain.add_equipment(
            &[0x0801_6810, 0x0819_0809, 0x0801_0000],
            Some(CADDIE_BIG_BLACK_PAPEL),
            None,
        );
        assert_eq!(
            rain,
            RainTerms {
                rate: 135,
                persist: true
            }
        );
        let mut plain = RainTerms::default();
        plain.add_equipment(&[0x0801_0000], Some(0x1C00_0001), Some(MASCOT_POLTERGEIST));
        assert_eq!(
            plain,
            RainTerms {
                rate: 110,
                persist: false
            }
        );
    }

    #[test]
    fn rain_cards_add_their_rate_and_one_persisting_card_is_enough() {
        let mut rain = RainTerms::default();
        rain.add_cards([(CARD_EFFECT_RAIN_RATE, 10), (2, 50)]);
        rain.add_cards([(CARD_EFFECT_RAIN_RATE, 10), (CARD_EFFECT_RAIN_PERSISTS, 0)]);
        assert_eq!(
            rain,
            RainTerms {
                rate: 120,
                persist: true
            }
        );
    }

    #[test]
    fn retail_hole_wind_is_stable_for_one_hole() {
        let seed = MatchSeed::new([7; 32]);
        assert_eq!(
            retail_hole_wind(seed, 3, WindRange::RETAIL_DEFAULT),
            retail_hole_wind(seed, 3, WindRange::RETAIL_DEFAULT)
        );
    }

    #[test]
    fn retail_hole_wind_stays_in_the_reference_wire_ranges() {
        for byte in 0..=u8::MAX {
            let seed = MatchSeed::new([byte; 32]);
            for hole in 1..=18 {
                let wind = retail_hole_wind(seed, hole, WindRange::RETAIL_DEFAULT);
                assert!(wind.strength() < RETAIL_WIND_STRENGTHS, "{wind:?}");
                assert!(wind.heading() < RETAIL_WIND_HEADINGS, "{wind:?}");
            }
        }
    }

    #[test]
    fn retail_hole_wind_covers_every_strength_and_many_headings_across_holes() {
        let mut strengths = [false; RETAIL_WIND_STRENGTHS as usize];
        let mut headings = [false; RETAIL_WIND_HEADINGS as usize];
        for byte in 0..16_u8 {
            let seed = MatchSeed::new([byte; 32]);
            for hole in 1..=18 {
                let wind = retail_hole_wind(seed, hole, WindRange::RETAIL_DEFAULT);
                strengths[usize::from(wind.strength())] = true;
                headings[usize::from(wind.heading())] = true;
            }
        }
        assert!(strengths.iter().all(|seen| *seen), "{strengths:?}");
        let seen = headings.iter().filter(|seen| **seen).count();
        assert!(seen > 150, "only {seen} headings in 288 holes");
    }

    #[test]
    fn retail_hole_wind_differs_between_the_holes_of_one_card() {
        let seed = MatchSeed::new([42; 32]);
        let card: Vec<_> = (1..=18)
            .map(|hole| retail_hole_wind(seed, hole, WindRange::RETAIL_DEFAULT))
            .collect();
        let strengths: std::collections::BTreeSet<_> = card.iter().map(|w| w.strength()).collect();
        let headings: std::collections::BTreeSet<_> = card.iter().map(|w| w.heading()).collect();
        assert!(strengths.len() >= 5, "{card:?}");
        assert!(headings.len() >= 15, "{card:?}");
    }

    fn account() -> AccountId {
        AccountId::new(7).unwrap_or_else(|_| unreachable!())
    }

    fn plan(max_strokes: u8) -> SoloStartPlan {
        let seed = MatchSeed::new([0; 32]);
        let (weather, wind) = deterministic_conditions(seed).unwrap_or_else(|_| unreachable!());
        let begin = BeginSoloMatch::new(
            MatchId::new(Uuid::from_u128(1)),
            MatchResultKey::new(Uuid::from_u128(2)),
            account(),
            MatchPlan::with_holes(CourseId::new(1).unwrap_or_else(|_| unreachable!()), 1, 0, 4)
                .unwrap_or_else(|_| unreachable!()),
            CatalogFingerprint::new([3; 32]),
            seed,
            weather,
            wind,
        );
        SoloStartPlan::new(begin, Duration::from_secs(5), max_strokes)
            .unwrap_or_else(|_| unreachable!())
    }

    fn action(sequence: u32, power: f32) -> ShotAction {
        ShotAction::new(sequence, 1, power, 0.0, 0.0, 0.0).unwrap_or_else(|_| unreachable!())
    }

    fn result(sequence: u32, x: f32, holed: bool) -> ShotResult {
        ShotResult::new(sequence, x, 0.0, 0.0, Lie::Fairway, holed)
            .unwrap_or_else(|_| unreachable!())
    }

    fn begin_playing(state: &mut SoloMatchState, plan: &SoloStartPlan) {
        assert!(state.prepare_start(plan.clone()).is_ok());
        assert!(
            state
                .confirm_begin(plan.begin().match_id(), plan.begin().result_key())
                .is_ok()
        );
        assert!(state.loading_complete(100).is_ok());
    }

    #[test]
    fn full_course_progresses_each_hole_and_commits_once_after_the_card() {
        let seed = MatchSeed::new([0; 32]);
        let (weather, wind) = deterministic_conditions(seed).unwrap_or_else(|_| unreachable!());
        let begin = BeginSoloMatch::new(
            MatchId::new(Uuid::from_u128(11)),
            MatchResultKey::new(Uuid::from_u128(12)),
            account(),
            MatchPlan::with_holes(
                CourseId::new(1).unwrap_or_else(|_| unreachable!()),
                18,
                1,
                4,
            )
            .unwrap_or_else(|_| unreachable!()),
            CatalogFingerprint::new([3; 32]),
            seed,
            weather,
            wind,
        );
        let plan = SoloStartPlan::new(begin, Duration::from_secs(5), 10)
            .unwrap_or_else(|_| unreachable!());
        let mut state = SoloMatchState::new();
        begin_playing(&mut state, &plan);
        for hole in 1..=18 {
            assert_eq!(state.current_hole(), Some(hole));
            assert!(state.accept_action(action(1, 10.0)).is_ok());
            assert!(state.accept_result(result(1, 0.0, true)).is_ok());
            let commit = state.finish_hole().unwrap_or_else(|_| unreachable!());
            if hole < 18 {
                assert!(commit.is_none());
                assert_eq!(state.phase(), SoloMatchPhase::AwaitAction { sequence: 1 });
            } else {
                let commit = commit.unwrap_or_else(|| unreachable!());
                assert_eq!(commit.strokes().get(), 18);
                assert_eq!(commit.config().hole_count(), 18);
                assert_eq!(state.total_strokes(), Some(18));
                assert_eq!(state.phase(), SoloMatchPhase::ResultsPendingCommit);
            }
        }
        assert_eq!(state.finish_hole(), Err(SoloMatchError::InvalidPhase));
    }

    /// A `retail-v1` card begins under that formula and settles with its bounded shot-sync
    /// Pang; a legacy card keeps no tally.
    #[test]
    fn retail_card_commits_its_bounded_pang_evidence() {
        let context = pangya_domain::RetailRewardContext {
            mode: pangya_domain::RetailRewardMode::Practice { hole_repeat: false },
            course: pangya_domain::RetailCourseReward::plain(0),
            shuffle: false,
            rates: pangya_domain::RetailRewardRates::default(),
            card_field: 1,
        };
        let plan = plan(5).with_retail(context, RetailRewardConfig::default());
        assert_eq!(
            plan.begin().reward_formula(),
            pangya_domain::RewardFormula::RetailV1
        );
        let mut state = SoloMatchState::new();
        begin_playing(&mut state, &plan);
        let sample = |pang, bonus_pang| ShotPangSample {
            pang,
            bonus_pang,
            display_state: pangya_protocol::SHOT_DISPLAY_HOLED,
        };
        assert_eq!(state.report_pang(sample(300, 20)), Ok(0));
        // One hole caps the card at 1 500.
        assert_eq!(state.report_pang(sample(1400, 200)), Ok(100));
        assert!(state.accept_action(action(1, 10.0)).is_ok());
        assert!(state.accept_result(result(1, 0.0, true)).is_ok());
        let commit = state
            .finish_hole()
            .unwrap_or_else(|_| unreachable!())
            .unwrap_or_else(|| unreachable!());
        let (terms, evidence) = commit.retail().unwrap_or_else(|| unreachable!());
        assert_eq!(terms, context);
        assert_eq!(
            (
                evidence.holes_reached,
                evidence.client_pang,
                evidence.client_bonus_pang,
                evidence.pang_clamped,
            ),
            (1, 1400, 100, 100)
        );

        let mut legacy = SoloMatchState::new();
        begin_playing(&mut legacy, &self::plan(5));
        assert_eq!(legacy.report_pang(sample(9000, 0)), Ok(0));
    }

    #[test]
    fn fixed_seed_has_exact_deterministic_vector() {
        let (weather, wind) =
            deterministic_conditions(MatchSeed::new([0; 32])).unwrap_or_else(|_| unreachable!());
        assert_eq!(weather, Weather::Rain);
        assert_eq!(wind.speed_tenths(), 133);
        assert_eq!(wind.angle_degrees(), 129);
    }

    #[test]
    fn start_plan_rejects_timeout_stroke_and_condition_drift_bounds() {
        let valid = plan(3);
        assert_eq!(
            SoloStartPlan::new(valid.begin().clone(), Duration::ZERO, 3),
            Err(SoloMatchError::InvalidPlan)
        );
        assert_eq!(
            SoloStartPlan::new(
                valid.begin().clone(),
                LOADING_TIMEOUT_HARD_CAP + Duration::from_millis(1),
                3,
            ),
            Err(SoloMatchError::InvalidPlan)
        );
        assert_eq!(
            SoloStartPlan::new(valid.begin().clone(), Duration::from_secs(1), 0),
            Err(SoloMatchError::InvalidPlan)
        );
        assert_eq!(
            SoloStartPlan::new(
                valid.begin().clone(),
                Duration::from_secs(1),
                MAX_SOLO_STROKES + 1,
            ),
            Err(SoloMatchError::InvalidPlan)
        );
        let drifted_weather = match valid.begin().weather() {
            Weather::Clear => Weather::Cloudy,
            Weather::Cloudy | Weather::Rain => Weather::Clear,
        };
        let begin = valid.begin();
        let drifted = BeginSoloMatch::new(
            begin.match_id(),
            begin.result_key(),
            begin.account_id(),
            begin.config(),
            begin.catalog_fingerprint(),
            begin.seed(),
            drifted_weather,
            begin.wind(),
        );
        assert_eq!(
            SoloStartPlan::new(drifted, Duration::from_secs(1), 3),
            Err(SoloMatchError::InvalidPlan)
        );
    }

    #[test]
    fn every_rejecting_public_transition_preserves_exact_state() {
        type Rejection = Box<dyn FnOnce(&mut SoloMatchState) -> Result<(), SoloMatchError>>;

        fn at_loading(plan: &SoloStartPlan) -> SoloMatchState {
            let mut state = SoloMatchState::new();
            assert!(state.prepare_start(plan.clone()).is_ok());
            assert!(
                state
                    .confirm_begin(plan.begin().match_id(), plan.begin().result_key())
                    .is_ok()
            );
            state
        }

        fn at_await_action(plan: &SoloStartPlan) -> SoloMatchState {
            let mut state = at_loading(plan);
            assert!(state.loading_complete(100).is_ok());
            state
        }

        fn at_await_result(plan: &SoloStartPlan) -> SoloMatchState {
            let mut state = at_await_action(plan);
            assert!(state.accept_action(action(1, 10.0)).is_ok());
            state
        }

        fn at_hole_complete(plan: &SoloStartPlan) -> SoloMatchState {
            let mut state = at_await_result(plan);
            assert!(state.accept_result(result(1, 5.0, true)).is_ok());
            state
        }

        let plan = plan(3);
        let mut starting = SoloMatchState::new();
        assert!(starting.prepare_start(plan.clone()).is_ok());
        let loading = at_loading(&plan);
        let awaiting_action = at_await_action(&plan);
        let awaiting_result = at_await_result(&plan);
        let mut after_result = awaiting_result.clone();
        assert!(after_result.accept_result(result(1, 5.0, false)).is_ok());
        let hole_complete = at_hole_complete(&plan);
        let mut pending_commit = hole_complete.clone();
        assert!(pending_commit.prepare_finish().is_ok());
        let mut aborted = awaiting_action.clone();
        let retained_abort = aborted
            .abort(MatchAbortReason::Disconnect)
            .unwrap_or_else(|| unreachable!());

        let result_for = |match_id, result_key, account_id, strokes| {
            SoloMatchResult::new(
                match_id,
                result_key,
                account_id,
                StrokeCount::new(strokes).unwrap_or_else(|_| unreachable!()),
                SoloReward::from_persisted(-3, 16, 5),
                ServerBalances::from_persisted(16, 5),
            )
        };
        let wrong_match = MatchId::new(Uuid::from_u128(901));
        let wrong_key = MatchResultKey::new(Uuid::from_u128(902));
        let wrong_account = AccountId::new(8).unwrap_or_else(|_| unreachable!());
        let plan_match_id = plan.begin().match_id();
        let plan_result_key = plan.begin().result_key();
        let exact_result = result_for(plan_match_id, plan_result_key, account(), 1);
        let wrong_abort = AbortMatch::new(
            wrong_match,
            retained_abort.result_key(),
            retained_abort.account_id(),
            retained_abort.reason(),
        );

        let cases: Vec<(&str, SoloMatchState, SoloMatchError, Rejection)> = vec![
            (
                "prepare start phase",
                starting.clone(),
                SoloMatchError::InvalidPhase,
                Box::new(move |state| state.prepare_start(plan).map(drop)),
            ),
            (
                "confirm identity mismatch",
                starting.clone(),
                SoloMatchError::IdentityMismatch,
                Box::new(move |state| state.confirm_begin(wrong_match, plan_result_key)),
            ),
            (
                "confirm phase",
                loading.clone(),
                SoloMatchError::InvalidPhase,
                Box::new(move |state| state.confirm_begin(plan_match_id, plan_result_key)),
            ),
            (
                "cancel identity mismatch",
                starting,
                SoloMatchError::IdentityMismatch,
                Box::new(move |state| state.cancel_begin(plan_match_id, wrong_key)),
            ),
            (
                "cancel phase",
                loading.clone(),
                SoloMatchError::InvalidPhase,
                Box::new(move |state| state.cancel_begin(plan_match_id, plan_result_key)),
            ),
            (
                "loading progress",
                loading,
                SoloMatchError::InvalidProgress,
                Box::new(|state| state.loading_complete(99)),
            ),
            (
                "loading phase",
                awaiting_action.clone(),
                SoloMatchError::InvalidPhase,
                Box::new(|state| state.loading_complete(100)),
            ),
            (
                "action sequence mismatch",
                awaiting_action.clone(),
                SoloMatchError::InvalidSequence,
                Box::new(|state| state.accept_action(action(2, 1.0)).map(drop)),
            ),
            (
                "action phase",
                awaiting_result.clone(),
                SoloMatchError::InvalidPhase,
                Box::new(|state| state.accept_action(action(2, 1.0)).map(drop)),
            ),
            (
                "action conflicting replay",
                awaiting_result.clone(),
                SoloMatchError::ConflictingReplay,
                Box::new(|state| state.accept_action(action(1, 11.0)).map(drop)),
            ),
            (
                "result sequence mismatch",
                awaiting_result.clone(),
                SoloMatchError::InvalidSequence,
                Box::new(|state| state.accept_result(result(2, 1.0, false)).map(drop)),
            ),
            (
                "result conflicting replay",
                after_result,
                SoloMatchError::ConflictingReplay,
                Box::new(|state| state.accept_result(result(1, 6.0, false)).map(drop)),
            ),
            (
                "result phase",
                awaiting_action,
                SoloMatchError::InvalidPhase,
                Box::new(|state| state.accept_result(result(1, 1.0, false)).map(drop)),
            ),
            (
                "finish phase",
                awaiting_result,
                SoloMatchError::InvalidPhase,
                Box::new(|state| state.prepare_finish().map(drop)),
            ),
            (
                "apply match mismatch",
                pending_commit.clone(),
                SoloMatchError::IdentityMismatch,
                Box::new(move |state| {
                    state
                        .apply_commit(result_for(wrong_match, plan_result_key, account(), 1))
                        .map(drop)
                }),
            ),
            (
                "apply key mismatch",
                pending_commit.clone(),
                SoloMatchError::IdentityMismatch,
                Box::new(move |state| {
                    state
                        .apply_commit(result_for(plan_match_id, wrong_key, account(), 1))
                        .map(drop)
                }),
            ),
            (
                "apply account mismatch",
                pending_commit.clone(),
                SoloMatchError::AccountMismatch,
                Box::new(move |state| {
                    state
                        .apply_commit(result_for(plan_match_id, plan_result_key, wrong_account, 1))
                        .map(drop)
                }),
            ),
            (
                "apply stroke mismatch",
                pending_commit.clone(),
                SoloMatchError::InvalidStrokes,
                Box::new(move |state| {
                    state
                        .apply_commit(result_for(plan_match_id, plan_result_key, account(), 2))
                        .map(drop)
                }),
            ),
            (
                "apply phase",
                hole_complete,
                SoloMatchError::InvalidPhase,
                Box::new(move |state| state.apply_commit(exact_result).map(drop)),
            ),
            (
                "abort acknowledgement mismatch",
                aborted,
                SoloMatchError::IdentityMismatch,
                Box::new(move |state| state.acknowledge_abort(wrong_abort)),
            ),
            (
                "abort acknowledgement phase",
                SoloMatchState::new(),
                SoloMatchError::InvalidPhase,
                Box::new(move |state| state.acknowledge_abort(retained_abort)),
            ),
        ];

        for (name, mut state, expected, reject) in cases {
            let before = state.clone();
            assert_eq!(reject(&mut state), Err(expected), "{name}");
            assert_eq!(state, before, "{name}");
        }
    }

    #[test]
    fn cancel_begin_requires_exact_ids_and_returns_open() {
        let plan = plan(3);
        let mut state = SoloMatchState::new();
        assert!(state.prepare_start(plan.clone()).is_ok());
        let before = state.clone();
        assert_eq!(
            state.cancel_begin(
                MatchId::new(Uuid::from_u128(999)),
                plan.begin().result_key(),
            ),
            Err(SoloMatchError::IdentityMismatch)
        );
        assert_eq!(state, before);
        assert!(
            state
                .cancel_begin(plan.begin().match_id(), plan.begin().result_key())
                .is_ok()
        );
        assert_eq!(state.phase(), SoloMatchPhase::Open);
        assert!(state.pending_abort().is_none());
    }

    #[test]
    fn action_and_result_duplicates_conflicts_and_skips_are_exact() {
        let plan = plan(3);
        let mut state = SoloMatchState::new();
        begin_playing(&mut state, &plan);
        let first = action(1, 10.0);
        assert_eq!(state.accept_action(first), Ok(RelayDisposition::Accepted));
        let accepted = state.clone();
        assert_eq!(state.accept_action(first), Ok(RelayDisposition::Duplicate));
        assert_eq!(state, accepted);
        assert_eq!(
            state.accept_action(action(1, 11.0)),
            Err(SoloMatchError::ConflictingReplay)
        );
        assert_eq!(state, accepted);
        let first_result = result(1, 5.0, false);
        assert_eq!(
            state.accept_result(first_result),
            Ok(RelayDisposition::Accepted)
        );
        let next = state.clone();
        assert_eq!(
            state.accept_result(first_result),
            Ok(RelayDisposition::Duplicate)
        );
        assert_eq!(state, next);
        assert_eq!(
            state.accept_result(result(1, 6.0, false)),
            Err(SoloMatchError::ConflictingReplay)
        );
        assert_eq!(state, next);
        assert_eq!(
            state.accept_action(action(3, 1.0)),
            Err(SoloMatchError::InvalidSequence)
        );
        assert_eq!(state, next);
    }

    #[test]
    fn retail_hole_out_completes_the_last_counted_stroke_without_adding_one() {
        let mut state = SoloMatchState::new();
        let plan = plan(3);
        begin_playing(&mut state, &plan);
        assert_eq!(
            state.accept_action(action(1, 10.0)),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(
            state.accept_result(result(1, 1.0, false)),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(state.hole_out(), Ok(RelayDisposition::Accepted));
        assert_eq!(state.hole_out(), Ok(RelayDisposition::Duplicate));
        let commit = state
            .prepare_finish()
            .expect("one counted stroke can finish");
        assert_eq!(commit.strokes().get(), 1);

        let mut before_shot = SoloMatchState::new();
        begin_playing(&mut before_shot, &plan);
        assert_eq!(before_shot.hole_out(), Err(SoloMatchError::InvalidPhase));
    }

    #[test]
    fn max_strokes_completes_and_commit_mismatch_does_not_mutate() {
        let plan = plan(1);
        let mut state = SoloMatchState::new();
        begin_playing(&mut state, &plan);
        assert!(state.accept_action(action(1, 10.0)).is_ok());
        assert!(state.accept_result(result(1, 5.0, false)).is_ok());
        assert_eq!(state.phase(), SoloMatchPhase::HoleComplete);
        let commit = state.prepare_finish().unwrap_or_else(|_| unreachable!());
        assert_eq!(commit.strokes().get(), 1);
        let before = state.clone();
        let wrong = SoloMatchResult::new(
            MatchId::new(Uuid::from_u128(99)),
            plan.begin().result_key(),
            account(),
            StrokeCount::new(1).unwrap_or_else(|_| unreachable!()),
            SoloReward::from_persisted(-3, 16, 5),
            ServerBalances::from_persisted(16, 5),
        );
        assert_eq!(
            state.apply_commit(wrong),
            Err(SoloMatchError::IdentityMismatch)
        );
        assert_eq!(state, before);
        let wrong_key = SoloMatchResult::new(
            plan.begin().match_id(),
            MatchResultKey::new(Uuid::from_u128(999)),
            account(),
            StrokeCount::new(1).unwrap_or_else(|_| unreachable!()),
            SoloReward::from_persisted(-3, 16, 5),
            ServerBalances::from_persisted(16, 5),
        );
        assert_eq!(
            state.apply_commit(wrong_key),
            Err(SoloMatchError::IdentityMismatch)
        );
        assert_eq!(state, before);
        let wrong_account = SoloMatchResult::new(
            plan.begin().match_id(),
            plan.begin().result_key(),
            AccountId::new(8).unwrap_or_else(|_| unreachable!()),
            StrokeCount::new(1).unwrap_or_else(|_| unreachable!()),
            SoloReward::from_persisted(-3, 16, 5),
            ServerBalances::from_persisted(16, 5),
        );
        assert_eq!(
            state.apply_commit(wrong_account),
            Err(SoloMatchError::AccountMismatch)
        );
        assert_eq!(state, before);
        let wrong_strokes = SoloMatchResult::new(
            plan.begin().match_id(),
            plan.begin().result_key(),
            account(),
            StrokeCount::new(2).unwrap_or_else(|_| unreachable!()),
            SoloReward::from_persisted(-2, 14, 5),
            ServerBalances::from_persisted(14, 5),
        );
        assert_eq!(
            state.apply_commit(wrong_strokes),
            Err(SoloMatchError::InvalidStrokes)
        );
        assert_eq!(state, before);
        let committed = SoloMatchResult::new(
            plan.begin().match_id(),
            plan.begin().result_key(),
            account(),
            StrokeCount::new(1).unwrap_or_else(|_| unreachable!()),
            SoloReward::from_persisted(-3, 16, 5),
            ServerBalances::from_persisted(16, 5),
        );
        assert_eq!(state.apply_commit(committed), Ok(committed));
        assert_eq!(state.phase(), SoloMatchPhase::Open);
    }

    #[test]
    fn every_noncommitted_phase_aborts_without_a_result() {
        for phase in 0..6 {
            let plan = plan(3);
            let mut state = SoloMatchState::new();
            assert!(state.prepare_start(plan.clone()).is_ok());
            if phase >= 1 {
                assert!(
                    state
                        .confirm_begin(plan.begin().match_id(), plan.begin().result_key())
                        .is_ok()
                );
            }
            if phase >= 2 {
                assert!(state.loading_complete(100).is_ok());
            }
            if phase >= 3 {
                assert!(state.accept_action(action(1, 10.0)).is_ok());
            }
            if phase >= 4 {
                assert!(state.accept_result(result(1, 0.0, true)).is_ok());
            }
            if phase >= 5 {
                assert!(state.prepare_finish().is_ok());
            }
            let abort = state
                .abort(MatchAbortReason::Disconnect)
                .unwrap_or_else(|| unreachable!());
            assert_eq!(abort.match_id(), plan.begin().match_id());
            assert_eq!(abort.result_key(), plan.begin().result_key());
            assert_eq!(abort.account_id(), plan.begin().account_id());
            assert_eq!(state.phase(), SoloMatchPhase::Aborted);
        }
    }

    #[test]
    fn abort_is_retained_and_idempotent_until_exact_acknowledgement() {
        let plan = plan(3);
        let mut state = SoloMatchState::new();
        assert!(state.prepare_start(plan).is_ok());
        let abort = state
            .abort(MatchAbortReason::Disconnect)
            .unwrap_or_else(|| unreachable!());
        assert_eq!(state.abort(MatchAbortReason::Shutdown), Some(abort));
        let before = state.clone();
        let wrong = AbortMatch::new(
            MatchId::new(Uuid::from_u128(9)),
            abort.result_key(),
            abort.account_id(),
            abort.reason(),
        );
        assert_eq!(
            state.acknowledge_abort(wrong),
            Err(SoloMatchError::IdentityMismatch)
        );
        assert_eq!(state, before);
        assert!(state.acknowledge_abort(abort).is_ok());
        assert_eq!(state.phase(), SoloMatchPhase::Open);
    }
}
