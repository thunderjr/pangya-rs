//! Player level ("rank") derived from accumulated experience.
//!
//! The U.S. 851 client archive ships no player level table (`LevelUpPrizeItem.iff` lists the
//! level-up prizes, not the thresholds), so the thresholds are the reference servers' own:
//! SuperSS-Dev `PlayerInfo::ExpByLevel` (`Server Lib/Game Server/TYPE/player_info.h:36-49`) and
//! K4T `EXPSystem.EXPList` (`Src/Py_Game/Py_Game/Functions/EXP/EXPCoreSystem.cs:15`) list the
//! same 70 steps. Level `n` needs `PLAYER_LEVEL_EXPERIENCE[n]` more experience to reach `n + 1`;
//! level 70 (Infinite Legend A) is the last.
//!
//! Both references keep the level and the experience *within* it, subtracting each step as it
//! is passed (`player_info.cpp:2093-2118`, `EXPCoreSystem.cs:36-55`). This server keeps the
//! lifetime total instead (the progression ledger's balances are totals), and derives the same
//! pair from it with [`PlayerLevel::from_total_experience`].

/// Highest player level: Infinite Legend A (`0x46`, PacketDoc `common/id_bank.ksy:190`).
pub const MAX_PLAYER_LEVEL: u8 = 70;

/// Experience each level needs to reach the next, indexed by the current level.
pub const PLAYER_LEVEL_EXPERIENCE: [u32; MAX_PLAYER_LEVEL as usize] = [
    30, 40, 50, 60, 70, 140, // Rookie
    105, 125, 145, 165, 330, // Beginner
    248, 278, 308, 338, 675, // Junior
    506, 546, 586, 626, 1253, // Senior
    1002, 1052, 1102, 1152, 2304, // Amateur
    1843, 1903, 1963, 2023, 4046, // Semi-pro
    3237, 3307, 3377, 3447, 6894, // Pro
    5515, 5595, 5675, 5755, 11511, // National pro
    8058, 8148, 8238, 8328, 16655, // World pro
    8328, 8428, 8528, 8628, 17255, // Master
    9490, 9690, 9890, 10090, 20181, // Top master
    20181, 20481, 20781, 21081, 42161, // World master
    37945, 68301, 122942, 221296, 442592, // Legend
    663887, 995831, 1493747, 2240620, // Infinite legend, up to the last level
];

/// Rank names by level, as PacketDoc names the wire's rank byte (`common/id_bank.ksy:119-190`).
const RANK_NAMES: [&str; MAX_PLAYER_LEVEL as usize + 1] = [
    "Rookie F",
    "Rookie E",
    "Rookie D",
    "Rookie C",
    "Rookie B",
    "Rookie A",
    "Beginner E",
    "Beginner D",
    "Beginner C",
    "Beginner B",
    "Beginner A",
    "Junior E",
    "Junior D",
    "Junior C",
    "Junior B",
    "Junior A",
    "Senior E",
    "Senior D",
    "Senior C",
    "Senior B",
    "Senior A",
    "Amateur E",
    "Amateur D",
    "Amateur C",
    "Amateur B",
    "Amateur A",
    "Semi-Pro E",
    "Semi-Pro D",
    "Semi-Pro C",
    "Semi-Pro B",
    "Semi-Pro A",
    "Pro E",
    "Pro D",
    "Pro C",
    "Pro B",
    "Pro A",
    "National Pro E",
    "National Pro D",
    "National Pro C",
    "National Pro B",
    "National Pro A",
    "World Pro E",
    "World Pro D",
    "World Pro C",
    "World Pro B",
    "World Pro A",
    "Master E",
    "Master D",
    "Master C",
    "Master B",
    "Master A",
    "Top Master E",
    "Top Master D",
    "Top Master C",
    "Top Master B",
    "Top Master A",
    "World Master E",
    "World Master D",
    "World Master C",
    "World Master B",
    "World Master A",
    "Legend E",
    "Legend D",
    "Legend C",
    "Legend B",
    "Legend A",
    "Infinite Legend E",
    "Infinite Legend D",
    "Infinite Legend C",
    "Infinite Legend B",
    "Infinite Legend A",
];

/// A player's level and the experience gathered towards the next one.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct PlayerLevel {
    /// Level, `0` (Rookie F) through [`MAX_PLAYER_LEVEL`]; also the wire's rank byte.
    pub level: u8,
    /// Experience past the start of this level, which is what the client's experience bar and
    /// the statistics record's experience field show (SuperSS-Dev `UserInfo::exp`).
    pub experience: u32,
}

impl PlayerLevel {
    /// Derives the level a lifetime experience total reaches.
    #[must_use]
    pub fn from_total_experience(total: u64) -> Self {
        let mut remaining = total;
        let mut level = 0_u8;
        for need in PLAYER_LEVEL_EXPERIENCE {
            let need = u64::from(need);
            if remaining < need {
                break;
            }
            remaining -= need;
            level += 1;
        }
        Self {
            level,
            experience: u32::try_from(remaining).unwrap_or(u32::MAX),
        }
    }

    /// The rank this level shows as, for example `"Beginner E"`.
    #[must_use]
    pub fn rank_name(self) -> &'static str {
        RANK_NAMES
            .get(usize::from(self.level))
            .copied()
            .unwrap_or("Infinite Legend A")
    }

    /// Levels gained moving from `self` to `after`, zero when none were.
    #[must_use]
    pub fn levels_gained(self, after: Self) -> u8 {
        after.level.saturating_sub(self.level)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_match_the_references_and_cap_at_seventy() {
        assert_eq!(
            PlayerLevel::from_total_experience(0),
            PlayerLevel::default()
        );
        assert_eq!(
            PlayerLevel::from_total_experience(29),
            PlayerLevel {
                level: 0,
                experience: 29
            }
        );
        assert_eq!(
            PlayerLevel::from_total_experience(30),
            PlayerLevel {
                level: 1,
                experience: 0
            }
        );
        // Rookie F..A take 30+40+50+60+70+140 = 390 to leave: Beginner E.
        let beginner = PlayerLevel::from_total_experience(390 + 5);
        assert_eq!(
            beginner,
            PlayerLevel {
                level: 6,
                experience: 5
            }
        );
        assert_eq!(beginner.rank_name(), "Beginner E");
        let total: u64 = PLAYER_LEVEL_EXPERIENCE
            .iter()
            .map(|&need| u64::from(need))
            .sum();
        let top = PlayerLevel::from_total_experience(total);
        assert_eq!(top.level, MAX_PLAYER_LEVEL);
        assert_eq!(top.rank_name(), "Infinite Legend A");
        assert_eq!(
            PlayerLevel::from_total_experience(u64::MAX).level,
            MAX_PLAYER_LEVEL
        );
        assert_eq!(
            PlayerLevel::from_total_experience(total - 1).level,
            MAX_PLAYER_LEVEL - 1
        );
    }

    #[test]
    fn gaining_counts_every_level_passed() {
        let before = PlayerLevel::from_total_experience(25);
        let after = PlayerLevel::from_total_experience(25 + 80);
        assert_eq!(before.levels_gained(after), 2);
        assert_eq!(after.levels_gained(before), 0);
    }
}
