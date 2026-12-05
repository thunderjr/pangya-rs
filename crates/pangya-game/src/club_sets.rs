//! Club set stat upgrades (issue #18, client `0x004B`).
//!
//! SuperSS-Dev `channel::requestClubSetStatsUpdate` (`Game Server/GAME/channel.cpp:8406-8505`):
//! an upgrade may lift a stat to `slot[stat] - c[stat] + workshop.c[stat]` levels and costs the
//! `Enchant.iff` row `(ENCHANT << 26 | stat << 20) + level`; a downgrade is free. Every refusal is
//! `0x00A5 {0}`, never a disconnect.

use super::*;
use pangya_domain::{ClubStatChange, ClubStatOutcome, InventoryItemId};

/// Derives the exactly-once key of one `0x004B` frame on one transport.
pub(crate) fn club_stat_operation_id(
    account_id: AccountId,
    scope: uuid::Uuid,
    sequence: u64,
    request: &RetailClubStatRequest,
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-club-stat");
    hasher.update(scope.as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(sequence.to_le_bytes());
    hasher.update([request.option, request.stat]);
    hasher.update(request.item_id.to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

impl<R> GameService<R>
where
    R: HandoverRepository + PlayerRepository + MatchRepository + EconomyRepository + 'static,
{
    /// Handles `0x004B`.
    pub(crate) async fn handle_retail_club_stat(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        payload: &[u8],
        scope: uuid::Uuid,
        sequence: u64,
    ) -> Result<(), GameRuntimeError> {
        let refused = RetailClubStatResult::Refused;
        let Ok(request) = decode_packet_payload::<RetailClubStatRequest>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        ) else {
            return self.send(framed, &refused).await;
        };
        let upgrade = match request.option {
            1 => true,
            3 => false,
            // The reference ignores the past-season character options without replying.
            0 | 2 => return Ok(()),
            _ => return self.send(framed, &refused).await,
        };
        let Some(change) = self
            .club_stat_change(account_id, &request, upgrade, scope, sequence)
            .await
        else {
            tracing::debug!(
                stat = request.stat,
                item_id = request.item_id,
                "club stat change refused"
            );
            return self.send(framed, &refused).await;
        };
        match self.repository.change_club_stat(change).await {
            Ok(ClubStatOutcome::Changed {
                pang_cost,
                pang_balance,
                ..
            }) => {
                self.send(
                    framed,
                    &RetailClubStatResult::Changed {
                        upgrade,
                        stat: request.stat,
                        item_id: request.item_id,
                        pang_cost,
                    },
                )
                .await?;
                // The lobby header reads the balance from here, not from `0x00A5`.
                self.send(framed, &RetailPangBalance { pang: pang_balance })
                    .await
            }
            Ok(ClubStatOutcome::Refused) => self.send(framed, &refused).await,
            Err(error) => {
                tracing::warn!(?error, "club stat change could not be saved");
                self.send(framed, &refused).await
            }
        }
    }

    /// Validates a request against the catalog and the set's current level.
    async fn club_stat_change(
        &self,
        account_id: AccountId,
        request: &RetailClubStatRequest,
        upgrade: bool,
        scope: uuid::Uuid,
        sequence: u64,
    ) -> Option<ClubStatChange> {
        let stat = CharacterStat::from_wire(u32::from(request.stat))?;
        let inventory_id = InventoryItemId::new(i64::from(request.item_id)).ok()?;
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .ok()?;
        let item = snapshot
            .inventory
            .iter()
            .find(|item| item.id == inventory_id)?;
        let club = self.catalog.club_set(item.item_type_id)?;
        let progress = self
            .repository
            .load_club_sets(account_id)
            .await
            .ok()?
            .into_iter()
            .find(|progress| progress.inventory_id == inventory_id.get())
            .unwrap_or_default();
        let index = stat.index();
        let level = progress.stats[index];
        let pang_cost = if upgrade {
            let ceiling =
                i32::from(club.upgrade_room(index)) + i32::from(progress.workshop.stats[index]);
            if i32::from(level) + 1 > ceiling {
                return None;
            }
            self.catalog.enchant_pang_cost(stat, level)?
        } else {
            if level == 0 {
                return None;
            }
            0
        };
        Some(ClubStatChange {
            account_id,
            operation_id: club_stat_operation_id(account_id, scope, sequence, request),
            inventory_id,
            stat,
            upgrade,
            expected_level: level,
            pang_cost,
        })
    }
}
