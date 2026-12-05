//! The legacy Tiki shop (issue #20, clients `0x0126`-`0x0129`).
//!
//! SuperSS-Dev `channel::request*LegacyTikiShop` (`Game Server/GAME/channel.cpp:14899-15340`):
//! items with an active Tiki block (`TikiShopDados`) are handed in for Tiki points, and the points
//! buy `PointShop.iff` lots. The client's own point figures are ignored; the catalog prices both
//! directions. Each trade is answered with the changed rows in `0x0216`, then the reply.

use super::*;
use pangya_domain::{
    InventoryItemId, LegacyTikiOutcome, LegacyTikiTrade, TikiHandIn, TikiPurchase,
};
use pangya_protocol::{
    LEGACY_TIKI_REFUSED, RETAIL_LEGACY_TIKI_OPEN, RETAIL_LEGACY_TIKI_POINTS, RetailClubItemEntry,
    RetailClubItemsUpdate, RetailLegacyTikiBought, RetailLegacyTikiHandedIn,
    RetailLegacyTikiOpened, RetailLegacyTikiPoints, RetailTikiBuy, RetailTikiHandIn,
};

/// Achievement counter every legacy Tiki trade advances (`channel.cpp:15118`, `:15310`).
const LEGACY_TIKI_COUNTER: u32 = 0x6C40_0086;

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
}
