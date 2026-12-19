//! Treasure Hunter points (issues #5/#90).
//!
//! Every finished hole adds points to a meter by its score against par, plus a bonus from the
//! player's caddie and special cards. SuperSS-Dev: `TreasureHunterSystem::calcPointNormal`
//! (`Game Server/GAME/treasure_hunter_system.cpp:281-313`), the bonus `getPoint`
//! (`TYPE/game_type.hpp:770-791`) and `Game::getPlayerTreasureInfo` (`GAME/game.cpp:933-1001`).

/// Points one hole earns by its score against par.
///
/// A hole in one earns 100 at any par; albatross 100, eagle 50, birdie 30, par 15. SuperSS's
/// switch has no `break` between its bogey and +4 cases, so a bogey through +4 all earn 1
/// (`treasure_hunter_system.cpp:301-309`); that is kept as written. Anything else earns 0.
#[must_use]
pub fn hole_points(strokes: u32, par: u32) -> u32 {
    if strokes == 1 {
        return 100;
    }
    match i64::from(strokes) - i64::from(par) {
        -3 => 100,
        -2 => 50,
        -1 => 30,
        0 => 15,
        1..=4 => 1,
        _ => 0,
    }
}

/// The per-hole bonus a player's cards add.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TreasureBonus {
    /// Added to every hole.
    pub all_score: u8,
    /// Added on a par.
    pub par_score: u8,
    /// Added on a birdie.
    pub birdie_score: u8,
    /// Added on an eagle.
    pub eagle_score: u8,
}

impl TreasureBonus {
    /// Builds the bonus from the caddie cards in slots 5–8 of the equipped character and the
    /// running special cards. Caddie effect 8 sets the all-score bonus, 9 par, 10 birdie and
    /// 14 eagle, each assigned so the last such card wins; a running special card with effect
    /// 18 adds to the all-score bonus (`GAME/game.cpp:943-988`).
    #[must_use]
    pub fn from_cards(
        caddie_effects: impl IntoIterator<Item = (u16, u16)>,
        special_effects: impl IntoIterator<Item = (u16, u16)>,
    ) -> Self {
        let mut bonus = Self::default();
        let byte = |amount: u16| u8::try_from(amount).unwrap_or(u8::MAX);
        for (effect, amount) in caddie_effects {
            match effect {
                8 => bonus.all_score = byte(amount),
                9 => bonus.par_score = byte(amount),
                10 => bonus.birdie_score = byte(amount),
                14 => bonus.eagle_score = byte(amount),
                _ => {}
            }
        }
        for (effect, amount) in special_effects {
            if effect == 18 {
                bonus.all_score = bonus.all_score.wrapping_add(byte(amount));
            }
        }
        bonus
    }

    /// Two players' bonuses summed field by field into SuperSS's `u8`s, as the versus meter
    /// carries every player's (`GAME/versus_base.cpp:4695-4703`).
    #[must_use]
    pub const fn combined(self, other: Self) -> Self {
        Self {
            all_score: self.all_score.wrapping_add(other.all_score),
            par_score: self.par_score.wrapping_add(other.par_score),
            birdie_score: self.birdie_score.wrapping_add(other.birdie_score),
            eagle_score: self.eagle_score.wrapping_add(other.eagle_score),
        }
    }

    /// The bonus one hole earns: the all-score bonus, plus the par, birdie or eagle bonus for
    /// that score. A hole in one takes the all-score bonus alone. SuperSS sums into a `u8`.
    #[must_use]
    pub fn for_hole(self, strokes: u32, par: u32) -> u32 {
        let mut bonus = self.all_score;
        if strokes != 1 {
            let extra = match i64::from(strokes) - i64::from(par) {
                0 => self.par_score,
                -1 => self.birdie_score,
                -2 => self.eagle_score,
                _ => 0,
            };
            bonus = bonus.wrapping_add(extra);
        }
        u32::from(bonus)
    }
}

/// One player's running Treasure Hunter meter for a card.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TreasureMeter {
    /// Points so far.
    pub points: u32,
    /// The player's card bonus, read as the match starts.
    pub bonus: TreasureBonus,
    /// Par of each card entry in play order.
    pars: [u8; 18],
    /// Card entries finished.
    holes_done: u8,
}

