//! Caddie roster and employment (issue #19).
//!
//! The roster (`0x0071`) and the handover's caddie block carry each caddie's employment, and the
//! two lifecycle requests follow SuperSS-Dev (`Game Server/GAME/channel.cpp:5675-5830`): `0x0039`
//! pays a monthly caddie's fee and is answered by `0x0093`, `0x006B` sets its holiday notice and
//! has no reply. Neither closes the session: a refusal is `0x0093 {1}`, a bad notice is ignored.

use super::*;
use pangya_domain::{
    CaddieFeeOutcome, InventoryItemId, MagicBoxExchange, MagicBoxIngredient, MagicBoxOutcome,
    OwnedCaddie,
};
use pangya_protocol::{
    RETAIL_MAGIC_BOX_FAILED, RetailCaddieHolidayNotice, RetailCaddieHolidayPaid,
    RetailCaddieHolidayPay, RetailMagicBoxExchange, RetailMagicBoxResult,
};

/// Most times one Magic Box request may run its recipe. The client's spinner stops well below
/// this; the bound only keeps the quantity arithmetic small.
const MAX_MAGIC_BOX_EXCHANGES: u32 = 999;

/// Picks one draw by weight; `None` for an empty or weightless table.
pub(crate) fn weighted_draw(draws: &[(u32, u32, u32)], roll: u64) -> Option<(u32, u32)> {
    let total: u64 = draws.iter().map(|draw| u64::from(draw.2)).sum();
    if total == 0 {
        return None;
    }
    let mut point = roll % total;
    for &(type_id, quantity, rate) in draws {
        let rate = u64::from(rate);
        if point < rate {
            return Some((type_id, quantity));
        }
        point -= rate;
    }
    None
}

/// Client caddie lifecycle opcodes.
pub(crate) const RETAIL_CADDIE_OPCODES: [u16; 3] = [
    <RetailCaddieHolidayPay as DecodePacket>::OPCODE,
    <RetailCaddieHolidayNotice as DecodePacket>::OPCODE,
    <RetailMagicBoxExchange as DecodePacket>::OPCODE,
];

/// One owned caddie as the wire carries it at `now`.
pub(crate) fn retail_caddie(caddie: &OwnedCaddie, now: SystemTime) -> RetailCaddie {
    RetailCaddie {
        uid: u32::try_from(caddie.id.get()).unwrap_or(0),
        iff_id: caddie.type_id,
        parts_iff_id: caddie.parts_type_id(now),
        level: caddie.level,
        experience: caddie.experience,
        rent_flag: if caddie.monthly { 2 } else { 1 },
        days_left: caddie.days_left(now),
        parts_days_left: caddie.parts_hours_left(now),
        purchased: true,
        holiday_notice: caddie.holiday_notice,
    }
}

