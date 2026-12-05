//! The legacy Tiki shop (issue #20, clients `0x0126`-`0x0129`).
//!
//! SuperSS-Dev `channel::request*LegacyTikiShop` (`Game Server/GAME/channel.cpp:14899-15340`):
//! items with an active Tiki block (`TikiShopDados`) are handed in for Tiki points, and the points
//! buy `PointShop.iff` lots. The client's own point figures are ignored; the catalog prices both
//! directions. Each trade is answered with the changed rows in `0x0216`, then the reply.

use super::*;
use pangya_domain::{
    InventoryItemId, LegacyTikiOutcome, LegacyTikiTrade, TikiHandIn, TikiPurchase, TikiRecycle,
    TikiRecycleLine, TikiRecycleOutcome,
};
use pangya_protocol::{
    LEGACY_TIKI_REFUSED, RETAIL_LEGACY_TIKI_OPEN, RETAIL_LEGACY_TIKI_POINTS, RetailClubItemEntry,
    RetailClubItemsUpdate, RetailLegacyTikiBought, RetailLegacyTikiHandedIn,
    RetailLegacyTikiOpened, RetailLegacyTikiPoints, RetailTikiBuy, RetailTikiHandIn,
    RetailTikiRecycle, RetailTikiRecycled, TIKI_RECYCLE_REFUSED,
};
use rand::RngCore;

/// Achievement counter every legacy Tiki trade advances (`channel.cpp:15118`, `:15310`).
const LEGACY_TIKI_COUNTER: u32 = 0x6C40_0086;

/// The mileage item a recycle accumulates (`MILAGE_POINT_TYPEID`, `channel.cpp:8571`).
const MILEAGE_TYPE_ID: u32 = 0x1A00_02A7;
/// The Tiki point item every thousand mileage mints (`TIKI_POINT_TYPEID`, `channel.cpp:8696`).
const TIKI_POINT_TYPE_ID: u32 = 0x1A00_02A6;
/// Achievement counters a recycle advances: one per recycled line by its Tiki kind (Pang,
/// Cookie, rare), one for a bonus, and the Tiki points earned (`channel.cpp:8612-8700`).
const RECYCLED_KIND_COUNTERS: [u32; 3] = [0x6C40_00BE, 0x6C40_00BF, 0x6C40_00C0];
const RECYCLE_BONUS_COUNTER: u32 = 0x6C40_00C1;
const RECYCLE_POINTS_COUNTER: u32 = 0x6C40_00C2;

/// The mileage bonus a recycle draws: a ticket below `prob` of `prob × 3 + 1` wins a bonus
/// between the summed minimum and maximum (`channel.cpp:8631-8640`).
pub(crate) fn recycle_bonus(prob: u32, min: u32, max: u32, rng: &mut impl RngCore) -> u32 {
    let draw = rng.next_u32() % prob.saturating_mul(3).saturating_add(1);
    if draw >= prob {
        return 0;
    }
    // SuperSS-Dev divides by `max - min` unguarded; an equal pair is a fixed bonus here.
    let span = max.saturating_sub(min);
    if span == 0 {
        min
    } else {
        rng.next_u32() % span + min
    }
}

/// Whether `opcode` is a legacy Tiki shop request.
pub(crate) const fn is_legacy_tiki_opcode(opcode: u16) -> bool {
    matches!(opcode, 0x0126..=0x0129)
}