impl TreasureMeter {
    /// A fresh meter for a card whose played holes have these pars.
    #[must_use]
    pub fn new(bonus: TreasureBonus, pars: &[u8]) -> Self {
        let mut played = [0; 18];
        let count = pars.len().min(played.len());
        played[..count].copy_from_slice(&pars[..count]);
        Self {
            points: 0,
            bonus,
            pars: played,
            holes_done: 0,
        }
    }

    /// Adds the next card entry, finished in `strokes`, and returns the new total. A zero count
    /// (a replayed finish) or an entry past the card adds nothing.
    pub fn finish_hole(&mut self, strokes: u32) -> u32 {
        let Some(par) = self.pars.get(usize::from(self.holes_done)).copied() else {
            return self.points;
        };
        if strokes == 0 || par == 0 {
            return self.points;
        }
        let par = u32::from(par);
        self.points = self
            .points
            .saturating_add(hole_points(strokes, par))
            .saturating_add(self.bonus.for_hole(strokes, par));
        self.holes_done += 1;
        self.points
    }
}

/// The one Treasure Hunter meter a versus room shares (`GAME/versus_base.cpp:4716-4746`): every
/// player's finished hole adds its points plus the summed bonus of everyone in the match.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SharedTreasure {
    /// Points so far.
    pub points: u32,
    /// Every contributing player's bonus, summed.
    pub bonus: TreasureBonus,
    /// Players whose bonus is already in.
    contributed: Vec<pangya_domain::PlayerConnectionId>,
}

impl SharedTreasure {
    /// Adds one player's bonus, once.
    pub fn contribute(&mut self, caller: pangya_domain::PlayerConnectionId, bonus: TreasureBonus) {
        if !self.contributed.contains(&caller) {
            self.contributed.push(caller);
            self.bonus = self.bonus.combined(bonus);
        }
    }

    /// Adds one player's finished hole and returns the new total.
    pub fn add_hole(&mut self, strokes: u32, par: u32) -> u32 {
        if strokes > 0 && par > 0 {
            self.points = self
                .points
                .saturating_add(hole_points(strokes, par))
                .saturating_add(self.bonus.for_hole(strokes, par));
        }
        self.points
    }
}

/// The Pang Pouch, whose quantity SuperSS never randomises (`treasure_hunter_system.cpp:395`).
pub const PANG_POUCH_TYPE_ID: u32 = 0x1a00_0010;

/// How many treasure boxes a meter opens: one per 100 points, scaled by the course's treasure
/// point out of 1,000, and at least one (`TreasureHunterSystem::drawItem`,
/// `treasure_hunter_system.cpp:352-386`, at the default server rate of 100).
#[must_use]
pub fn box_count(points: u32, course_point: u32) -> usize {
    let scaled = u64::from(points) * u64::from(course_point.min(1_000)) / 1_000;
    usize::try_from(scaled / 100).unwrap_or(usize::MAX).max(1)
}

/// Draws `boxes` items from the table, each with replacement and by weight (zero weighs 100).
/// An item allowing more than one yields 1..=max, except the Pang Pouch, which always yields
/// its full amount (`treasure_hunter_system.cpp:370-400`).
pub fn draw<T: Copy>(
    table: &[(T, u32, u32)],
    boxes: usize,
    rng: &mut impl rand::RngCore,
    is_pang_pouch: impl Fn(T) -> bool,
) -> Vec<(T, u32)> {
    let weight = |raw: u32| if raw == 0 { 100 } else { u64::from(raw) };
    let total: u64 = table.iter().map(|(_, _, raw)| weight(*raw)).sum();
    if total == 0 {
        return Vec::new();
    }
    (0..boxes)
        .filter_map(|_| {
            let mut ticket = rng.next_u64() % total;
            let (item, max, _) = table.iter().copied().find(|(_, _, raw)| {
                let weight = weight(*raw);
                if ticket < weight {
                    true
                } else {
                    ticket -= weight;
                    false
                }
            })?;
            let quantity = if max > 1 && !is_pang_pouch(item) {
                1 + rng.next_u32() % max
            } else {
                max.max(1)
            };
            Some((item, quantity))
        })
        .collect()
}

/// Hands a shared draw out in turn, best place first, as SuperSS's versus does
/// (`GAME/versus_base.cpp:4748-4788`).
pub fn deal<P: Copy, T: Copy>(drawn: &[T], players: &[P]) -> Vec<(P, T)> {
    if players.is_empty() {
        return Vec::new();
    }
    drawn
        .iter()
        .enumerate()
        .map(|(index, item)| (players[index % players.len()], *item))
        .collect()
}

