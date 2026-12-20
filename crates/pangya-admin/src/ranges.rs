//! Gauge ranges in yards: how far each club's full gauge reaches with no power shot, one and
//! two, for a power slot and extra power.
//!
//! Ported from SuperSS-Dev (`Server Lib/Game Server/UTIL/club3d.cpp` `Club3D::getRange`,
//! `UTIL/club_info3d.cpp` for the club table, `UTIL/extra_power.cpp` `ExtraPower::getTotal`,
//! `TYPE/_3d_type.cpp` `getPowerShotFactory`, `TYPE/_3d_type.hpp` `BASE_POWER_CLUB`).
//! Copyright (c) 2021 Acrisio Fragoso Vieira Filho. MIT License; the full permission notice is
//! in `THIRD_PARTY_NOTICES.md` at the repository root.
//!
//! The same math as the shot calculator's engine (`PowerProfile::range`), so the builder and
//! the calculator agree on a loadout's yards.

use serde::Serialize;

/// The power slot a club's nominal range assumes (`BASE_POWER_CLUB`): 15 is a 230 y driver.
const BASE_POWER_SLOT: i64 = 15;

/// Club families `getRange` treats differently: woods gain two yards per power slot past 15.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Wood,
    Iron,
    Wedge,
}

/// `(label, family, nominal yards)` from `ClubInfo3D`'s table, longest first.
const CLUBS: [(&str, Kind, i64); 13] = [
    ("1W", Kind::Wood, 230),
    ("2W", Kind::Wood, 210),
    ("3W", Kind::Wood, 190),
    ("2I", Kind::Iron, 180),
    ("3I", Kind::Iron, 170),
    ("4I", Kind::Iron, 160),
    ("5I", Kind::Iron, 150),
    ("6I", Kind::Iron, 140),
    ("7I", Kind::Iron, 130),
    ("8I", Kind::Iron, 120),
    ("9I", Kind::Iron, 110),
    ("PW", Kind::Wedge, 100),
    ("SW", Kind::Wedge, 80),
];

/// Yards a power shot adds (`getPowerShotFactory`): one 10, two 20.
const ONE_POWER_SHOT: i64 = 10;
const TWO_POWER_SHOT: i64 = 20;

/// One club's full-gauge range.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct ClubRange {
    club: &'static str,
    no_power_shot: i64,
    one_power_shot: i64,
    two_power_shot: i64,
}

/// The full-gauge range of every club.
///
/// `drive` is the extra power every shot gets (rings, mascot, cards: `ExtraPower::m_drive`),
/// `power_shot` what only a power shot adds (`m_power_shot`). A wedge's full gauge is its
/// `BIGGER_OR_EQUAL_58` band, which `getRange` computes like an iron.
pub(crate) fn club_ranges(power_slot: i64, drive: i64, power_shot: i64) -> Vec<ClubRange> {
    let range = |kind: Kind, base: i64, shot: i64| {
        let extra = drive + if shot == 0 { 0 } else { power_shot };
        let slot = if kind == Kind::Wood {
            (power_slot - BASE_POWER_SLOT) * 2
        } else {
            0
        };
        base + extra + shot + slot
    };
    CLUBS
        .iter()
        .map(|&(club, kind, base)| ClubRange {
            club,
            no_power_shot: range(kind, base, 0),
            one_power_shot: range(kind, base, ONE_POWER_SHOT),
            two_power_shot: range(kind, base, TWO_POWER_SHOT),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_base_power_slot_gives_the_nominal_driver() {
        let ranges = club_ranges(15, 0, 0);
        assert_eq!(
            ranges[0],
            ClubRange {
                club: "1W",
                no_power_shot: 230,
                one_power_shot: 240,
                two_power_shot: 250,
            }
        );
        assert_eq!(ranges[12].no_power_shot, 80);
    }

    #[test]
    fn power_slots_lengthen_woods_only_and_extras_every_club() {
        // Slot 31 with 8 yards that only a power shot gets, as the calculator's calibration
        // example: 262 y plain, 280 y with one power shot.
        let ranges = club_ranges(31, 0, 8);
        assert_eq!(
            (ranges[0].no_power_shot, ranges[0].one_power_shot),
            (262, 280)
        );
        assert_eq!(ranges[2].no_power_shot, 190 + 32);
        // 5I: no slot bonus.
        assert_eq!(ranges[6].no_power_shot, 150);
        // Drive yards reach every club, wedges too.
        let ranges = club_ranges(15, 6, 0);
        assert_eq!(ranges[6].no_power_shot, 156);
        assert_eq!(ranges[11].two_power_shot, 126);
    }
}
