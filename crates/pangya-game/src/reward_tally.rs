//! A player's shot-sync Pang, bounded before it can become a `retail-v1` reward.
//!
//! The retail client reports its own cumulative Pang and bonus Pang in every shot sync, and the
//! reference servers store them as reported (SuperSS-Dev `Game Server/GAME/versus_base.cpp:
//! 3312-3313`, `GAME/tourney_base.cpp:1976-1977`). SuperSS only logs a bonus above 10 000 as a
//! likely hack (`GAME/game.cpp:2656`); K4T kicks a player whose Pang jumps by more than 4 000 in
//! one shot (`Py_Game/Game/Modes/PracticeMode.cs:249-257`). This server keeps the client's
//! figures but bounds them: a cumulative figure never goes down, rises by at most
//! [`RetailRewardConfig::max_pang_per_sync`] in one sync, and the card's Pang plus bonus never
//! passes [`RetailRewardConfig::max_pang_per_hole`] per hole. What the bounds remove is counted
//! and logged, and settles with the match so an operator can see it.

use pangya_domain::{RetailRewardEvidence, RetailRewardRates};
use pangya_protocol::{SHOT_DISPLAY_CLEAR_BONUS, SHOT_DISPLAY_HOLED};

/// Operator settings for `retail-v1` match rewards.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRewardConfig {
    /// Most a cumulative Pang or bonus figure may rise in one shot sync.
    pub max_pang_per_sync: u32,
    /// Most Pang plus bonus a card may report, per hole of the card.
    pub max_pang_per_hole: u32,
    /// Server rates in percent; 100 is SuperSS's neutral rate.
    pub rates: RetailRewardRates,
    /// Server rain rate, the rain weight of each hole's weather lottery (SuperSS `ChuvaRate`,
    /// default 100).
    pub rain_rate: u32,
}

impl Default for RetailRewardConfig {
    fn default() -> Self {
        Self {
            max_pang_per_sync: 4000,
            max_pang_per_hole: 1500,
            rates: RetailRewardRates::default(),
            rain_rate: crate::match_state::SERVER_RAIN_RATE,
        }
    }
}

/// One shot sync's reward figures, as the client sent them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShotPangSample {
    /// Cumulative Pang.
    pub pang: u32,
    /// Cumulative bonus Pang.
    pub bonus_pang: u32,
    /// `ShotSyncData` display flags.
    pub display_state: u32,
}

/// A player's bounded Pang across a card.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PangTally {
    pang: u32,
    bonus_pang: u32,
    clamped: u32,
    holed_any: bool,
    cleared: bool,
}

impl PangTally {
    /// Accepts one sync within `config`'s bounds for a card of `hole_count` holes, and returns
    /// the Pang this sync's bounds removed.
    pub fn report(
        &mut self,
        sample: ShotPangSample,
        config: RetailRewardConfig,
        hole_count: u8,
    ) -> u32 {
        let step = |previous: u32, reported: u32| {
            let accepted =
                reported.clamp(previous, previous.saturating_add(config.max_pang_per_sync));
            (accepted, reported.saturating_sub(accepted))
        };
        let (mut pang, mut removed) = step(self.pang, sample.pang);
        let (mut bonus_pang, bonus_removed) = step(self.bonus_pang, sample.bonus_pang);
        removed = removed.saturating_add(bonus_removed);
        let cap = config
            .max_pang_per_hole
            .saturating_mul(u32::from(hole_count));
        let over = pang.saturating_add(bonus_pang).saturating_sub(cap);
        if over > 0 {
            // Trim the bonus first: it is the figure the client inflates without a shot.
            let from_bonus = over.min(bonus_pang.saturating_sub(self.bonus_pang));
            bonus_pang -= from_bonus;
            let from_pang = (over - from_bonus).min(pang.saturating_sub(self.pang));
            pang -= from_pang;
            removed = removed.saturating_add(from_bonus + from_pang);
        }
        self.pang = pang;
        self.bonus_pang = bonus_pang;
        self.clamped = self.clamped.saturating_add(removed);
        if sample.display_state & SHOT_DISPLAY_HOLED != 0 {
            self.holed_any = true;
        }
        if sample.display_state & SHOT_DISPLAY_CLEAR_BONUS != 0 {
            self.cleared = true;
        }
        removed
    }

    /// Records that the server saw this player hole a hole, whatever the client's display
    /// flags said.
    pub const fn mark_holed(&mut self) {
        self.holed_any = true;
    }

    /// The settlement evidence for a player who reached hole `current_hole` of the card.
    ///
    /// SuperSS pays the sequence of the hole reached, except a first hole never holed counts
    /// as none (`GAME/versus.cpp:352-356`).
    #[must_use]
    pub const fn evidence(self, current_hole: u8) -> RetailRewardEvidence {
        let holes_reached = if current_hole <= 1 && !self.holed_any {
            0
        } else {
            current_hole
        };
        RetailRewardEvidence {
            holes_reached,
            client_pang: self.pang,
            client_bonus_pang: self.bonus_pang,
            cleared: self.cleared,
            pang_clamped: self.clamped,
            team_lost: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(pang: u32, bonus_pang: u32) -> ShotPangSample {
        ShotPangSample {
            pang,
            bonus_pang,
            display_state: 0,
        }
    }

    #[test]
    fn honest_reports_are_kept_as_sent() {
        let mut tally = PangTally::default();
        let config = RetailRewardConfig::default();
        assert_eq!(tally.report(sample(120, 10), config, 3), 0);
        assert_eq!(tally.report(sample(400, 30), config, 3), 0);
        let evidence = tally.evidence(3);
        assert_eq!(
            (evidence.client_pang, evidence.client_bonus_pang),
            (400, 30)
        );
        assert_eq!(evidence.pang_clamped, 0);
    }

    #[test]
    fn a_figure_never_goes_down() {
        let mut tally = PangTally::default();
        let config = RetailRewardConfig::default();
        tally.report(sample(500, 50), config, 3);
        assert_eq!(tally.report(sample(100, 0), config, 3), 0);
        assert_eq!(tally.evidence(3).client_pang, 500);
    }

    #[test]
    fn one_sync_rises_by_at_most_the_configured_step() {
        let mut tally = PangTally::default();
        let config = RetailRewardConfig::default();
        assert_eq!(tally.report(sample(9000, 0), config, 18), 5000);
        let evidence = tally.evidence(18);
        assert_eq!((evidence.client_pang, evidence.pang_clamped), (4000, 5000));
    }

    #[test]
    fn the_card_cap_trims_bonus_before_pang() {
        let mut tally = PangTally::default();
        let config = RetailRewardConfig::default();
        // One hole: 1 500 at most.
        assert_eq!(tally.report(sample(1000, 900), config, 1), 400);
        let evidence = tally.evidence(1);
        assert_eq!(
            (evidence.client_pang, evidence.client_bonus_pang),
            (1000, 500)
        );
    }

    #[test]
    fn an_unholed_first_hole_counts_as_none() {
        let tally = PangTally::default();
        assert_eq!(tally.evidence(1).holes_reached, 0);
        let mut holed = PangTally::default();
        holed.report(
            ShotPangSample {
                display_state: SHOT_DISPLAY_HOLED | SHOT_DISPLAY_CLEAR_BONUS,
                ..sample(0, 0)
            },
            RetailRewardConfig::default(),
            1,
        );
        let evidence = holed.evidence(1);
        assert_eq!(evidence.holes_reached, 1);
        assert!(evidence.cleared);
        assert_eq!(tally.evidence(4).holes_reached, 4);
    }
}