#[cfg(test)]
mod tests {
    use pangya_domain::PlayerConnectionId;

    use rand::SeedableRng;
    use rand_chacha::ChaCha8Rng;

    use super::{SharedTreasure, TreasureBonus, TreasureMeter, box_count, deal, draw, hole_points};

    #[test]
    fn boxes_are_one_per_hundred_points_scaled_by_the_course_and_at_least_one() {
        assert_eq!(box_count(0, 1_000), 1);
        assert_eq!(box_count(250, 1_000), 2);
        assert_eq!(box_count(1_000, 500), 5);
        assert_eq!(
            box_count(1_000, 5_000),
            10,
            "the course point caps at 1,000"
        );
    }

    #[test]
    fn draws_pick_by_weight_with_replacement_and_keep_the_pang_pouch_whole() {
        let mut rng = ChaCha8Rng::seed_from_u64(9);
        let table = [(1_u32, 3, 0), (2, 1, 100), (3, 5000, 100)];
        let drawn = draw(&table, 300, &mut rng, |item| item == 3);
        assert_eq!(drawn.len(), 300);
        for (item, quantity) in &drawn {
            match item {
                1 => assert!((1..=3).contains(quantity)),
                2 => assert_eq!(*quantity, 1),
                _ => assert_eq!(*quantity, 5000, "the Pang Pouch is never split"),
            }
        }
        assert!(
            [1, 2, 3]
                .iter()
                .all(|item| drawn.iter().any(|(drawn, _)| drawn == item))
        );
        assert!(draw::<u32>(&[], 3, &mut rng, |_| false).is_empty());
    }

    #[test]
    fn a_shared_draw_is_dealt_in_turn_from_the_best_place() {
        assert_eq!(
            deal(&[10, 11, 12], &['a', 'b']),
            [('a', 10), ('b', 11), ('a', 12)]
        );
        assert!(deal::<char, u32>(&[1], &[]).is_empty());
    }

    #[test]
    fn the_shared_meter_sums_every_players_holes_and_bonuses_once() {
        let first = PlayerConnectionId::new(1).expect("connection");
        let second = PlayerConnectionId::new(2).expect("connection");
        let mut shared = SharedTreasure::default();
        let bonus = TreasureBonus {
            all_score: 3,
            ..TreasureBonus::default()
        };
        shared.contribute(first, bonus);
        shared.contribute(first, bonus);
        shared.contribute(second, bonus);
        assert_eq!(shared.bonus.all_score, 6, "each player's bonus once");
        assert_eq!(shared.add_hole(4, 4), 21, "par 15 + 6");
        assert_eq!(shared.add_hole(3, 4), 57, "birdie 30 + 6");
    }

    #[test]
    fn hole_points_follow_superss_including_its_bogey_fall_through() {
        let on_par_four = |strokes| hole_points(strokes, 4);
        assert_eq!(on_par_four(1), 100, "hole in one");
        assert_eq!(hole_points(2, 5), 100, "albatross");
        assert_eq!(on_par_four(2), 50);
        assert_eq!(on_par_four(3), 30);
        assert_eq!(on_par_four(4), 15);
        assert_eq!([5, 6, 7, 8].map(on_par_four), [1; 4]);
        assert_eq!(on_par_four(9), 0);
    }

    #[test]
    fn caddie_cards_assign_and_special_cards_add() {
        let bonus = TreasureBonus::from_cards([(8, 3), (8, 7), (10, 8)], [(18, 5), (2, 10)]);
        assert_eq!(
            bonus,
            TreasureBonus {
                all_score: 12,
                par_score: 0,
                birdie_score: 8,
                eagle_score: 0,
            }
        );
        assert_eq!(bonus.for_hole(3, 4), 20, "birdie");
        assert_eq!(bonus.for_hole(4, 4), 12, "par");
        assert_eq!(
            bonus.for_hole(1, 3),
            12,
            "a hole in one takes the all-score bonus alone"
        );
    }

    #[test]
    fn the_meter_adds_points_and_bonus_per_hole() {
        let bonus = TreasureBonus {
            all_score: 5,
            ..TreasureBonus::default()
        };
        let mut meter = TreasureMeter::new(bonus, &[4, 4]);
        assert_eq!(meter.finish_hole(4), 20);
        assert_eq!(meter.finish_hole(0), 20, "a replayed finish adds nothing");
        assert_eq!(meter.finish_hole(3), 55);
        assert_eq!(meter.finish_hole(3), 55, "nothing past the card");
    }
}
