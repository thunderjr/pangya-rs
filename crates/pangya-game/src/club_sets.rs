//! Club set stat upgrades (issue #18, client `0x004B`).
//!
//! SuperSS-Dev `channel::requestClubSetStatsUpdate` (`Game Server/GAME/channel.cpp:8406-8505`):
//! an upgrade may lift a stat to `slot[stat] - c[stat] + workshop.c[stat]` levels and costs the
//! `Enchant.iff` row `(ENCHANT << 26 | stat << 20) + level`; a downgrade is free. Every refusal is
//! `0x00A5 {0}`, never a disconnect.

use super::*;
use pangya_data::ClubSetDefinition;
use pangya_domain::{
    CHARACTER_STAT_COUNT, ClubMasteryGrant, ClubSetProgress, ClubSetTransformAnswer,
    ClubSetTransformOutcome, ClubSetWorkshop, ClubStatChange, ClubStatOutcome, ClubWorkshopLevelUp,
    ClubWorkshopLevelUpOutcome, ClubWorkshopRankUp, ClubWorkshopRankUpOutcome, ClubWorkshopSettle,
    ClubWorkshopSettleOutcome, ClubWorkshopTool, ClubWorkshopToolOutcome, ClubWorkshopToolUse,
    InventoryItemId, InventoryQuantityChange,
};
use pangya_protocol::{
    RetailClubItemEntry, RetailClubItemsUpdate, RetailClubSetResetResult, RetailClubWorkshopStatus,
    RetailMasteryTransferResult, RetailRecoveryResult, RetailWorkshopItemUse,
    RetailWorkshopLevelDrawn, RetailWorkshopLevelKept, RetailWorkshopLevelUndone,
    RetailWorkshopLevelUp, RetailWorkshopRankUp, RetailWorkshopRanked, RetailWorkshopTransfer,
    RetailWorkshopTransformDeclined, RetailWorkshopTransformOffer, RetailWorkshopTransformed,
    rank_refusal, tool_refusal, workshop_refusal,
};
use rand::RngCore;

/// Achievement counter a kept workshop level-up advances (`channel.cpp:10322`).
const WORKSHOP_LEVEL_UP_COUNTER: u32 = 0x6C40_00A2;
/// Achievement counter a rank-up advances (`channel.cpp:10709`, `:10889`).
const WORKSHOP_RANK_UP_COUNTER: u32 = 0x6C40_00A3;
/// Achievement counter a transform advances (`channel.cpp:10838`).
const WORKSHOP_TRANSFORM_COUNTER: u32 = 0x6C40_00A4;
/// Achievement counter a rank S rank-up advances as well (`channel.cpp:10706-10707`).
const WORKSHOP_RANK_S_COUNTER: u32 = 0x6C40_00A7;
/// Achievement counter a mastery transfer advances (`channel.cpp:9895`).
const WORKSHOP_TRANSFER_COUNTER: u32 = 0x6C40_00A5;
/// Achievement counter a recovery advances (`channel.cpp:10032`).
const WORKSHOP_RECOVERY_COUNTER: u32 = 0x6C40_00A6;
/// Abbot Coating Spray, the recovery item (K4T `Functions/ClubCoreSystem.cs:332`; the real
/// `Item.iff` names it).
const ABBOT_COATING_SPRAY: u32 = 0x1A00_0210;
/// UCIM Chip, the mastery transfer item (K4T `ClubCoreSystem.cs:466`).
const UCIM_CHIP: u32 = 0x1A00_0211;
/// Titan Cleansing Powder (Soft): a reset without refunds (`channel.cpp:10928`).
const TITAN_POWDER_SOFT: u32 = 0x1A00_0247;
/// Titan Cleansing Powder (Hard): a reset refunding half the mastery and pang spent
/// (`channel.cpp:10928`, `:10966-10996`).
const TITAN_POWDER_HARD: u32 = 0x1A00_024B;

/// Rank S, the last.
const RANK_S: u32 = 5;
/// Client `0x016B`: recover a set's spent recovery points.
pub(crate) const RETAIL_WORKSHOP_RECOVER: u16 = 0x016B;
/// Client `0x016C`: move mastery between two sets.
pub(crate) const RETAIL_WORKSHOP_TRANSFER: u16 = 0x016C;
/// Client `0x016D`: reset a set.
pub(crate) const RETAIL_WORKSHOP_RESET: u16 = 0x016D;
/// The special sets a rank-up may transform a set into, each drawn with weight 250 against
/// 10,500 for none (`channel.cpp:10644-10650`).
const TRANSFORM_DRAWS: [(u32, u32); 4] = [
    (250, 0x1000_005D),
    (250, 0x1000_005E),
    (250, 0x1000_005F),
    (750 * 14, 0),
];

/// The stat a rank-up raises for its card count: none raises accuracy, then curve, power, spin
/// and control (`channel.cpp:10534`).
const fn rank_up_stat(cards: u16) -> Option<usize> {
    match cards {
        0 => Some(2),
        1 => Some(4),
        2 => Some(0),
        3 => Some(3),
        4 => Some(1),
        _ => None,
    }
}

/// The workshop level within a rank: points past 30, modulo five (`ClubsetWorkshop::calcLevel`,
/// `TYPE/pangya_game_st.h:1260-1267`); `-1` outside 30 to 59 points.
fn workshop_level(slots: [u16; CHARACTER_STAT_COUNT], points: [i16; CHARACTER_STAT_COUNT]) -> i32 {
    let total: i32 = slots
        .iter()
        .zip(points)
        .map(|(slot, point)| i32::from(*slot) + i32::from(point))
        .sum();
    if (30..60).contains(&total) {
        (total - 30) % 5
    } else {
        -1
    }
}

