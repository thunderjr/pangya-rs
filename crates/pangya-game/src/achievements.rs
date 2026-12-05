//! Achievements and the match-statistics hooks that advance them (issue #9).
//!
//! The model is SuperSS-Dev's: an achievement (`Achievement.iff`) and an accepted daily quest
//! (`QuestItem.iff`) are both a set of objectives (`QuestStuff.iff`), each with a progress
//! counter (`CounterItem.iff` type ids, `0x6C4…`). A settled match produces a batch of counter
//! deltas; every uncleared objective is checked against the batch the way
//! `SysAchievement::checkQuestClear` does (`Game Server/UTIL/sys_achievement.cpp:712-770`), and
//! the client is told what moved with `0x0216`, `0x022E` and `0x0220`
//! (`sys_achievement.cpp:120-247`).
//!
//! Nothing here closes a session: a storage failure is logged and the client simply sees no
//! progress for that match.

use super::*;
use pangya_domain::{MatchStatisticsDelta, PlayerQuest, QuestCounterProgress, QuestKind};
use pangya_protocol::{
    RetailAchievementGroup, RetailAchievementList, RetailAchievementProgress,
    RetailAchievementProgressList, RetailAchievementStatus, RetailAchievementStatusRequest,
    RetailAchievementStatusResult, RetailAchievementUpdate, RetailClearedObjective, RetailCounter,
    RetailCounterList, RetailObjectiveProgress, RetailObjectivesCleared,
};

/// `CounterItem.iff` ids a match feeds, named as SuperSS-Dev names them.
pub(crate) mod counter {
    /// Normal Game: a versus game started (`game.cpp:2903`).
    pub(crate) const NORMAL_GAME: u32 = 0x6C40_0002;
    /// Normal game complete: a versus game played to its end (`versus.cpp:179`, `:279`).
    pub(crate) const NORMAL_GAME_COMPLETE: u32 = 0x6C40_0004;
    /// Holes completed (`game.cpp:2976-2977`).
    pub(crate) const HOLES: u32 = 0x6C40_0005;
    /// Hole in one (`sys_achievement.cpp:513-514`).
    pub(crate) const HOLE_IN_ONE: u32 = 0x6C40_0006;
    /// Albatross, eagle, birdie and par, in that order (`sys_achievement.cpp:516-529`).
    pub(crate) const ALBATROSS: u32 = 0x6C40_0007;
    /// Eagle.
    pub(crate) const EAGLE: u32 = 0x6C40_0008;
    /// Birdie.
    pub(crate) const BIRDIE: u32 = 0x6C40_0009;
    /// Par.
    pub(crate) const PAR: u32 = 0x6C40_000A;
    /// Score against par for the game (`game.cpp:3002-3003`).
    pub(crate) const SCORE: u32 = 0x6C40_000C;
    /// Pang earned in the game (`game.cpp:2999-3000`).
    pub(crate) const PANG: u32 = 0x6C40_000D;
    /// Versus game (`versus.cpp:70`).
    pub(crate) const VERSUS: u32 = 0x6C40_001D;
    /// Daily quest objectives cleared in the batch (`sys_achievement.cpp:671-697`).
    pub(crate) const CLEAR_DAILY_QUEST: u32 = 0x6C40_0039;
    /// Course practice finished (`practice.cpp:142`).
    pub(crate) const COURSE_PRACTICE: u32 = 0x6C40_003E;
    /// Shots and putts (`game.cpp:2973-2974`).
    pub(crate) const SHOTS: u32 = 0x6C40_0055;
    /// Pangya-timed shots (`game.cpp:2996-2997`).
    pub(crate) const PANGYA_SHOTS: u32 = 0x6C40_000B;
    /// Out of bounds (`game.cpp:2967-2968`).
    pub(crate) const OUT_OF_BOUNDS: u32 = 0x6C40_004C;
    /// Bunker shots (`game.cpp:2970-2971`).
    pub(crate) const BUNKERS: u32 = 0x6C40_004E;
    /// Yards travelled (`game.cpp:2979-2980`).
    pub(crate) const YARDS: u32 = 0x6C40_0056;
    /// Best drive, whole yards (`game.cpp:2984-2985`).
    pub(crate) const BEST_DRIVE: u32 = 0x6C40_0057;
    /// Best chip-in (`game.cpp:2987-2988`).
    pub(crate) const BEST_CHIP_IN: u32 = 0x6C40_0058;
    /// Best long putt (`game.cpp:2990-2991`).
    pub(crate) const BEST_LONG_PUTT: u32 = 0x6C40_0077;
    /// An item exchanged at Cadie's Magic Box (`channel.cpp:7230`).
    pub(crate) const MAGIC_BOX_EXCHANGE: u32 = 0x6C40_0082;
    /// Character mastery slot unlocked (`channel.cpp:7684`).
    pub(crate) const MASTERY_EXPAND: u32 = 0x6C40_00C3;
}

