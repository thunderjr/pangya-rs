//! Room artifacts (#132).
//!
//! A room's master may put one artifact on the room. SuperSS-Dev reads it from room create
//! (`Game Server/GAME/channel.cpp:1465`) and the `0x000A` artifact setting
//! (`GAME/room.cpp:1514-1515`). When the master's game ends, one unit of the artifact's mana,
//! the item whose catalog id is the artifact's plus one, is taken from the master's inventory
//! (`GAME/game.cpp:1597-1620`).
//!
//! Only artifacts whose effect this server applies can be selected, so a room never charges mana
//! for an effect nobody gets:
//! - the three wind artifacts, through [`crate::match_state::WindRange`]
//!   (`GAME/course.cpp:364-374`);
//! - the rain-rate artifacts, which add points to the card's rain lottery
//!   (`GAME/game.cpp:855-866`, read by `GAME/course.cpp:432-439`);
//! - the experience artifacts, which add points to the server experience rate
//!   (`GAME/game.cpp:837-853`), only where matches settle under `retail-v1`, which is the only
//!   contract with a rate to add to.

use pangya_domain::{AccountId, EconomyOperationId, MatchId};
use sha2::{Digest as _, Sha256};

use crate::match_state::{ARTIFACT_ORCHID_BLOSSOM, ARTIFACT_PENNE_ABACUS, ARTIFACT_TITAN_WINDMILL};

/// Luminescent Coral, +2 experience rate (`GAME/game.cpp:61`).
pub(crate) const ARTIFACT_LUMINESCENT_CORAL: u32 = 0x1A00_01AA;
/// Tropical Tree, +4 (`GAME/game.cpp:62`).
pub(crate) const ARTIFACT_TROPICAL_TREE: u32 = 0x1A00_01AC;
/// Twin Lunar Mirror, +6 (`GAME/game.cpp:63`).
pub(crate) const ARTIFACT_TWIN_LUNAR_MIRROR: u32 = 0x1A00_01AE;
/// Machina Wrench, +8 (`GAME/game.cpp:64`).
pub(crate) const ARTIFACT_MACHINA_WRENCH: u32 = 0x1A00_01B0;
/// Silvia's Manual, +10 (`GAME/game.cpp:65`).
pub(crate) const ARTIFACT_SILVIA_MANUAL: u32 = 0x1A00_01B2;
/// Scroll of Four Gods, +5 rain rate (`GAME/game.cpp:68`).
pub(crate) const ARTIFACT_SCROLL_OF_FOUR_GODS: u32 = 0x1A00_01C0;
/// Zephyr Totem, +10 (`GAME/game.cpp:69`).
pub(crate) const ARTIFACT_ZEPHYR_TOTEM: u32 = 0x1A00_01C2;
/// Dragon Orb, +20 (`GAME/game.cpp:70`).
pub(crate) const ARTIFACT_DRAGON_ORB: u32 = 0x1A00_01F8;

/// Points an artifact adds to the server experience rate (`Game::initArtefact`,
/// `GAME/game.cpp:837-853`).
#[must_use]
pub(crate) const fn experience_points(artifact_id: u32) -> u32 {
    match artifact_id {
        ARTIFACT_LUMINESCENT_CORAL => 2,
        ARTIFACT_TROPICAL_TREE => 4,
        ARTIFACT_TWIN_LUNAR_MIRROR => 6,
        ARTIFACT_MACHINA_WRENCH => 8,
        ARTIFACT_SILVIA_MANUAL => 10,
        _ => 0,
    }
}

/// The server rates with an experience artifact's points added to the experience rate.
#[must_use]
pub(crate) const fn with_experience_points(
    mut rates: pangya_domain::RetailRewardRates,
    artifact_id: u32,
) -> pangya_domain::RetailRewardRates {
    rates.experience_percent = rates
        .experience_percent
        .saturating_add(experience_points(artifact_id));
    rates
}

/// Points an artifact adds to the rain rate (`GAME/game.cpp:855-866`).
#[must_use]
pub(crate) const fn rain_points(artifact_id: u32) -> u32 {
    match artifact_id {
        ARTIFACT_SCROLL_OF_FOUR_GODS => 5,
        ARTIFACT_ZEPHYR_TOTEM => 10,
        ARTIFACT_DRAGON_ORB => 20,
        _ => 0,
    }
}

/// Whether a room may carry `artifact_id`: an artifact whose effect this server applies.
/// Experience artifacts count only when matches settle under `retail-v1` (`rewards`).
#[must_use]
pub(crate) const fn is_supported(artifact_id: u32, rewards: bool) -> bool {
    matches!(
        artifact_id,
        ARTIFACT_ORCHID_BLOSSOM | ARTIFACT_PENNE_ABACUS | ARTIFACT_TITAN_WINDMILL
    ) || rain_points(artifact_id) > 0
        || (rewards && experience_points(artifact_id) > 0)
}