/// Picks from `(weight, value)` pairs with one ticket.
fn weighted<T: Copy>(choices: &[(u32, T)], rng: &mut impl RngCore) -> Option<T> {
    let total: u32 = choices.iter().map(|(weight, _)| weight).sum();
    if total == 0 {
        return None;
    }
    let mut ticket = rng.next_u32() % total;
    choices.iter().find_map(|(weight, value)| {
        if ticket < *weight {
            Some(*value)
        } else {
            ticket -= weight;
            None
        }
    })
}

/// The workshop rank of a set whose base slots and workshop points add up as given: one rank per
/// five points from 30, none from 60 (SuperSS-Dev `ClubsetWorkshop::calcRank`,
/// `TYPE/pangya_game_st.h:1252-1259`).
fn workshop_rank(
    slots: [u16; CHARACTER_STAT_COUNT],
    points: [i16; CHARACTER_STAT_COUNT],
) -> Option<u32> {
    let total: i32 = slots
        .iter()
        .zip(points)
        .map(|(slot, point)| i32::from(*slot) + i32::from(point))
        .sum();
    (30..60)
        .contains(&total)
        .then(|| u32::try_from((total - 30) / 5).ok())
        .flatten()
}

/// The stat cards of a given count favour, and by how much (`channel.cpp:10125-10130`).
const fn card_bias(quantity: u16) -> (usize, u32) {
    let stat = match quantity {
        2 => 4,
        3 => 0,
        4 => 3,
        5 => 1,
        _ => 2,
    };
    (stat, quantity as u32 * 200)
}

/// Draws the stat a workshop level-up raises: every stat still under its rank ceiling, weighted
/// by `ClubSetWorkShopLevelUpProb.iff` plus the card bias (`channel.cpp:10171-10184`). `None`
/// when no stat has room; SuperSS-Dev would then raise power regardless, which this refuses.
fn draw_workshop_stat(
    club: &ClubSetDefinition,
    points: [i16; CHARACTER_STAT_COUNT],
    limit: [u16; CHARACTER_STAT_COUNT],
    weights: [u32; CHARACTER_STAT_COUNT],
    bias: Option<(usize, u32)>,
    rng: &mut impl RngCore,
) -> Option<CharacterStat> {
    let mut pool = [0_u32; CHARACTER_STAT_COUNT];
    for (stat, weight) in pool.iter_mut().enumerate() {
        let reached = i32::from(club.slots[stat]) + i32::from(points[stat]);
        if i32::from(limit[stat]) > reached {
            *weight = weights[stat]
                + bias
                    .filter(|(favoured, _)| *favoured == stat)
                    .map_or(0, |(_, extra)| extra);
        }
    }
    let total: u32 = pool.iter().sum();
    if total == 0 {
        return None;
    }
    let mut ticket = rng.next_u32() % total;
    let index = pool.iter().position(|weight| {
        if ticket < *weight {
            true
        } else {
            ticket -= weight;
            false
        }
    })?;
    CharacterStat::ALL.get(index).copied()
}

fn workshop_status(
    now: u32,
    type_id: u32,
    club_id: u32,
    workshop: &ClubSetWorkshop,
) -> RetailClubWorkshopStatus {
    RetailClubWorkshopStatus {
        status_date_unix_time: now,
        type_id,
        club_id,
        stats: workshop
            .stats
            .map(|point| u16::try_from(point).unwrap_or(0)),
        mastery: u32::try_from(workshop.mastery).unwrap_or(0),
        level: u8::try_from(workshop.level).unwrap_or(0),
        rank: workshop.rank.cast_unsigned(),
        recovery: u32::try_from(workshop.recovery).unwrap_or(0),
    }
}

/// The level-up a connection drew and has not yet kept or undone. SuperSS-Dev keeps the same
/// pair on the session (`player_info::cwlul`), so a reconnect forgets it and the point stays.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PendingWorkshopLevelUp {
    operation_id: EconomyOperationId,
    club_id: InventoryItemId,
}

/// The transform a connection's last rank-up offered and the player has not yet answered
/// (SuperSS-Dev `player_info::cwtc`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PendingTransform {
    operation_id: EconomyOperationId,
}