/// SuperSS-Dev `getCharacterCounterTypeId` (`sys_achievement.cpp:282-332`).
fn character_counter(character_type_id: u32) -> Option<u32> {
    Some(match character_type_id {
        0x0400_0000 => 0x6C40_000F,
        0x0400_0001 => 0x6C40_0010,
        0x0400_0002 => 0x6C40_0011,
        0x0400_0003 => 0x6C40_0012,
        0x0400_0004 => 0x6C40_0013,
        0x0400_0005 => 0x6C40_0014,
        0x0400_0006 => 0x6C40_0015,
        0x0400_0007 => 0x6C40_0016,
        0x0400_0008 => 0x6C40_0017,
        0x0400_0009 => 0x6C40_0018,
        0x0400_000A => 0x6C40_0040,
        0x0400_000B => 0x6C40_00B9,
        0x0400_000C => 0x6C40_00BA,
        0x0400_000E => 0x6C40_00C4,
        _ => return None,
    })
}

/// SuperSS-Dev `getCourseCounterTypeId`, keyed by the wire course ordinal
/// (`sys_achievement.cpp:414-485`).
fn course_counter(course: u8) -> Option<u32> {
    Some(match course {
        0..=11 => 0x6C40_0020 + u32::from(course),
        13 => 0x6C40_002C,
        14 => 0x6C40_002D,
        15 => 0x6C40_002E,
        16 => 0x6C40_002F,
        17 => 0x6C40_006D,
        18 => 0x6C40_0031,
        19 => 0x6C40_0030,
        20 => 0x6C40_00A1,
        21 => 0x6C40_00C5,
        _ => return None,
    })
}

/// SuperSS-Dev `getQntdHoleCounterTypeId` (`sys_achievement.cpp:487-507`).
fn hole_count_counter(hole_count: u8) -> Option<u32> {
    Some(match hole_count {
        3 => 0x6C40_0069,
        6 => 0x6C40_006A,
        9 => 0x6C40_006B,
        18 => 0x6C40_006C,
        _ => return None,
    })
}

/// SuperSS-Dev `getScoreCounterTypeId` (`sys_achievement.cpp:509-533`): a hole in one counts as
/// itself whatever the par, otherwise albatross through par; worse scores count nothing.
fn hole_score_counter(strokes: u32, par: u8) -> Option<u32> {
    if strokes == 1 {
        return Some(counter::HOLE_IN_ONE);
    }
    match i64::from(strokes) - i64::from(par) {
        -3 => Some(counter::ALBATROSS),
        -2 => Some(counter::EAGLE),
        -1 => Some(counter::BIRDIE),
        0 => Some(counter::PAR),
        _ => None,
    }
}

/// Holes a retail card can hold.
const MAX_CARD_HOLES: usize = 18;

/// What one connection saw of the match it is playing, kept for the settlement.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MatchTally {
    /// The player's own account, to find its row in a two-player result.
    pub(crate) account_id: Option<AccountId>,
    /// Zero-based wire course ordinal.
    pub(crate) course: u8,
    /// Card length.
    pub(crate) hole_count: u8,
    /// Course hole number of each card entry, from the same order the client was sent.
    pub(crate) hole_numbers: [u8; MAX_CARD_HOLES],
    /// A practice room rather than a versus room.
    pub(crate) practice: bool,
    /// Equipped character's catalog id.
    pub(crate) character_type_id: u32,
    /// Strokes of each completed card entry.
    strokes: [u16; MAX_CARD_HOLES],
    /// Completed card entries.
    holes_done: u8,
}

impl MatchTally {
    /// Starts a tally for a card.
    pub(crate) fn new(
        account_id: Option<AccountId>,
        course: u8,
        hole_numbers: &[u8],
        practice: bool,
        character_type_id: u32,
    ) -> Self {
        let mut numbers = [0; MAX_CARD_HOLES];
        let count = hole_numbers.len().min(MAX_CARD_HOLES);
        numbers[..count].copy_from_slice(&hole_numbers[..count]);
        Self {
            account_id,
            course,
            hole_count: u8::try_from(count).unwrap_or(u8::MAX),
            hole_numbers: numbers,
            practice,
            character_type_id,
            strokes: [0; MAX_CARD_HOLES],
            holes_done: 0,
        }
    }