impl<R> GameService<R>
where
    R: HandoverRepository + PlayerRepository + MatchRepository + EconomyRepository + 'static,
{
    /// The player's caddies with their employment brought up to date. A storage failure yields
    /// no caddies rather than failing the login.
    pub(crate) async fn retail_caddies(&self, account_id: AccountId) -> Vec<OwnedCaddie> {
        match self
            .repository
            .refresh_caddies(account_id, self.catalog.caddie_monthly_fees())
            .await
        {
            Ok(caddies) => caddies,
            Err(error) => {
                tracing::warn!(?error, "caddies could not be loaded");
                Vec::new()
            }
        }
    }

    /// Handles `0x0039` and `0x006B`.
    pub(crate) async fn handle_retail_caddie(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        opcode: u16,
        payload: &[u8],
    ) -> Result<(), GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        if opcode == <RetailMagicBoxExchange as DecodePacket>::OPCODE {
            return self
                .handle_retail_magic_box(framed, account_id, payload)
                .await;
        }
        if opcode == <RetailCaddieHolidayNotice as DecodePacket>::OPCODE {
            let Ok(request) = decode_packet_payload::<RetailCaddieHolidayNotice>(
                payload,
                profile,
                ServiceKind::Game,
            ) else {
                tracing::debug!(payload_bytes = payload.len(), "caddie notice ignored");
                return Ok(());
            };
            if let Ok(caddie_id) = InventoryItemId::new(i64::from(request.caddie_id))
                && let Err(error) = self
                    .repository
                    .set_caddie_holiday_notice(account_id, caddie_id, request.notice)
                    .await
            {
                tracing::warn!(?error, "caddie notice could not be saved");
            }
            return Ok(());
        }
        let refused = RetailCaddieHolidayPaid::Refused;
        let Ok(request) =
            decode_packet_payload::<RetailCaddieHolidayPay>(payload, profile, ServiceKind::Game)
        else {
            return self.send(framed, &refused).await;
        };
        let Ok(caddie_id) = InventoryItemId::new(i64::from(request.caddie_id)) else {
            return self.send(framed, &refused).await;
        };
        // The fee is the catalog's, never the client's; a caddie the catalog does not charge for
        // is refused before storage is asked (`channel.cpp:5711-5714`).
        let caddies = self.retail_caddies(account_id).await;
        let Some(fee) = caddies
            .iter()
            .find(|caddie| caddie.id == caddie_id)
            .and_then(|caddie| {
                self.catalog
                    .caddie_monthly_fees()
                    .get(&caddie.type_id)
                    .copied()
            })
        else {
            return self.send(framed, &refused).await;
        };
        match self
            .repository
            .pay_caddie_fee(account_id, caddie_id, fee)
            .await
        {
            Ok(CaddieFeeOutcome::Paid {
                caddie,
                pang_balance,
            }) => {
                tracing::debug!(
                    fee,
                    days = caddie.days_left(self.clock.now()),
                    "caddie fee paid"
                );
                self.send(
                    framed,
                    &RetailCaddieHolidayPaid::Paid {
                        caddie_id: request.caddie_id,
                        pang: pang_balance,
                    },
                )
                .await
            }
            Ok(CaddieFeeOutcome::Refused) => self.send(framed, &refused).await,
            Err(error) => {
                tracing::warn!(?error, "caddie fee could not be paid");
                self.send(framed, &refused).await
            }
        }
    }

    /// Validates a `0x0158` request against its recipe: every recipe slot is named in order
    /// with the recipe's item (`channel.cpp:7010-7014`), the recipe is active and in its date
    /// window, the player has reached its level (`:7022`), and the grant is drawn or fixed
    /// (`:7077-7120`).
    fn magic_box_exchange(
        &self,
        request: &RetailMagicBoxExchange,
        player_level: u8,
    ) -> Option<MagicBoxExchange> {
        if !(1..=MAX_MAGIC_BOX_EXCHANGES).contains(&request.exchanges) {
            return None;
        }
        let recipe = self.catalog.magic_box_recipe(request.recipe)?;
        let now = i64::from(unix_seconds(self.clock.now()));
        if !recipe.active || !recipe.available_at(now) || u32::from(player_level) < recipe.level {
            return None;
        }
        let wanted: Vec<_> = recipe
            .ingredients
            .iter()
            .filter(|(type_id, _)| *type_id != 0)
            .collect();
        if wanted.len() != request.ingredients.len() {
            return None;
        }
        let mut ingredients = Vec::with_capacity(wanted.len());
        for (&(type_id, quantity), named) in wanted.into_iter().zip(&request.ingredients) {
            if named.type_id != type_id || quantity == 0 {
                return None;
            }
            ingredients.push(MagicBoxIngredient {
                inventory_id: InventoryItemId::new(i64::from(named.inventory_id)).ok()?,
                type_id,
                quantity: quantity.checked_mul(request.exchanges)?,
            });
        }
        let (grant_type, grant_quantity) = if recipe.random_box == 0 {
            (
                recipe.receive.0,
                recipe.receive.1.checked_mul(request.exchanges)?,
            )
        } else {
            // A random recipe draws once however many times it runs, as the reference does.
            weighted_draw(
                &self.catalog.magic_box_draws(recipe.random_box),
                OsRng.next_u64(),
            )?
        };
        let grant = *self.catalog.item_definition(ItemTypeId::new(grant_type))?;
        Some(MagicBoxExchange {
            recipe: recipe.sequence,
            exchanges: request.exchanges,
            ingredients,
            grant,
            grant_quantity,
        })
    }

    /// Handles `0x0158`: the item changes as `0x0216`, then `0x022F`; any refusal is
    /// `0x022F` with SuperSS-Dev's default error code and nothing changed.
    async fn handle_retail_magic_box(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        payload: &[u8],
    ) -> Result<(), GameRuntimeError> {
        let refused = RetailMagicBoxResult::Refused(RETAIL_MAGIC_BOX_FAILED);
        let Ok(request) = decode_packet_payload::<RetailMagicBoxExchange>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        ) else {
            return self.send(framed, &refused).await;
        };
        let Ok(snapshot) = self.repository.load_player_snapshot(account_id).await else {
            return self.send(framed, &refused).await;
        };
        let Some(exchange) = self.magic_box_exchange(&request, snapshot.profile.level().level)
        else {
            tracing::debug!(recipe = request.recipe, "magic box exchange refused");
            return self.send(framed, &refused).await;
        };
        let (removed, granted) = match self
            .repository
            .exchange_magic_box(account_id, exchange)
            .await
        {
            Ok(MagicBoxOutcome::Exchanged { removed, granted }) => (removed, granted),
            Ok(MagicBoxOutcome::Refused) => return self.send(framed, &refused).await,
            Err(error) => {
                tracing::warn!(?error, "magic box exchange could not be saved");
                return self.send(framed, &refused).await;
            }
        };
        let wire = |id: InventoryItemId| u32::try_from(id.get()).unwrap_or(0);
        let change = |item: &pangya_domain::InventoryQuantityChange| RetailStatusChange {
            type_id: item.type_id,
            id: wire(item.inventory_id),
            before: item.before,
            after: item.after,
            delta: i32::try_from(i64::from(item.after) - i64::from(item.before)).unwrap_or(0),
        };
        let mut changes: Vec<_> = removed.iter().map(change).collect();
        changes.push(change(&granted));
        self.send(
            framed,
            &RetailStatusUpdate {
                status_date_unix_time: unix_seconds(self.clock.now()),
                changes,
            },
        )
        .await?;
        self.send(
            framed,
            &RetailMagicBoxResult::Exchanged {
                recipe: request.recipe,
                type_id: granted.type_id,
                inventory_id: wire(granted.inventory_id),
                quantity: granted.after - granted.before,
                quantity_after: granted.after,
            },
        )
        .await?;
        // One exchange counts once, however many times the recipe ran (`channel.cpp:7228-7231`).
        self.advance_achievements(
            framed,
            account_id,
            BTreeMap::from([(achievements::counter::MAGIC_BOX_EXCHANGE, 1)]),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_follow_their_weights() {
        let draws = [(1, 1, 10), (2, 3, 0), (3, 1, 30)];
        assert_eq!(weighted_draw(&draws, 0), Some((1, 1)));
        assert_eq!(weighted_draw(&draws, 9), Some((1, 1)));
        assert_eq!(
            weighted_draw(&draws, 10),
            Some((3, 1)),
            "a zero weight is never drawn"
        );
        assert_eq!(weighted_draw(&draws, 39), Some((3, 1)));
        assert_eq!(weighted_draw(&draws, 40), Some((1, 1)), "the roll wraps");
        assert_eq!(weighted_draw(&[], 5), None);
        assert_eq!(weighted_draw(&[(1, 1, 0)], 5), None);
    }
}