/// The mana item an artifact's game consumes: the artifact's own catalog id plus one
/// (SuperSS-Dev `GAME/game.cpp:1603`, `findWarehouseItemByTypeid(m_ri.artefato + 1)`).
#[must_use]
pub(crate) const fn mana_of(artifact_id: u32) -> u32 {
    artifact_id.wrapping_add(1)
}

/// The master's artifact mana owed for one match, charged once its game ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ArtifactCharge {
    /// The room master who selected the artifact.
    pub(crate) account_id: AccountId,
    /// The match the artifact was played in.
    pub(crate) match_id: MatchId,
    /// The artifact.
    pub(crate) artifact_id: u32,
}

impl ArtifactCharge {
    /// One stable key per master and match, so a repeated end-of-game report never charges
    /// twice.
    #[must_use]
    pub(crate) fn operation_id(self) -> EconomyOperationId {
        let mut hasher = Sha256::new();
        hasher.update(b"retail-artifact-mana");
        hasher.update(self.match_id.get().as_bytes());
        hasher.update(self.account_id.get().to_le_bytes());
        hasher.update(self.artifact_id.to_le_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0_u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn charge(match_id: u128, artifact_id: u32) -> ArtifactCharge {
        ArtifactCharge {
            account_id: AccountId::new(7).unwrap_or_else(|_| unreachable!()),
            match_id: MatchId::new(uuid::Uuid::from_u128(match_id)),
            artifact_id,
        }
    }

    #[test]
    fn wind_and_rain_artifacts_are_supported() {
        for id in [
            ARTIFACT_ORCHID_BLOSSOM,
            ARTIFACT_PENNE_ABACUS,
            ARTIFACT_TITAN_WINDMILL,
            ARTIFACT_SCROLL_OF_FOUR_GODS,
            ARTIFACT_ZEPHYR_TOTEM,
            ARTIFACT_DRAGON_ORB,
        ] {
            assert!(is_supported(id, false), "{id:#x}");
        }
    }

    /// An experience artifact needs a contract with a rate to add to.
    #[test]
    fn experience_artifacts_need_retail_rewards() {
        assert!(is_supported(ARTIFACT_SILVIA_MANUAL, true));
        assert!(!is_supported(ARTIFACT_SILVIA_MANUAL, false));
    }

    /// Frozen Flame (`GAME/game.cpp:73`) and the last-hole Pang artifacts have no effect here,
    /// so selecting them would only cost mana.
    #[test]
    fn artifacts_without_an_applied_effect_are_refused() {
        assert!(!is_supported(0x1A00_01FA, true));
        assert!(!is_supported(0x1A00_01B4, true));
        assert!(!is_supported(0, true));
    }

    /// Silvia's Manual raises a 100% server rate to 110%, so ten holes of Practice pay eleven
    /// experience instead of ten.
    #[test]
    fn an_experience_artifact_raises_the_server_rate() {
        let rates = with_experience_points(
            pangya_domain::RetailRewardRates::default(),
            ARTIFACT_SILVIA_MANUAL,
        );
        assert_eq!(rates.experience_percent, 110);
        assert_eq!(rates.pang_percent, 100);
        let reward = pangya_domain::retail_reward_v1(pangya_domain::RetailRewardInput {
            mode: pangya_domain::RetailRewardMode::Practice { hole_repeat: false },
            course: pangya_domain::RetailCourseReward::plain(0),
            hole_count: 18,
            players: 1,
            place: 0,
            holes_reached: 10,
            level: 1,
            client_pang: 0,
            client_bonus_pang: 0,
            cleared: false,
            shuffle: false,
            rates,
        });
        assert_eq!(reward.experience, 11);
    }

    #[test]
    fn rate_points_match_the_reference() {
        let experience: Vec<u32> = [
            ARTIFACT_LUMINESCENT_CORAL,
            ARTIFACT_TROPICAL_TREE,
            ARTIFACT_TWIN_LUNAR_MIRROR,
            ARTIFACT_MACHINA_WRENCH,
            ARTIFACT_SILVIA_MANUAL,
        ]
        .map(experience_points)
        .to_vec();
        assert_eq!(experience, [2, 4, 6, 8, 10]);
        let rain = [
            ARTIFACT_SCROLL_OF_FOUR_GODS,
            ARTIFACT_ZEPHYR_TOTEM,
            ARTIFACT_DRAGON_ORB,
        ]
        .map(rain_points);
        assert_eq!(rain, [5, 10, 20]);
        assert_eq!(experience_points(ARTIFACT_DRAGON_ORB), 0);
    }

    #[test]
    fn mana_is_the_next_catalog_id() {
        assert_eq!(mana_of(ARTIFACT_PENNE_ABACUS), 0x1A00_01A7);
    }

    #[test]
    fn charge_key_is_stable_per_match() {
        assert_eq!(
            charge(1, ARTIFACT_PENNE_ABACUS).operation_id(),
            charge(1, ARTIFACT_PENNE_ABACUS).operation_id()
        );
        assert_ne!(
            charge(1, ARTIFACT_PENNE_ABACUS).operation_id(),
            charge(2, ARTIFACT_PENNE_ABACUS).operation_id()
        );
    }
}