/// Derives the exactly-once key of one workshop tool frame (`0x016B`-`0x016D`) on one
/// transport.
pub(crate) fn workshop_tool_operation_id(
    account_id: AccountId,
    scope: uuid::Uuid,
    sequence: u64,
    opcode: u16,
    payload: &[u8],
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-club-workshop-tool");
    hasher.update(scope.as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(sequence.to_le_bytes());
    hasher.update(opcode.to_le_bytes());
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

fn stats_entry(
    type_id: u32,
    club_id: u32,
    stats: [u8; CHARACTER_STAT_COUNT],
) -> RetailClubItemEntry {
    RetailClubItemEntry::Stats {
        type_id,
        id: club_id,
        stats: stats.map(u16::from),
    }
}

/// Derives the exactly-once key of one `0x0167` frame on one transport.
pub(crate) fn workshop_rank_up_operation_id(
    account_id: AccountId,
    scope: uuid::Uuid,
    sequence: u64,
    request: &RetailWorkshopRankUp,
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-club-workshop-rank-up");
    hasher.update(scope.as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(sequence.to_le_bytes());
    hasher.update(request.card_type_id.to_le_bytes());
    hasher.update(request.quantity.to_le_bytes());
    hasher.update(request.club_id.to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

fn spent_entry(consumed: &InventoryQuantityChange) -> RetailClubItemEntry {
    RetailClubItemEntry::Item {
        type_id: consumed.type_id,
        id: u32::try_from(consumed.inventory_id.get()).unwrap_or(0),
        before: consumed.before,
        after: consumed.after,
    }
}

/// Derives the exactly-once key of one `0x0164` frame on one transport.
pub(crate) fn workshop_level_up_operation_id(
    account_id: AccountId,
    scope: uuid::Uuid,
    sequence: u64,
    request: &RetailWorkshopLevelUp,
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-club-workshop-level-up");
    hasher.update(scope.as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(sequence.to_le_bytes());
    hasher.update(request.item_type_id.to_le_bytes());
    hasher.update(request.quantity.to_le_bytes());
    hasher.update(request.club_id.to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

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

    /// Handles `0x0164`: spends the item or cards, draws a stat and raises it by one workshop
    /// point, which waits for `0x0165` or `0x0166` (SuperSS-Dev `channel.cpp:10043-10247`).
    pub(crate) async fn handle_retail_workshop_level_up(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        payload: &[u8],
        scope: uuid::Uuid,
        sequence: u64,
        pending: &mut Option<PendingWorkshopLevelUp>,
    ) -> Result<(), GameRuntimeError> {
        let refused = RetailWorkshopLevelDrawn::Refused(workshop_refusal::LEVEL_UP);
        let Ok(request) = decode_packet_payload::<RetailWorkshopLevelUp>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        ) else {
            return self.send(framed, &refused).await;
        };
        let operation_id = workshop_level_up_operation_id(account_id, scope, sequence, &request);
        let Some(level_up) = self
            .workshop_level_up(account_id, &request, operation_id)
            .await
        else {
            tracing::debug!(club_id = request.club_id, "workshop level-up refused");
            return self.send(framed, &refused).await;
        };
        match self.repository.level_up_club_workshop(level_up).await {
            Ok(ClubWorkshopLevelUpOutcome::Drawn { consumed, .. }) => {
                *pending = Some(PendingWorkshopLevelUp {
                    operation_id,
                    club_id: level_up.club_id,
                });
                self.send(
                    framed,
                    &RetailCardItemsUpdate {
                        unix_time: unix_seconds(self.clock.now()),
                        items: vec![RetailCardItemChange {
                            item_type_id: consumed.type_id,
                            inventory_id: u32::try_from(consumed.inventory_id.get()).unwrap_or(0),
                            quantity_before: consumed.before,
                            quantity_after: consumed.after,
                        }],
                    },
                )
                .await?;
                let stat = u32::try_from(level_up.stat.index()).unwrap_or(0);
                self.send(framed, &RetailWorkshopLevelDrawn::Drawn { stat })
                    .await
            }
            Ok(ClubWorkshopLevelUpOutcome::Refused) => self.send(framed, &refused).await,
            Err(error) => {
                tracing::warn!(?error, "workshop level-up could not be saved");
                self.send(framed, &refused).await
            }
        }
    }

    /// Validates a level-up against the catalog and draws its stat.
    async fn workshop_level_up(
        &self,
        account_id: AccountId,
        request: &RetailWorkshopLevelUp,
        operation_id: EconomyOperationId,
    ) -> Option<ClubWorkshopLevelUp> {
        let club_id = InventoryItemId::new(i64::from(request.club_id)).ok()?;
        if request.quantity == 0 {
            return None;
        }
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .ok()?;
        let item = snapshot.inventory.iter().find(|item| item.id == club_id)?;
        let club = self.catalog.club_set(item.item_type_id)?;
        let workshop_type = u32::try_from(club.workshop_type).ok()?;
        let points = self
            .repository
            .load_club_sets(account_id)
            .await
            .ok()?
            .into_iter()
            .find(|progress| progress.inventory_id == club_id.get())
            .unwrap_or_default()
            .workshop
            .stats;
        let rank = workshop_rank(club.slots, points)?;
        let limit = self
            .catalog
            .club_workshop_level_limit(workshop_type, rank)?;
        let weights = self.catalog.club_workshop_level_weights(workshop_type)?;
        let consumed = ItemTypeId::new(request.item_type_id);
        let bias = self
            .catalog
            .card(consumed)
            .map(|_| card_bias(request.quantity));
        let stat = draw_workshop_stat(&club, points, limit, weights, bias, &mut OsRng)?;
        Some(ClubWorkshopLevelUp {
            account_id,
            operation_id,
            club_id,
            consumed_type_id: request.item_type_id,
            quantity: request.quantity,
            stat,
            expected_stats: points,
        })
    }

    /// Handles `0x0165` (`keep`) and `0x0166`: keeps the drawn point, or gives it back for one of
    /// the set's recovery points (SuperSS-Dev `channel.cpp:10249-10443`).
    pub(crate) async fn handle_retail_workshop_settle(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        keep: bool,
        pending: &mut Option<PendingWorkshopLevelUp>,
    ) -> Result<(), GameRuntimeError> {
        let outcome = match *pending {
            Some(level_up) => self.settle_workshop(account_id, level_up, keep).await,
            None => None,
        };
        let Some((club_id, type_id, stat, workshop, first)) = outcome else {
            return if keep {
                self.send(
                    framed,
                    &RetailWorkshopLevelKept::Refused(workshop_refusal::CONFIRM),
                )
                .await
            } else {
                self.send(
                    framed,
                    &RetailWorkshopLevelUndone::Refused(workshop_refusal::CANCEL),
                )
                .await
            };
        };
        *pending = None;
        let wire_club = u32::try_from(club_id.get()).unwrap_or(0);
        self.send(
            framed,
            &workshop_status(
                unix_seconds(self.clock.now()),
                type_id,
                wire_club,
                &workshop,
            ),
        )
        .await?;
        if keep {
            let stat = u32::try_from(stat.index()).unwrap_or(0);
            self.send(
                framed,
                &RetailWorkshopLevelKept::Kept {
                    stat,
                    club_id: wire_club,
                },
            )
            .await?;
            if first {
                self.advance_achievements(
                    framed,
                    account_id,
                    BTreeMap::from([(WORKSHOP_LEVEL_UP_COUNTER, 1)]),
                )
                .await?;
            }
            Ok(())
        } else {
            self.send(
                framed,
                &RetailWorkshopLevelUndone::Undone { club_id: wire_club },
            )
            .await
        }
    }

    async fn settle_workshop(
        &self,
        account_id: AccountId,
        pending: PendingWorkshopLevelUp,
        keep: bool,
    ) -> Option<(InventoryItemId, u32, CharacterStat, ClubSetWorkshop, bool)> {
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .ok()?;
        let type_id = snapshot
            .inventory
            .iter()
            .find(|item| item.id == pending.club_id)?
            .item_type_id;
        let recovery_limit = self.catalog.club_set(type_id)?.recovery_points;
        match self
            .repository
            .settle_club_workshop(ClubWorkshopSettle {
                account_id,
                level_up: pending.operation_id,
                keep,
                recovery_limit,
            })
            .await
        {
            Ok(ClubWorkshopSettleOutcome::Settled {
                club_id,
                stat,
                workshop,
                first,
            }) => Some((club_id, type_id.get(), stat, workshop, first)),
            Ok(ClubWorkshopSettleOutcome::Refused) => None,
            Err(error) => {
                tracing::warn!(?error, "workshop level-up could not be settled");
                None
            }
        }
    }

    /// Handles `0x0167`: spends the set's mastery (and any cards) on its next rank and one stat
    /// point, then either answers `0x0240` or offers a transform with `0x0241`
    /// (SuperSS-Dev `channel.cpp:10445-10720`).
    pub(crate) async fn handle_retail_workshop_rank_up(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        payload: &[u8],
        scope: uuid::Uuid,
        sequence: u64,
        pending: &mut Option<PendingTransform>,
    ) -> Result<(), GameRuntimeError> {
        let refused = RetailWorkshopRanked::Refused(rank_refusal::RANK_UP);
        let Ok(request) = decode_packet_payload::<RetailWorkshopRankUp>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        ) else {
            return self.send(framed, &refused).await;
        };
        let operation_id = workshop_rank_up_operation_id(account_id, scope, sequence, &request);
        let Some((rank_up, type_id)) = self
            .workshop_rank_up(account_id, &request, operation_id)
            .await
        else {
            tracing::debug!(club_id = request.club_id, "workshop rank-up refused");
            return self.send(framed, &refused).await;
        };
        let (consumed, workshop) = match self.repository.rank_up_club_workshop(rank_up).await {
            Ok(ClubWorkshopRankUpOutcome::Ranked { consumed, workshop }) => (consumed, workshop),
            Ok(ClubWorkshopRankUpOutcome::Refused) => return self.send(framed, &refused).await,
            Err(error) => {
                tracing::warn!(?error, "workshop rank-up could not be saved");
                return self.send(framed, &refused).await;
            }
        };
        let wire_club = u32::try_from(rank_up.club_id.get()).unwrap_or(0);
        let now = unix_seconds(self.clock.now());
        let mut entries: Vec<RetailClubItemEntry> = consumed.iter().map(spent_entry).collect();
        entries.push(RetailClubItemEntry::Workshop(workshop_status(
            now, type_id, wire_club, &workshop,
        )));
        self.send(
            framed,
            &RetailClubItemsUpdate {
                unix_time: now,
                entries,
            },
        )
        .await?;
        if rank_up.transform_type_id.is_some() {
            *pending = Some(PendingTransform { operation_id });
            return self.send(framed, &RetailWorkshopTransformOffer).await;
        }
        let stat = u32::try_from(rank_up.stat.index()).unwrap_or(0);
        self.send(
            framed,
            &RetailWorkshopRanked::Ranked {
                stat,
                club_id: wire_club,
            },
        )
        .await?;
        let mut counters = BTreeMap::from([(WORKSHOP_RANK_UP_COUNTER, 1)]);
        if rank_up.rank == RANK_S as i32 {
            counters.insert(WORKSHOP_RANK_S_COUNTER, 1);
        }
        self.advance_achievements(framed, account_id, counters)
            .await
    }

    /// Validates a rank-up against the catalog, picks its stat and draws any transform.
    async fn workshop_rank_up(
        &self,
        account_id: AccountId,
        request: &RetailWorkshopRankUp,
        operation_id: EconomyOperationId,
    ) -> Option<(ClubWorkshopRankUp, u32)> {
        let stat_index = rank_up_stat(request.quantity)?;
        let cards = if request.quantity > 0 {
            self.catalog.card(ItemTypeId::new(request.card_type_id))?;
            Some((request.card_type_id, request.quantity))
        } else {
            None
        };
        let club_id = InventoryItemId::new(i64::from(request.club_id)).ok()?;
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .ok()?;
        let item = snapshot.inventory.iter().find(|item| item.id == club_id)?;
        let club = self.catalog.club_set(item.item_type_id)?;
        let workshop_type = u32::try_from(club.workshop_type).ok()?;
        let workshop = self
            .repository
            .load_club_sets(account_id)
            .await
            .ok()?
            .into_iter()
            .find(|progress| progress.inventory_id == club_id.get())
            .unwrap_or_default()
            .workshop;
        let rank = workshop_rank(club.slots, workshop.stats)? + 1;
        let limit = self
            .catalog
            .club_workshop_level_limit(workshop_type, rank)?;
        let reached = i32::from(club.slots[stat_index]) + i32::from(workshop.stats[stat_index]);
        if i32::from(limit[stat_index]) <= reached {
            return None;
        }
        let costs = self.catalog.club_workshop_rank_exp(club.rank_exp_type)?;
        let mastery_cost = *costs.get(usize::try_from(rank).ok()?)?;
        if u32::try_from(workshop.mastery).unwrap_or(0) < mastery_cost {
            return None;
        }
        let stat = CharacterStat::ALL.get(stat_index).copied()?;
        let mut points = workshop.stats;
        points[stat_index] += 1;
        let bonus_stat = if rank == RANK_S {
            let bonus = CharacterStat::ALL
                .get(usize::try_from(club.rank_s_stat).ok()?)
                .copied()?;
            points[bonus.index()] += 1;
            Some(bonus)
        } else {
            None
        };
        let transform_type_id = if club.transformable {
            self.transform_offer(&snapshot, rank, &mut OsRng)
        } else {
            None
        };
        Some((
            ClubWorkshopRankUp {
                account_id,
                operation_id,
                club_id,
                cards,
                stat,
                bonus_stat,
                rank: i32::try_from(rank).ok()?,
                level: workshop_level(club.slots, points),
                mastery_cost,
                expected: workshop,
                transform_type_id,
            },
            item.item_type_id.get(),
        ))
    }

    /// Draws whether a rank-up offers a transform, and into which member of the drawn special
    /// family: the one whose own slots sit at the new rank, if the player does not own it
    /// (`channel.cpp:10641-10690`).
    fn transform_offer(
        &self,
        snapshot: &PlayerSnapshot,
        rank: u32,
        rng: &mut impl RngCore,
    ) -> Option<u32> {
        let drawn = weighted(&TRANSFORM_DRAWS, rng)?;
        if drawn == 0 {
            return None;
        }
        let member = self
            .catalog
            .club_set_family(ItemTypeId::new(drawn))
            .into_iter()
            .find(|club| workshop_rank(club.slots, [0; CHARACTER_STAT_COUNT]) == Some(rank))?;
        let owned = snapshot
            .inventory
            .iter()
            .any(|item| item.item_type_id == member.type_id);
        (!owned).then_some(member.type_id.get())
    }

    /// Handles `0x0168` (`accept`) and `0x0169`: answers the transform the last rank-up offered
    /// (SuperSS-Dev `channel.cpp:10722-10900`).
    pub(crate) async fn handle_retail_workshop_transform(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        accept: bool,
        pending: &mut Option<PendingTransform>,
    ) -> Result<(), GameRuntimeError> {
        let outcome = match pending.take() {
            Some(offer) => match self
                .repository
                .answer_club_transform(ClubSetTransformAnswer {
                    account_id,
                    rank_up: offer.operation_id,
                    accept,
                })
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => {
                    tracing::warn!(?error, "club transform could not be saved");
                    ClubSetTransformOutcome::Refused
                }
            },
            None => ClubSetTransformOutcome::Refused,
        };
        match (outcome, accept) {
            (
                ClubSetTransformOutcome::Transformed {
                    removed,
                    removed_type_id,
                    club_id,
                    type_id,
                    first,
                },
                true,
            ) => {
                let wire_club = u32::try_from(club_id.get()).unwrap_or(0);
                self.send(
                    framed,
                    &RetailClubItemsUpdate {
                        unix_time: unix_seconds(self.clock.now()),
                        entries: vec![
                            RetailClubItemEntry::Item {
                                type_id: removed_type_id,
                                id: u32::try_from(removed.get()).unwrap_or(0),
                                before: 1,
                                after: 0,
                            },
                            RetailClubItemEntry::Item {
                                type_id,
                                id: wire_club,
                                before: 0,
                                after: 1,
                            },
                        ],
                    },
                )
                .await?;
                self.send(
                    framed,
                    &RetailWorkshopTransformed::Transformed {
                        type_id,
                        club_id: wire_club,
                    },
                )
                .await?;
                if first {
                    self.advance_achievements(
                        framed,
                        account_id,
                        BTreeMap::from([(WORKSHOP_TRANSFORM_COUNTER, 1)]),
                    )
                    .await?;
                }
                Ok(())
            }
            (
                ClubSetTransformOutcome::Declined {
                    club_id,
                    stat,
                    first,
                },
                false,
            ) => {
                self.send(
                    framed,
                    &RetailWorkshopTransformDeclined::Declined {
                        stat: u32::try_from(stat.index()).unwrap_or(0),
                        club_id: u32::try_from(club_id.get()).unwrap_or(0),
                    },
                )
                .await?;
                if first {
                    self.advance_achievements(
                        framed,
                        account_id,
                        BTreeMap::from([(WORKSHOP_RANK_UP_COUNTER, 1)]),
                    )
                    .await?;
                }
                Ok(())
            }
            (_, true) => {
                self.send(
                    framed,
                    &RetailWorkshopTransformed::Refused(rank_refusal::TRANSFORM),
                )
                .await
            }
            (_, false) => {
                self.send(
                    framed,
                    &RetailWorkshopTransformDeclined::Refused(rank_refusal::DECLINE),
                )
                .await
            }
        }
    }

    /// Adds a settled match's mastery to the club set the player had equipped: ten points times
    /// the set's `ClubSet.iff` rate for each hole reached, truncated per hole as SuperSS-Dev's
    /// counter is (`GAME/game.cpp:1435`), once per match, then shows the set's new workshop
    /// state (`:1632-1660`).
    pub(crate) async fn grant_match_mastery(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        match_id: MatchId,
        holes: u8,
    ) -> Result<(), GameRuntimeError> {
        let Ok(snapshot) = self.repository.load_player_snapshot(account_id).await else {
            return Ok(());
        };
        let Some(club_id) = snapshot.equipment.club_item_id else {
            return Ok(());
        };
        let Some(item) = snapshot.inventory.iter().find(|item| item.id == club_id) else {
            return Ok(());
        };
        let Some(club) = self.catalog.club_set(item.item_type_id) else {
            return Ok(());
        };
        let per_hole = (10.0 * club.mastery_rate).max(0.0) as u32;
        let points = per_hole.saturating_mul(u32::from(holes));
        let granted = match self
            .repository
            .grant_club_mastery(ClubMasteryGrant {
                account_id,
                match_id,
                club_id,
                points,
            })
            .await
        {
            Ok(Some(workshop)) => workshop,
            Ok(None) => return Ok(()),
            Err(error) => {
                tracing::warn!(?error, "club mastery could not be saved");
                return Ok(());
            }
        };
        self.send(
            framed,
            &workshop_status(
                unix_seconds(self.clock.now()),
                item.item_type_id.get(),
                u32::try_from(club_id.get()).unwrap_or(0),
                &granted,
            ),
        )
        .await
    }

    /// Loads one owned club set with its catalog row and progress.
    async fn owned_club_set(
        &self,
        account_id: AccountId,
        club_id: u32,
    ) -> Option<(InventoryItemId, ClubSetDefinition, ClubSetProgress)> {
        let club_id = InventoryItemId::new(i64::from(club_id)).ok()?;
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .ok()?;
        let item = snapshot.inventory.iter().find(|item| item.id == club_id)?;
        let club = self.catalog.club_set(item.item_type_id)?;
        let progress = self
            .repository
            .load_club_sets(account_id)
            .await
            .ok()?
            .into_iter()
            .find(|progress| progress.inventory_id == club_id.get())
            .unwrap_or(ClubSetProgress {
                inventory_id: club_id.get(),
                ..ClubSetProgress::default()
            });
        Some((club_id, club, progress))
    }

    /// Handles the workshop tools: `0x016B` recovery (`channel.cpp:9906-10041`), `0x016C`
    /// mastery transfer (`:9715-9904`) and `0x016D` reset (`:10912-11130`).
    pub(crate) async fn handle_retail_workshop_tool(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        opcode: u16,
        payload: &[u8],
        scope: uuid::Uuid,
        sequence: u64,
    ) -> Result<(), GameRuntimeError> {
        let operation_id = workshop_tool_operation_id(account_id, scope, sequence, opcode, payload);
        let planned = match opcode {
            RETAIL_WORKSHOP_RECOVER => self.plan_recovery(account_id, payload, operation_id).await,
            RETAIL_WORKSHOP_RESET => self.plan_reset(account_id, payload, operation_id).await,
            _ => self.plan_transfer(account_id, payload, operation_id).await,
        };
        let outcome = match planned {
            Some((tool_use, _)) => match self.repository.use_club_workshop_tool(tool_use).await {
                Ok(outcome) => outcome,
                Err(error) => {
                    tracing::warn!(?error, "workshop tool could not be saved");
                    ClubWorkshopToolOutcome::Refused
                }
            },
            None => ClubWorkshopToolOutcome::Refused,
        };
        let (
            Some((tool_use, type_ids)),
            ClubWorkshopToolOutcome::Used {
                consumed,
                club,
                receiver,
                pang_balance,
            },
        ) = (planned, outcome)
        else {
            tracing::debug!(opcode, "workshop tool refused");
            return match opcode {
                RETAIL_WORKSHOP_RECOVER => {
                    self.send(
                        framed,
                        &RetailRecoveryResult {
                            status: tool_refusal::RECOVER,
                        },
                    )
                    .await
                }
                RETAIL_WORKSHOP_RESET => {
                    self.send(
                        framed,
                        &RetailClubSetResetResult::Refused(tool_refusal::RESET),
                    )
                    .await
                }
                _ => {
                    self.send(
                        framed,
                        &RetailMasteryTransferResult {
                            status: tool_refusal::TRANSFER,
                        },
                    )
                    .await
                }
            };
        };
        let now = unix_seconds(self.clock.now());
        let wire = |id: i64| u32::try_from(id).unwrap_or(0);
        let mut entries = vec![spent_entry(&consumed)];
        entries.push(RetailClubItemEntry::Workshop(workshop_status(
            now,
            type_ids.0,
            wire(club.inventory_id),
            &club.workshop,
        )));
        if let (Some(receiver), Some(receiver_type)) = (receiver, type_ids.1) {
            entries.push(RetailClubItemEntry::Workshop(workshop_status(
                now,
                receiver_type,
                wire(receiver.inventory_id),
                &receiver.workshop,
            )));
        }
        let reset = matches!(tool_use.tool, ClubWorkshopTool::Reset { .. });
        if reset {
            entries.push(stats_entry(type_ids.0, wire(club.inventory_id), club.stats));
        }
        if let ClubWorkshopTool::Reset { pang_refund, .. } = tool_use.tool
            && pang_refund > 0
            && let Some(pang) = pang_balance
        {
            // SuperSS-Dev answers a hard reset's refund with `0xC8` before the items
            // (`channel.cpp:10992-10996`).
            self.send(
                framed,
                &RetailPangSpent {
                    remaining: pang,
                    spent: pang_refund,
                },
            )
            .await?;
        }
        self.send(
            framed,
            &RetailClubItemsUpdate {
                unix_time: now,
                entries,
            },
        )
        .await?;
        match tool_use.tool {
            ClubWorkshopTool::Recover => {
                self.send(framed, &RetailRecoveryResult { status: 0 })
                    .await?;
                self.advance_achievements(
                    framed,
                    account_id,
                    BTreeMap::from([(WORKSHOP_RECOVERY_COUNTER, 1)]),
                )
                .await
            }
            ClubWorkshopTool::TransferMastery { .. } => {
                self.send(framed, &RetailMasteryTransferResult { status: 0 })
                    .await?;
                self.advance_achievements(
                    framed,
                    account_id,
                    BTreeMap::from([(WORKSHOP_TRANSFER_COUNTER, 1)]),
                )
                .await
            }
            ClubWorkshopTool::Reset { .. } => {
                self.send(
                    framed,
                    &RetailClubSetResetResult::Reset {
                        type_id: type_ids.0,
                        club_id: wire(club.inventory_id),
                    },
                )
                .await
            }
        }
    }

    async fn plan_recovery(
        &self,
        account_id: AccountId,
        payload: &[u8],
        operation_id: EconomyOperationId,
    ) -> Option<(ClubWorkshopToolUse, (u32, Option<u32>))> {
        let request = RetailWorkshopItemUse::decode_body(payload).ok()?;
        if request.item_type_id != ABBOT_COATING_SPRAY {
            return None;
        }
        let (club_id, club, progress) = self.owned_club_set(account_id, request.club_id).await?;
        if club.workshop_type < 0 || progress.workshop.recovery <= 0 {
            return None;
        }
        Some((
            ClubWorkshopToolUse {
                account_id,
                operation_id,
                club_id,
                item_type_id: request.item_type_id,
                tool: ClubWorkshopTool::Recover,
                expected: progress,
            },
            (club.type_id.get(), None),
        ))
    }

    async fn plan_transfer(
        &self,
        account_id: AccountId,
        payload: &[u8],
        operation_id: EconomyOperationId,
    ) -> Option<(ClubWorkshopToolUse, (u32, Option<u32>))> {
        let request = decode_packet_payload::<RetailWorkshopTransfer>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        )
        .ok()?;
        let chips = u16::try_from(request.chips)
            .ok()
            .filter(|chips| *chips > 0)?;
        if request.chip_type_id != UCIM_CHIP || request.from_club_id == request.to_club_id {
            return None;
        }
        let (from_id, from, progress) = self
            .owned_club_set(account_id, request.from_club_id)
            .await?;
        let (to_id, to, receiver) = self.owned_club_set(account_id, request.to_club_id).await?;
        // The receiver must take mastery and not be at rank S already (`channel.cpp:9775-9789`).
        if to.workshop_type < 0
            || workshop_rank(to.slots, receiver.workshop.stats) == Some(RANK_S)
            || progress.workshop.mastery <= 0
        {
            return None;
        }
        Some((
            ClubWorkshopToolUse {
                account_id,
                operation_id,
                club_id: from_id,
                item_type_id: request.chip_type_id,
                tool: ClubWorkshopTool::TransferMastery { to: to_id, chips },
                expected: progress,
            },
            (from.type_id.get(), Some(to.type_id.get())),
        ))
    }

    async fn plan_reset(
        &self,
        account_id: AccountId,
        payload: &[u8],
        operation_id: EconomyOperationId,
    ) -> Option<(ClubWorkshopToolUse, (u32, Option<u32>))> {
        let request = RetailWorkshopItemUse::decode_body(payload).ok()?;
        let hard = match request.item_type_id {
            TITAN_POWDER_HARD => true,
            TITAN_POWDER_SOFT => false,
            _ => return None,
        };
        let (club_id, club, progress) = self.owned_club_set(account_id, request.club_id).await?;
        let base_rank = workshop_rank(club.slots, [0; CHARACTER_STAT_COUNT])?;
        let rank = workshop_rank(club.slots, progress.workshop.stats)?;
        let costs = self.catalog.club_workshop_rank_exp(club.rank_exp_type)?;
        let (mastery_refund, pang_refund) = if hard {
            // Half of every rank bought since the set's own, and half of every stat level
            // bought (`channel.cpp:10966-10990`).
            let mastery: u64 = (base_rank + 1..=rank)
                .filter_map(|rank| costs.get(usize::try_from(rank).ok()?).copied())
                .map(u64::from)
                .sum();
            let mut pang = 0_u64;
            for (stat, levels) in CharacterStat::ALL.into_iter().zip(progress.stats) {
                for level in 0..levels {
                    pang = pang
                        .saturating_add(self.catalog.enchant_pang_cost(stat, level).unwrap_or(0));
                }
            }
            (u32::try_from(mastery / 2).unwrap_or(u32::MAX), pang / 2)
        } else {
            (0, 0)
        };
        Some((
            ClubWorkshopToolUse {
                account_id,
                operation_id,
                club_id,
                item_type_id: request.item_type_id,
                tool: ClubWorkshopTool::Reset {
                    mastery_refund,
                    pang_refund,
                },
                expected: progress,
            },
            (club.type_id.get(), None),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(u32);

    impl RngCore for Fixed {
        fn next_u32(&mut self) -> u32 {
            self.0
        }
        fn next_u64(&mut self) -> u64 {
            u64::from(self.0)
        }
        fn fill_bytes(&mut self, dest: &mut [u8]) {
            dest.fill(0);
        }
        fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand::Error> {
            dest.fill(0);
            Ok(())
        }
    }

    fn club(slots: [u16; CHARACTER_STAT_COUNT]) -> ClubSetDefinition {
        ClubSetDefinition {
            type_id: ItemTypeId::new(0x1000_0001),
            base: [0; CHARACTER_STAT_COUNT],
            slots,
            workshop_type: 0,
            recovery_points: 3,
            mastery_rate: 1.0,
            rank_s_stat: 0,
            rank_exp_type: 0,
            transformable: false,
            pangya_logo: 0,
        }
    }

    #[test]
    fn rank_counts_five_points_a_step_from_thirty_to_sixty() {
        assert_eq!(workshop_rank([6, 6, 6, 6, 5], [0; 5]), None);
        assert_eq!(workshop_rank([6, 6, 6, 6, 6], [0; 5]), Some(0));
        assert_eq!(workshop_rank([6, 6, 6, 6, 6], [5, 0, 0, 0, 0]), Some(1));
        assert_eq!(workshop_rank([12, 12, 12, 12, 11], [0; 5]), Some(5));
        assert_eq!(workshop_rank([12, 12, 12, 12, 12], [0; 5]), None);
    }

    #[test]
    fn cards_favour_a_stat_by_their_count() {
        assert_eq!(card_bias(1), (2, 200));
        assert_eq!(card_bias(2), (4, 400));
        assert_eq!(card_bias(3), (0, 600));
        assert_eq!(card_bias(4), (3, 800));
        assert_eq!(card_bias(5), (1, 1000));
    }

    #[test]
    fn draw_skips_stats_at_their_ceiling() {
        let club = club([8, 9, 8, 3, 3]);
        // Power is at its ceiling of 8; the only weight left is control's.
        let drawn = draw_workshop_stat(
            &club,
            [0; 5],
            [8, 12, 8, 3, 3],
            [500, 200, 800, 500, 600],
            None,
            &mut Fixed(0),
        );
        assert_eq!(drawn, Some(CharacterStat::ALL[1]));
    }

    #[test]
    fn draw_adds_the_card_bias_and_refuses_a_full_set() {
        let club = club([8, 9, 8, 3, 3]);
        let limit = [14, 12, 12, 5, 5];
        let weights = [500, 200, 800, 500, 600];
        // Three cards favour power: its 500 plus 600 covers tickets 0..1100.
        let drawn = draw_workshop_stat(
            &club,
            [0; 5],
            limit,
            weights,
            Some(card_bias(3)),
            &mut Fixed(1_099),
        );
        assert_eq!(drawn, Some(CharacterStat::ALL[0]));
        assert_eq!(
            draw_workshop_stat(&club, [6, 3, 4, 2, 2], limit, weights, None, &mut Fixed(0)),
            None
        );
    }

    #[test]
    fn rank_ups_raise_accuracy_without_cards_and_steer_with_them() {
        assert_eq!(
            [0, 1, 2, 3, 4, 5].map(rank_up_stat),
            [Some(2), Some(4), Some(0), Some(3), Some(1), None]
        );
    }

    #[test]
    fn level_counts_points_within_a_rank() {
        assert_eq!(workshop_level([6, 6, 6, 6, 6], [0; 5]), 0);
        assert_eq!(workshop_level([6, 6, 6, 6, 6], [4, 0, 0, 0, 0]), 4);
        assert_eq!(workshop_level([6, 6, 6, 6, 6], [5, 0, 0, 0, 0]), 0);
        assert_eq!(workshop_level([12, 12, 12, 12, 12], [0; 5]), -1);
    }

    #[test]
    fn transform_draws_follow_their_weights() {
        assert_eq!(weighted(&TRANSFORM_DRAWS, &mut Fixed(0)), Some(0x1000_005D));
        assert_eq!(
            weighted(&TRANSFORM_DRAWS, &mut Fixed(500)),
            Some(0x1000_005F)
        );
        assert_eq!(weighted(&TRANSFORM_DRAWS, &mut Fixed(750)), Some(0));
        assert_eq!(weighted::<u32>(&[], &mut Fixed(0)), None);
    }
}