    /// Records the strokes of the card entry just completed. A zero count (a replayed finish)
    /// and anything past the card are ignored.
    pub(crate) fn finish_hole(&mut self, strokes: u32) {
        let index = usize::from(self.holes_done);
        if strokes == 0 || index >= usize::from(self.hole_count) {
            return;
        }
        self.strokes[index] = u16::try_from(strokes).unwrap_or(u16::MAX);
        self.holes_done += 1;
    }

    fn completed_holes(&self) -> impl Iterator<Item = (u8, u32)> + '_ {
        self.hole_numbers
            .iter()
            .zip(self.strokes)
            .take(usize::from(self.holes_done))
            .map(|(number, strokes)| (*number, u32::from(strokes)))
    }
}

/// How the player's game ended.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MatchOutcome {
    /// Played to the end of the card, not forfeited.
    pub(crate) completed: bool,
    /// Pang the match paid.
    pub(crate) pang: u64,
    /// The settled score, used when the course's per-hole pars are unknown.
    pub(crate) score: i64,
}

/// The counter deltas a settled game produces, as `Game::initAchievement`,
/// `Game::requestFinishHole`, `Game::records_player_achievement` and the versus/practice finish
/// paths add them (`game.cpp:1690-1721`, `:2896-3003`; `versus.cpp:60-70`, `:170-182`;
/// `practice.cpp:142`).
pub(crate) fn match_counters(
    tally: &MatchTally,
    pars: Option<[u8; 18]>,
    outcome: MatchOutcome,
) -> BTreeMap<u32, i64> {
    let mut batch = BTreeMap::new();
    let mut add = |counter: u32, value: i64| {
        if value != 0 {
            *batch.entry(counter).or_insert(0) += value;
        }
    };
    if tally.practice {
        if outcome.completed {
            add(counter::COURSE_PRACTICE, 1);
        }
    } else {
        add(counter::NORMAL_GAME, 1);
        add(counter::VERSUS, 1);
        if let Some(counter) = character_counter(tally.character_type_id) {
            add(counter, 1);
        }
        if let Some(counter) = course_counter(tally.course) {
            add(counter, 1);
        }
        if let Some(counter) = hole_count_counter(tally.hole_count) {
            add(counter, 1);
        }
        if outcome.completed {
            add(counter::NORMAL_GAME_COMPLETE, 1);
        }
    }
    let mut holes = 0;
    let mut shots = 0;
    let mut score = 0;
    for (number, strokes) in tally.completed_holes() {
        holes += 1;
        shots += i64::from(strokes);
        if let Some(par) =
            pars.and_then(|pars| pars.get(usize::from(number).checked_sub(1)?).copied())
        {
            score += i64::from(strokes) - i64::from(par);
            if let Some(counter) = hole_score_counter(strokes, par) {
                add(counter, 1);
            }
        }
    }
    add(counter::HOLES, holes);
    add(counter::SHOTS, shots);
    add(
        counter::SCORE,
        if pars.is_some() { score } else { outcome.score },
    );
    add(
        counter::PANG,
        i64::try_from(outcome.pang).unwrap_or(i64::MAX),
    );
    batch
}

/// The counters SuperSS-Dev's `Game::records_player_achievement` takes from the client's own
/// match record (`game.cpp:2960-3003`), from the `0x0006` statistics. Strokes, holes, score and
/// pang are not here: [`match_counters`] counts those from the settled match. A distance counts
/// in whole yards and only from one yard up, as the reference truncates it.
pub(crate) fn statistics_counters(statistics: &MatchStatisticsDelta) -> BTreeMap<u32, i64> {
    let yards = |value: f32| {
        if value.is_finite() && value >= 1.0 {
            // Truncation is the reference's; the cap keeps a hostile report inside i64.
            value.min(1_000_000.0) as i64
        } else {
            0
        }
    };
    [
        (counter::OUT_OF_BOUNDS, i64::from(statistics.out_of_bounds)),
        (counter::BUNKERS, i64::from(statistics.bunkers)),
        (counter::YARDS, i64::from(statistics.distance)),
        (counter::BEST_DRIVE, yards(statistics.best_drive)),
        (counter::BEST_CHIP_IN, yards(statistics.best_chip_in)),
        (counter::BEST_LONG_PUTT, yards(statistics.best_long_putt)),
        (counter::PANGYA_SHOTS, i64::from(statistics.pangya_shots)),
    ]
    .into_iter()
    .filter(|(_, value)| *value > 0)
    .collect()
}

