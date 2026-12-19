//! Room artifacts (#132).
//!
//! A room's master may put one artifact on the room. SuperSS-Dev reads it from room create
//! (`Game Server/GAME/channel.cpp:1465`) and the `0x000A` artifact setting
//! (`GAME/room.cpp:1514-1515`). When the master's game ends, one unit of the artifact's mana,
//! the item whose catalog id is the artifact's plus one, is taken from the master's inventory
//! (`GAME/game.cpp:1597-1620`).
//!
//! Only artifacts whose effect this server applies can be selected, so a room never charges mana
//! for an effect nobody gets. Today those are the three wind artifacts, applied through
//! [`crate::match_state::WindRange`] (`GAME/course.cpp:364-374`). The EXP and rain-rate
//! artifacts (`GAME/game.cpp:835-866`) wait on #136.

use pangya_domain::{AccountId, EconomyOperationId, MatchId};
use sha2::{Digest as _, Sha256};

use crate::match_state::{ARTIFACT_ORCHID_BLOSSOM, ARTIFACT_PENNE_ABACUS, ARTIFACT_TITAN_WINDMILL};

/// Whether a room may carry `artifact_id`: an artifact whose effect this server applies.
#[must_use]
pub(crate) const fn is_supported(artifact_id: u32) -> bool {
    matches!(
        artifact_id,
        ARTIFACT_ORCHID_BLOSSOM | ARTIFACT_PENNE_ABACUS | ARTIFACT_TITAN_WINDMILL
    )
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
    fn wind_artifacts_are_supported() {
        assert!(is_supported(ARTIFACT_ORCHID_BLOSSOM));
        assert!(is_supported(ARTIFACT_PENNE_ABACUS));
        assert!(is_supported(ARTIFACT_TITAN_WINDMILL));
    }

    /// Luminescent Coral (EXP, `GAME/game.cpp:61`) and Dragon Orb (rain, `:70`) have no effect
    /// here yet, so selecting them would only cost mana.
    #[test]
    fn artifacts_without_an_applied_effect_are_refused() {
        assert!(!is_supported(0x1A00_01AA));
        assert!(!is_supported(0x1A00_01F8));
        assert!(!is_supported(0));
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
