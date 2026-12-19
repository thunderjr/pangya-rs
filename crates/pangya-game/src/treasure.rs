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

#[cfg(test)]
mod tests {
    use super::{TreasureBonus, TreasureMeter, hole_points};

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