/// `CHECK_BETTER` (`sys_achievement.cpp:707`): a negative goal is met at or below it, any other
/// at or above it.
fn better(goal: i64, value: i64) -> bool {
    if goal < 0 {
        goal >= value
    } else {
        goal <= value
    }
}

/// What one evaluation changed.
#[derive(Debug, Default)]
pub(crate) struct Evaluation {
    /// Counter updates to persist.
    pub(crate) progress: Vec<QuestCounterProgress>,
    /// The same updates as `0x0216` entries.
    pub(crate) changes: Vec<RetailStatusChange>,
    /// Objectives cleared, for `0x022E`.
    pub(crate) cleared: Vec<RetailClearedObjective>,
    /// Quest ids with a changed counter, for `0x0220`.
    pub(crate) changed: Vec<i64>,
}

/// Checks every uncleared objective of every accepted quest and active achievement against one
/// batch, updating `quests` in place.
///
/// `rule` returns an objective's `(counter typeid, goal)` entries; `accumulates` says whether a
/// quest's counters grow on a partial match — always for a daily quest, and for an achievement
/// only when it has a base objective (`sys_achievement.cpp:864-866`).
///
/// Unlike SuperSS-Dev, every objective owns its counter, so the shared base counter the
/// reference splits on clear (`sys_achievement.cpp:799-834`) needs no special case: the
/// objectives of one achievement accumulate the same deltas and stop when they clear.
pub(crate) fn evaluate(
    quests: &mut [PlayerQuest],
    batch: &BTreeMap<u32, i64>,
    rule: &dyn Fn(u32) -> Option<Vec<(u32, i64)>>,
    accumulates: &dyn Fn(&PlayerQuest) -> bool,
    now: SystemTime,
) -> Evaluation {
    let mut evaluation = Evaluation::default();
    if batch.is_empty() {
        return evaluation;
    }
    for quest in quests.iter_mut().filter(|quest| quest.accepted) {
        let grows = accumulates(quest);
        let mut changed = false;
        for counter in quest
            .counters
            .iter_mut()
            .filter(|counter| counter.cleared_at.is_none())
        {
            let Some(entries) = rule(counter.objective_type_id) else {
                continue;
            };
            let Some(delta) = batch.get(&counter.counter_type_id).copied() else {
                continue;
            };
            let value = i64::from(counter.value);
            let mut clear = false;
            let mut increment = false;
            let mut matched = !entries.is_empty();
            for (counter_type_id, goal) in entries {
                let Some(batch_value) = batch.get(&counter_type_id).copied() else {
                    matched = false;
                    break;
                };
                if counter_type_id == counter.counter_type_id {
                    if better(goal, value + batch_value) {
                        clear = true;
                    } else if goal == 1 {
                        // A goal of one is a single-game condition, not a running total.
                        matched = false;
                        break;
                    } else {
                        increment = true;
                    }
                } else if !better(goal, batch_value) {
                    matched = false;
                    break;
                }
            }
            if !matched || !(clear || (increment && grows)) || delta <= 0 {
                continue;
            }
            let after =
                u32::try_from((value + delta).clamp(0, i64::from(u32::MAX))).unwrap_or(u32::MAX);
            evaluation.progress.push(QuestCounterProgress {
                counter_id: counter.id,
                before: counter.value,
                after,
                cleared: clear,
            });
            evaluation
                .changes
                .push(counter_change(counter, counter.value, after));
            counter.value = after;
            if clear {
                counter.cleared_at = Some(now);
                evaluation.cleared.push(RetailClearedObjective {
                    type_id: quest.quest_type_id,
                    objective_type_id: counter.objective_type_id,
                });
            }
            changed = true;
        }
        if changed {
            evaluation.changed.push(quest.id);
        }
    }
    evaluation
}

/// Status of a quest or achievement on the wire.
fn group_status(quest: &PlayerQuest) -> RetailAchievementStatus {
    match quest.kind {
        QuestKind::Daily if !quest.accepted => RetailAchievementStatus::Pending,
        QuestKind::Achievement
            if !quest.counters.is_empty()
                && quest
                    .counters
                    .iter()
                    .all(|counter| counter.cleared_at.is_some()) =>
        {
            RetailAchievementStatus::Concluded
        }
        _ => RetailAchievementStatus::Active,
    }
}