/// Derives the exactly-once key of one trade frame on one transport.
pub(crate) fn legacy_tiki_operation_id(
    account_id: AccountId,
    scope: uuid::Uuid,
    sequence: u64,
    opcode: u16,
    payload: &[u8],
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-legacy-tiki");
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

impl<R> GameService<R>
where
    R: HandoverRepository + PlayerRepository + MatchRepository + EconomyRepository + 'static,
{
    /// Handles one legacy Tiki shop request.
    pub(crate) async fn handle_retail_legacy_tiki(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        opcode: u16,
        payload: &[u8],
        operation_id: EconomyOperationId,
    ) -> Result<(), GameRuntimeError> {
        match opcode {
            RETAIL_LEGACY_TIKI_OPEN => {
                self.send(
                    framed,
                    &RetailLegacyTikiOpened {
                        status: 0,
                        points: 0,
                    },
                )
                .await
            }
            RETAIL_LEGACY_TIKI_POINTS => {
                let points = self.repository.load_legacy_tiki_points(account_id).await;
                let reply = match points {
                    Ok(points) => RetailLegacyTikiPoints {
                        status: 0,
                        points: u32::try_from(points).unwrap_or(u32::MAX),
                    },
                    Err(_) => RetailLegacyTikiPoints {
                        status: LEGACY_TIKI_REFUSED,
                        points: 0,
                    },
                };
                self.send(framed, &reply).await
            }
            _ => {
                let hand_in = opcode == <RetailTikiHandIn as DecodePacket>::OPCODE;
                let trade = if hand_in {
                    self.plan_tiki_hand_in(payload)
                } else {
                    self.plan_tiki_buy(payload)
                };
                let outcome = match trade {
                    Some(trade) => self
                        .repository
                        .trade_legacy_tiki(account_id, operation_id, trade)
                        .await
                        .unwrap_or_else(|error| {
                            tracing::warn!(?error, "legacy Tiki trade could not be saved");
                            LegacyTikiOutcome::Refused
                        }),
                    None => LegacyTikiOutcome::Refused,
                };
                let LegacyTikiOutcome::Traded { changes, points } = outcome else {
                    tracing::debug!(opcode, "legacy Tiki trade refused");
                    return if hand_in {
                        self.send(
                            framed,
                            &RetailLegacyTikiHandedIn {
                                status: LEGACY_TIKI_REFUSED,
                                points: 0,
                            },
                        )
                        .await
                    } else {
                        self.send(
                            framed,
                            &RetailLegacyTikiBought {
                                status: LEGACY_TIKI_REFUSED,
                                points: 0,
                            },
                        )
                        .await
                    };
                };
                self.send(
                    framed,
                    &RetailClubItemsUpdate {
                        unix_time: unix_seconds(self.clock.now()),
                        entries: changes
                            .iter()
                            .map(|change| RetailClubItemEntry::Item {
                                type_id: change.type_id,
                                id: u32::try_from(change.inventory_id.get()).unwrap_or(0),
                                before: change.before,
                                after: change.after,
                            })
                            .collect(),
                    },
                )
                .await?;
                let points = u32::try_from(points).unwrap_or(u32::MAX);
                if hand_in {
                    self.send(framed, &RetailLegacyTikiHandedIn { status: 0, points })
                        .await?;
                } else {
                    self.send(framed, &RetailLegacyTikiBought { status: 0, points })
                        .await?;
                }
                self.advance_achievements(
                    framed,
                    account_id,
                    BTreeMap::from([(LEGACY_TIKI_COUNTER, 1)]),
                )
                .await
            }
        }
    }

    /// Prices a hand-in from each item's Tiki block: `lots × items_per_lot` units for
    /// `lots × points_per_lot` points (`channel.cpp:15040-15060`).
    fn plan_tiki_hand_in(&self, payload: &[u8]) -> Option<LegacyTikiTrade> {
        let request = decode_packet_payload::<RetailTikiHandIn>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        )
        .ok()?;
        let lines = request
            .lines
            .iter()
            .map(|line| {
                let exchange = self.catalog.tiki_exchange(ItemTypeId::new(line.type_id))?;
                if line.lots == 0 {
                    return None;
                }
                Some(TikiHandIn {
                    inventory_id: InventoryItemId::new(i64::from(line.item_id)).ok()?,
                    type_id: line.type_id,
                    quantity: exchange.items_per_lot.checked_mul(line.lots)?,
                    points: u64::from(exchange.points_per_lot) * u64::from(line.lots),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(LegacyTikiTrade::HandIn(lines))
    }

    /// Prices a purchase from `PointShop.iff`: `lots × points` for `lots × quantity` units
    /// (`channel.cpp:15206-15225`).
    fn plan_tiki_buy(&self, payload: &[u8]) -> Option<LegacyTikiTrade> {
        let request = decode_packet_payload::<RetailTikiBuy>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        )
        .ok()?;
        let lines = request
            .lines
            .iter()
            .map(|line| {
                let offer = self.catalog.point_shop_offer(line.type_id)?;
                let definition = *self
                    .catalog
                    .item_definition(ItemTypeId::new(line.type_id))?;
                if line.lots == 0 {
                    return None;
                }
                Some(TikiPurchase {
                    definition,
                    quantity: offer.quantity.checked_mul(line.lots)?,
                    points: u64::from(offer.points) * u64::from(line.lots),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(LegacyTikiTrade::Buy(lines))
    }

    /// Handles `0x018D`: recycles items with an active Tiki block for mileage, at each line's
    /// Tiki pang price; every thousand mileage becomes one Tiki point item
    /// (SuperSS-Dev `channel::requestTikiShopExchangeItem`, `channel.cpp:8527-8780`).
    pub(crate) async fn handle_retail_tiki_recycle(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        payload: &[u8],
        operation_id: EconomyOperationId,
    ) -> Result<(), GameRuntimeError> {
        let refused = RetailTikiRecycled::Refused(TIKI_RECYCLE_REFUSED);
        let Some((recycle, earned, bonus, kinds)) =
            self.plan_tiki_recycle(account_id, payload, operation_id)
        else {
            return self.send(framed, &refused).await;
        };
        let pang_cost = recycle.pang_cost;
        let outcome = self
            .repository
            .recycle_tiki(recycle)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(?error, "Tiki recycle could not be saved");
                TikiRecycleOutcome::Refused
            });
        let TikiRecycleOutcome::Recycled {
            changes,
            pang_balance,
            tiki_points,
        } = outcome
        else {
            return self.send(framed, &refused).await;
        };
        self.send(
            framed,
            &RetailPangSpent {
                remaining: pang_balance,
                spent: pang_cost,
            },
        )
        .await?;
        self.send(
            framed,
            &RetailClubItemsUpdate {
                unix_time: unix_seconds(self.clock.now()),
                entries: changes
                    .iter()
                    .map(|change| RetailClubItemEntry::Item {
                        type_id: change.type_id,
                        id: u32::try_from(change.inventory_id.get()).unwrap_or(0),
                        before: change.before,
                        after: change.after,
                    })
                    .collect(),
            },
        )
        .await?;
        self.send(
            framed,
            &RetailTikiRecycled::Recycled {
                mileage: earned,
                bonus,
            },
        )
        .await?;
        let mut counters = BTreeMap::new();
        for kind in kinds {
            if let Some(counter) = RECYCLED_KIND_COUNTERS.get(kind.wrapping_sub(1) as usize) {
                *counters.entry(*counter).or_insert(0) += 1;
            }
        }
        if bonus > 0 {
            counters.insert(RECYCLE_BONUS_COUNTER, 1);
        }
        if tiki_points > 0 {
            counters.insert(RECYCLE_POINTS_COUNTER, i64::from(tiki_points));
        }
        self.advance_achievements(framed, account_id, counters)
            .await
    }

    /// Prices a recycle and draws its bonus. Returns the request, the mileage the items earned,
    /// the bonus, and each line's Tiki kind for the achievement counters.
    fn plan_tiki_recycle(
        &self,
        account_id: AccountId,
        payload: &[u8],
        operation_id: EconomyOperationId,
    ) -> Option<(TikiRecycle, u32, u32, Vec<u32>)> {
        let request = decode_packet_payload::<RetailTikiRecycle>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        )
        .ok()?;
        let mut pang = 0_u64;
        let mut earned = 0_u32;
        let (mut bonus_min, mut bonus_max, mut bonus_prob) = (0_u32, 0_u32, 0_u32);
        let mut kinds = Vec::with_capacity(request.lines.len());
        let mut lines = Vec::with_capacity(request.lines.len());
        for line in &request.lines {
            let block = self.catalog.tiki_block(ItemTypeId::new(line.type_id))?;
            if line.quantity == 0 {
                return None;
            }
            // Each line costs its Tiki pang once, whatever its quantity (`channel.cpp:8602`).
            pang = pang.checked_add(u64::from(block.tiki_pang))?;
            earned = earned.checked_add(block.mileage.checked_mul(line.quantity)?)?;
            bonus_min = bonus_min.saturating_add(block.bonus_min);
            bonus_max = bonus_max.saturating_add(block.bonus_max);
            // The last line's weight decides, as SuperSS-Dev assigns rather than sums it.
            bonus_prob = block.bonus_prob;
            kinds.push(block.kind);
            lines.push(TikiRecycleLine {
                inventory_id: InventoryItemId::new(i64::from(line.item_id)).ok()?,
                type_id: line.type_id,
                quantity: line.quantity,
            });
        }
        let bonus = recycle_bonus(bonus_prob, bonus_min, bonus_max, &mut OsRng);
        Some((
            TikiRecycle {
                account_id,
                operation_id,
                lines,
                pang_cost: pang,
                mileage: earned.checked_add(bonus)?,
                mileage_type_id: MILEAGE_TYPE_ID,
                tiki_point_type_id: TIKI_POINT_TYPE_ID,
            },
            earned,
            bonus,
            kinds,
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

    #[test]
    fn a_bonus_wins_below_its_weight_and_stays_in_range() {
        // Weight 100 of 301 tickets: ticket 99 wins a bonus of 99 % 1,500 + 1,500; ticket 100
        // does not.
        assert_eq!(recycle_bonus(100, 1_500, 3_000, &mut Fixed(99)), 1_599);
        assert_eq!(recycle_bonus(100, 1_500, 3_000, &mut Fixed(100)), 0);
        assert_eq!(
            recycle_bonus(0, 1_500, 3_000, &mut Fixed(0)),
            0,
            "no weight, no bonus"
        );
        assert_eq!(
            recycle_bonus(10, 7, 7, &mut Fixed(0)),
            7,
            "an equal pair is fixed"
        );
    }
}