impl<R> GameService<R>
where
    R: HandoverRepository + PlayerRepository + MatchRepository + EconomyRepository + 'static,
{
    /// One quest or achievement in the `0x021E`/`0x0220` group shape. An offered daily quest has
    /// no counters yet; its objectives are listed with a zero counter, the reference's "no
    /// counter" form (`mgr_achievement.cpp:388-396`).
    fn achievement_group(&self, quest: &PlayerQuest) -> RetailAchievementGroup {
        let objectives = if quest.counters.is_empty() && quest.kind == QuestKind::Daily {
            self.catalog
                .quest(ItemTypeId::new(quest.quest_type_id))
                .map(|definition| {
                    definition
                        .objectives
                        .iter()
                        .map(|objective| RetailQuestObjective {
                            objective_type_id: objective.get(),
                            counter_type_id: 0,
                            counter_id: 0,
                            cleared_at: 0,
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            quest
                .counters
                .iter()
                .map(|counter| RetailQuestObjective {
                    objective_type_id: counter.objective_type_id,
                    counter_type_id: counter.counter_type_id,
                    counter_id: quest_wire_id(counter.id),
                    cleared_at: counter.cleared_at.map_or(0, unix_seconds),
                })
                .collect()
        };
        RetailAchievementGroup {
            type_id: quest.quest_type_id,
            id: quest_wire_id(quest.id),
            status: group_status(quest),
            objectives,
        }
    }

    /// Every achievement's objectives with the counter and target that track them.
    fn achievement_objectives(&self) -> Vec<(u32, Vec<QuestObjective>)> {
        self.catalog
            .achievements()
            .into_iter()
            .filter_map(|achievement| {
                let objectives: Vec<_> = achievement
                    .objectives
                    .iter()
                    .filter_map(|stuff| {
                        let (counter_type_id, target) =
                            self.catalog.quest_stuff(*stuff)?.first().copied()?;
                        (target > 0 && target <= i32::MAX as u32).then_some(QuestObjective {
                            objective_type_id: stuff.get(),
                            counter_type_id,
                            target,
                        })
                    })
                    .collect();
                (!objectives.is_empty()).then(|| (achievement.type_id.get(), objectives))
            })
            .collect()
    }

    /// Sends the login counter list (`0x021D`) and achievement list (`0x021E`), creating the
    /// player's achievements on first login (`login_task.cpp:152-153`,
    /// `mgr_achievement.cpp:94-123`). A storage failure sends empty lists rather than leaving
    /// the client without them.
    pub(crate) async fn send_retail_achievements(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
    ) -> Result<(), GameRuntimeError> {
        let objectives = self.achievement_objectives();
        if !objectives.is_empty()
            && let Err(error) = self
                .repository
                .ensure_achievements(account_id, objectives)
                .await
        {
            tracing::warn!(?error, "achievements could not be created at login");
        }
        let quests = match self.repository.load_quest_progress(account_id).await {
            Ok(quests) => quests,
            Err(error) => {
                tracing::warn!(?error, "achievements could not be loaded at login");
                Vec::new()
            }
        };
        let counters = quests
            .iter()
            .flat_map(|quest| &quest.counters)
            .map(|counter| RetailCounter {
                type_id: counter.counter_type_id,
                id: quest_wire_id(counter.id),
                value: counter.value,
            })
            .collect();
        for packet in RetailCounterList::split(counters) {
            self.send(framed, &packet).await?;
        }
        let groups = quests
            .iter()
            .map(|quest| self.achievement_group(quest))
            .collect();
        for packet in RetailAchievementList::split(groups) {
            self.send(framed, &packet).await?;
        }
        Ok(())
    }

    /// Answers `0x0157` with the achievement window data (`0x022D`, then `0x022C {0}`), or
    /// `0x022C {1}` when the request or the lookup fails (`packet_func_sv.cpp:3627-3678`).
    pub(crate) async fn handle_retail_achievement_request(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        payload: &[u8],
    ) -> Result<(), GameRuntimeError> {
        let failed = RetailAchievementStatusResult { status: 1 };
        let Ok(request) = decode_packet_payload::<RetailAchievementStatusRequest>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        ) else {
            tracing::debug!(payload_bytes = payload.len(), "achievement request refused");
            return self.send(framed, &failed).await;
        };
        // Another player's window reads their stored progress, online or not.
        let Ok(target) = AccountId::new(i64::from(request.user_id)) else {
            return self.send(framed, &failed).await;
        };
        let quests = match self.repository.load_quest_progress(target).await {
            Ok(quests) => quests,
            Err(error) => {
                tracing::warn!(
                    ?error,
                    own = (target == account_id),
                    "achievement window failed"
                );
                return self.send(framed, &failed).await;
            }
        };
        let achievements = quests
            .iter()
            .filter(|quest| quest.kind == QuestKind::Achievement)
            .map(|quest| RetailAchievementProgress {
                type_id: quest.quest_type_id,
                id: quest_wire_id(quest.id),
                objectives: quest
                    .counters
                    .iter()
                    .map(|counter| RetailObjectiveProgress {
                        objective_type_id: counter.objective_type_id,
                        value: counter.value,
                        cleared_at: counter.cleared_at.map_or(0, unix_seconds),
                    })
                    .collect(),
            })
            .collect();
        for packet in RetailAchievementProgressList::split(achievements) {
            self.send(framed, &packet).await?;
        }
        self.send(framed, &RetailAchievementStatusResult { status: 0 })
            .await
    }

    /// Feeds a settled game to the player's daily quests and achievements: the server's own
    /// counters from the tally, plus the client-reported ones from its `0x0006` when it sent
    /// one. They form one batch, because objectives combine them (an out-of-bounds count with
    /// a completed game, say) and an objective only clears against a single batch.
    pub(crate) async fn settle_match_achievements(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        tally: &MatchTally,
        outcome: MatchOutcome,
        statistics: Option<&MatchStatisticsDelta>,
    ) -> Result<(), GameRuntimeError> {
        let pars = self.catalog.course_hole_pars(tally.course);
        let mut batch = match_counters(tally, pars, outcome);
        if let Some(statistics) = statistics {
            for (counter, value) in statistics_counters(statistics) {
                *batch.entry(counter).or_insert(0) += value;
            }
        }
        self.advance_achievements(framed, account_id, batch).await
    }

    /// Checks one counter batch against the player's daily quests and achievements, saves what
    /// moved, and tells the client: `0x0216` counters, `0x022E` cleared objectives and `0x0220`
    /// changed groups, the reference's order (`sys_achievement.cpp:120-247`). A storage failure
    /// is logged and the client sees no progress.
    pub(crate) async fn advance_achievements(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        batch: BTreeMap<u32, i64>,
    ) -> Result<(), GameRuntimeError> {
        if batch.is_empty() {
            return Ok(());
        }
        let mut quests = match self.repository.load_quest_progress(account_id).await {
            Ok(quests) => quests,
            Err(error) => {
                tracing::warn!(?error, "quest progress could not be loaded");
                return Ok(());
            }
        };
        let based: std::collections::BTreeSet<u32> = self
            .catalog
            .achievements()
            .into_iter()
            .filter(|achievement| achievement.base_objective.is_some())
            .map(|achievement| achievement.type_id.get())
            .collect();
        let rule = |objective: u32| {
            self.catalog
                .quest_stuff(ItemTypeId::new(objective))
                .map(|entries| {
                    entries
                        .into_iter()
                        .map(|(counter, goal)| {
                            (counter, i64::from(i32::from_le_bytes(goal.to_le_bytes())))
                        })
                        .collect()
                })
        };
        let accumulates = |quest: &PlayerQuest| match quest.kind {
            QuestKind::Daily => true,
            QuestKind::Achievement => based.contains(&quest.quest_type_id),
        };
        let now = self.clock.now();
        let mut evaluation = evaluate(&mut quests, &batch, &rule, &accumulates, now);
        // Daily quest objectives cleared in this batch feed the Clear Daily Quest counter of the
        // achievements in a second pass (`sys_achievement.cpp:671-697`).
        let daily_clears = evaluation
            .cleared
            .iter()
            .filter(|cleared| {
                quests.iter().any(|quest| {
                    quest.kind == QuestKind::Daily && quest.quest_type_id == cleared.type_id
                })
            })
            .count();
        if daily_clears > 0 {
            let batch = BTreeMap::from([(
                counter::CLEAR_DAILY_QUEST,
                i64::try_from(daily_clears).unwrap_or(i64::MAX),
            )]);
            let mut achievements: Vec<PlayerQuest> = quests
                .iter()
                .filter(|quest| quest.kind == QuestKind::Achievement)
                .cloned()
                .collect();
            let second = evaluate(&mut achievements, &batch, &rule, &accumulates, now);
            for achievement in achievements {
                if let Some(slot) = quests.iter_mut().find(|quest| quest.id == achievement.id) {
                    *slot = achievement;
                }
            }
            evaluation.progress.extend(second.progress);
            evaluation.changes.extend(second.changes);
            evaluation.cleared.extend(second.cleared);
            evaluation.changed.extend(second.changed);
        }
        if evaluation.progress.is_empty() {
            return Ok(());
        }
        if let Err(error) = self
            .repository
            .apply_quest_progress(account_id, evaluation.progress)
            .await
        {
            tracing::warn!(?error, "quest progress could not be saved");
            return Ok(());
        }
        tracing::debug!(
            counters = evaluation.changes.len(),
            cleared = evaluation.cleared.len(),
            "counters advanced quests and achievements"
        );
        self.send(
            framed,
            &RetailStatusUpdate {
                status_date_unix_time: unix_seconds(now),
                changes: evaluation.changes,
            },
        )
        .await?;
        self.send(
            framed,
            &RetailObjectivesCleared {
                cleared: evaluation.cleared,
            },
        )
        .await?;
        let groups = quests
            .iter()
            .filter(|quest| evaluation.changed.contains(&quest.id))
            .map(|quest| self.achievement_group(quest))
            .collect();
        self.send(framed, &RetailAchievementUpdate { groups }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pangya_domain::QuestCounter;

    fn tally(holes: &[u8], strokes: &[u32], practice: bool) -> MatchTally {
        let mut tally = MatchTally::new(None, 0, holes, practice, 0x0400_0000);
        for value in strokes {
            tally.finish_hole(*value);
        }
        tally
    }

    fn outcome(completed: bool) -> MatchOutcome {
        MatchOutcome {
            completed,
            pang: 120,
            score: 9,
        }
    }

    #[test]
    fn a_versus_game_counts_start_completion_holes_and_scores() {
        let mut pars = [4; 18];
        pars[2] = 3;
        // Hole 1 par 4 in 3 (birdie), hole 3 par 3 in 1 (hole in one), hole 2 par 4 in 5.
        let batch = match_counters(
            &tally(&[1, 3, 2], &[3, 1, 5], false),
            Some(pars),
            outcome(true),
        );
        assert_eq!(
            batch,
            BTreeMap::from([
                (counter::NORMAL_GAME, 1),
                (counter::NORMAL_GAME_COMPLETE, 1),
                (counter::HOLES, 3),
                (counter::HOLE_IN_ONE, 1),
                (counter::BIRDIE, 1),
                (counter::SCORE, -2),
                (counter::PANG, 120),
                (0x6C40_000F, 1),
                (counter::VERSUS, 1),
                (0x6C40_0020, 1),
                (0x6C40_0069, 1),
                (counter::SHOTS, 9),
            ])
        );
    }

    #[test]
    fn unknown_pars_fall_back_to_the_settled_score_and_skip_hole_scores() {
        let batch = match_counters(&tally(&[1], &[4], false), None, outcome(false));
        assert_eq!(batch.get(&counter::SCORE), Some(&9));
        assert_eq!(batch.get(&counter::PAR), None);
        assert_eq!(batch.get(&counter::NORMAL_GAME_COMPLETE), None);
    }

    #[test]
    fn practice_counts_only_holes_shots_and_the_practice_finish() {
        let batch = match_counters(&tally(&[1], &[4], true), Some([4; 18]), outcome(true));
        assert_eq!(batch.get(&counter::COURSE_PRACTICE), Some(&1));
        assert_eq!(batch.get(&counter::PAR), Some(&1));
        assert_eq!(batch.get(&counter::NORMAL_GAME), None);
        assert_eq!(batch.get(&counter::VERSUS), None);
    }

    #[test]
    fn a_replayed_or_extra_hole_finish_is_ignored() {
        let tally = tally(&[1], &[0, 4, 5], false);
        assert_eq!(tally.completed_holes().collect::<Vec<_>>(), vec![(1, 4)]);
    }

    fn quest(kind: QuestKind, counters: Vec<(u32, u32, u32, u32)>) -> PlayerQuest {
        PlayerQuest {
            id: 1,
            kind,
            quest_type_id: 0x4c00_0001,
            accepted: true,
            counters: counters
                .into_iter()
                .enumerate()
                .map(
                    |(index, (objective, counter, value, target))| QuestCounter {
                        id: i64::try_from(index).expect("index") + 10,
                        objective_type_id: objective,
                        counter_type_id: counter,
                        value,
                        target,
                        cleared_at: None,
                    },
                )
                .collect(),
        }
    }

    fn rules(objective: u32) -> Option<Vec<(u32, i64)>> {
        match objective {
            // Win three versus games: accumulating.
            1 => Some(vec![(counter::NORMAL_GAME_COMPLETE, 3)]),
            // Complete one game at five under or better: a single-game condition.
            2 => Some(vec![
                (counter::NORMAL_GAME_COMPLETE, 1),
                (counter::SCORE, -5),
            ]),
            // Ten birdies.
            3 => Some(vec![(counter::BIRDIE, 10)]),
            _ => None,
        }
    }

    fn run(quests: &mut [PlayerQuest], batch: &[(u32, i64)], grows: bool) -> Evaluation {
        let batch: BTreeMap<u32, i64> = batch.iter().copied().collect();
        evaluate(quests, &batch, &rules, &|_| grows, SystemTime::UNIX_EPOCH)
    }

    #[test]
    fn an_accumulating_objective_grows_then_clears_at_its_goal() {
        let mut quests = vec![quest(
            QuestKind::Daily,
            vec![(1, counter::NORMAL_GAME_COMPLETE, 1, 3)],
        )];
        let first = run(&mut quests, &[(counter::NORMAL_GAME_COMPLETE, 1)], true);
        assert_eq!(first.cleared, Vec::new());
        assert_eq!(quests[0].counters[0].value, 2);
        let second = run(&mut quests, &[(counter::NORMAL_GAME_COMPLETE, 1)], true);
        assert_eq!(second.cleared.len(), 1);
        assert_eq!(second.progress[0].before, 2);
        assert_eq!(second.progress[0].after, 3);
        assert!(second.progress[0].cleared);
        assert!(quests[0].counters[0].cleared_at.is_some());
        let third = run(&mut quests, &[(counter::NORMAL_GAME_COMPLETE, 1)], true);
        assert!(third.progress.is_empty(), "a cleared objective stays put");
    }

    #[test]
    fn an_achievement_without_a_base_does_not_accumulate() {
        let mut quests = vec![quest(
            QuestKind::Achievement,
            vec![(3, counter::BIRDIE, 0, 10)],
        )];
        let evaluation = run(&mut quests, &[(counter::BIRDIE, 2)], false);
        assert!(evaluation.progress.is_empty());
        let mut based = vec![quest(
            QuestKind::Achievement,
            vec![(3, counter::BIRDIE, 0, 10)],
        )];
        let evaluation = run(&mut based, &[(counter::BIRDIE, 2)], true);
        assert_eq!(evaluation.progress[0].after, 2);
    }

    #[test]
    fn a_secondary_condition_gates_a_single_game_objective() {
        let mut quests = vec![quest(
            QuestKind::Daily,
            vec![(2, counter::NORMAL_GAME_COMPLETE, 0, 1)],
        )];
        let missed = run(
            &mut quests,
            &[(counter::NORMAL_GAME_COMPLETE, 1), (counter::SCORE, -4)],
            true,
        );
        assert!(missed.progress.is_empty());
        let met = run(
            &mut quests,
            &[(counter::NORMAL_GAME_COMPLETE, 1), (counter::SCORE, -6)],
            true,
        );
        assert_eq!(met.cleared.len(), 1);
        assert_eq!(met.changed, vec![1]);
    }

    #[test]
    fn an_offered_quest_is_not_advanced() {
        let mut offered = quest(
            QuestKind::Daily,
            vec![(1, counter::NORMAL_GAME_COMPLETE, 0, 3)],
        );
        offered.accepted = false;
        let mut quests = vec![offered];
        assert!(
            run(&mut quests, &[(counter::NORMAL_GAME_COMPLETE, 1)], true)
                .progress
                .is_empty()
        );
    }

    #[test]
    fn a_concluded_achievement_reports_status_four() {
        let mut quests = vec![quest(
            QuestKind::Achievement,
            vec![(3, counter::BIRDIE, 9, 10)],
        )];
        assert_eq!(group_status(&quests[0]), RetailAchievementStatus::Active);
        run(&mut quests, &[(counter::BIRDIE, 1)], true);
        assert_eq!(group_status(&quests[0]), RetailAchievementStatus::Concluded);
    }

    #[test]
    fn reported_statistics_become_their_counters_in_whole_yards() {
        let batch = statistics_counters(&MatchStatisticsDelta {
            out_of_bounds: 2,
            bunkers: 1,
            distance: 1234,
            pangya_shots: 7,
            best_drive: 251.9,
            best_chip_in: 0.9,
            best_long_putt: f32::NAN,
            strokes: 40,
            ..MatchStatisticsDelta::default()
        });
        assert_eq!(
            batch,
            BTreeMap::from([
                (counter::PANGYA_SHOTS, 7),
                (counter::OUT_OF_BOUNDS, 2),
                (counter::BUNKERS, 1),
                (counter::YARDS, 1234),
                (counter::BEST_DRIVE, 251),
            ])
        );
    }
}
