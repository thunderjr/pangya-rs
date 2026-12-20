//! Caddie roster and employment (issue #19).
//!
//! The roster (`0x0071`) and the handover's caddie block carry each caddie's employment, and the
//! two lifecycle requests follow SuperSS-Dev (`Game Server/GAME/channel.cpp:5675-5830`): `0x0039`
//! pays a monthly caddie's fee and is answered by `0x0093`, `0x006B` sets its holiday notice and
//! has no reply. Neither closes the session: a refusal is `0x0093 {1}`, a bad notice is ignored.

use super::*;
use pangya_domain::{
    CaddieFeeOutcome, InventoryItemId, MagicBoxExchange, MagicBoxGrant, MagicBoxGranted,
    MagicBoxIngredient, MagicBoxOutcome, MagicBoxRefusal, OwnedCaddie,
};
use pangya_protocol::{
    RETAIL_MAGIC_BOX_ADD_FAILED, RETAIL_MAGIC_BOX_ALREADY_OWNED, RETAIL_MAGIC_BOX_EMPTY_BOX,
    RETAIL_MAGIC_BOX_EMPTY_SET, RETAIL_MAGIC_BOX_FAILED, RETAIL_MAGIC_BOX_INACTIVE,
    RETAIL_MAGIC_BOX_INGREDIENTS, RETAIL_MAGIC_BOX_LEVEL, RETAIL_MAGIC_BOX_NO_RECIPE,
    RETAIL_MAGIC_BOX_OUT_OF_DATE, RETAIL_MAGIC_BOX_TOO_MANY, RETAIL_MAGIC_BOX_UNKNOWN_RESULT,
    RETAIL_MAGIC_BOX_WRONG_INGREDIENT, RetailCaddieHolidayNotice, RetailCaddieHolidayPaid,
    RetailCaddieHolidayPay, RetailMagicBoxExchange, RetailMagicBoxResult,
};

/// Most times one Magic Box request may run its recipe. The client's spinner stops well below
/// this; the bound only keeps the quantity arithmetic small.
const MAX_MAGIC_BOX_EXCHANGES: u32 = 999;

/// Days a costume drawn from SuperSS's Hermes, Jester or Twilight box lasts when its own row
/// names none (`GAME/channel.cpp:7122-7140`, boxes 2-4 at `TYPE/pangya_game_st.h:79-81`).
const MAGIC_BOX_COSTUME_DAYS: u16 = 10;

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

    /// Validates a `0x0158` request against its recipe and works out what it grants, or the
    /// refusal code to send.
    ///
    /// The checks run in SuperSS-Dev's order with its codes (`channel.cpp:7004-7028`): the
    /// recipe exists, is active, is named with its own items, the player has its level, and it
    /// is in its date window. A random recipe draws once however many times it runs
    /// (`:7077-7120`); a drawn part that is timed lasts its days, ten for the three costume
    /// boxes without its own (`:7122-7140`). A set result is granted as its parts
    /// (`:7154-7171`).
    fn magic_box_exchange(
        &self,
        request: &RetailMagicBoxExchange,
        player_level: u8,
    ) -> Result<MagicBoxExchange, u32> {
        let recipe = self
            .catalog
            .magic_box_recipe(request.recipe)
            .ok_or(RETAIL_MAGIC_BOX_NO_RECIPE)?;
        if !recipe.active {
            return Err(RETAIL_MAGIC_BOX_INACTIVE);
        }
        let wanted: Vec<_> = recipe
            .ingredients
            .iter()
            .filter(|(type_id, _)| *type_id != 0)
            .collect();
        if wanted.len() != request.ingredients.len()
            || !(1..=MAX_MAGIC_BOX_EXCHANGES).contains(&request.exchanges)
        {
            return Err(RETAIL_MAGIC_BOX_WRONG_INGREDIENT);
        }
        let mut ingredients = Vec::with_capacity(wanted.len());
        for (&(type_id, quantity), named) in wanted.into_iter().zip(&request.ingredients) {
            if named.type_id != type_id || quantity == 0 {
                return Err(RETAIL_MAGIC_BOX_WRONG_INGREDIENT);
            }
            ingredients.push(MagicBoxIngredient {
                inventory_id: InventoryItemId::new(i64::from(named.inventory_id))
                    .map_err(|_| RETAIL_MAGIC_BOX_INGREDIENTS)?,
                type_id,
                quantity: quantity
                    .checked_mul(request.exchanges)
                    .ok_or(RETAIL_MAGIC_BOX_WRONG_INGREDIENT)?,
            });
        }
        if u32::from(player_level) < recipe.level {
            return Err(RETAIL_MAGIC_BOX_LEVEL);
        }
        let now = i64::from(unix_seconds(self.clock.now()));
        if !recipe.available_at(now) {
            return Err(RETAIL_MAGIC_BOX_OUT_OF_DATE);
        }
        let (result_type, result_quantity, days) = if recipe.random_box == 0 {
            (
                recipe.receive.0,
                recipe
                    .receive
                    .1
                    .checked_mul(request.exchanges)
                    .ok_or(RETAIL_MAGIC_BOX_FAILED)?,
                0,
            )
        } else {
            let draws = self.catalog.magic_box_draws(recipe.random_box);
            if draws.is_empty() {
                return Err(RETAIL_MAGIC_BOX_EMPTY_BOX);
            }
            let (type_id, quantity) =
                weighted_draw(&draws, OsRng.next_u64()).ok_or(RETAIL_MAGIC_BOX_FAILED)?;
            let days = self
                .catalog
                .shop_time_days(ItemTypeId::new(type_id))
                .map(u16::from)
                .unwrap_or(if (2..=4).contains(&recipe.random_box) {
                    MAGIC_BOX_COSTUME_DAYS
                } else {
                    0
                });
            (type_id, quantity, days)
        };
        let result = *self
            .catalog
            .item_definition(ItemTypeId::new(result_type))
            .ok_or(RETAIL_MAGIC_BOX_UNKNOWN_RESULT)?;
        let grants = if result.kind == ItemKind::SetItem {
            let contents = self
                .catalog
                .set_item_contents(result.type_id)
                .unwrap_or_default();
            let mut grants = Vec::with_capacity(contents.len());
            for (type_id, quantity) in contents {
                let Some(definition) = self.catalog.item_definition(ItemTypeId::new(type_id))
                else {
                    continue;
                };
                grants.push(MagicBoxGrant {
                    definition: *definition,
                    quantity: quantity.max(1),
                    days: 0,
                });
            }
            if grants.is_empty() {
                return Err(RETAIL_MAGIC_BOX_EMPTY_SET);
            }
            grants
        } else {
            vec![MagicBoxGrant {
                definition: result,
                quantity: result_quantity,
                days: if result.kind == ItemKind::CharacterPart {
                    days
                } else {
                    0
                },
            }]
        };
        Ok(MagicBoxExchange {
            recipe: recipe.sequence,
            exchanges: request.exchanges,
            ingredients,
            result_type_id: result.type_id.get(),
            grants,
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
        let refuse = |code| RetailMagicBoxResult::Refused(code);
        let request = match decode_packet_payload::<RetailMagicBoxExchange>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        ) {
            Ok(request) => request,
            // The decoder's one bound is the ingredient count (`channel.cpp:6993-6995`).
            Err(_) => return self.send(framed, &refuse(RETAIL_MAGIC_BOX_TOO_MANY)).await,
        };
        let Ok(snapshot) = self.repository.load_player_snapshot(account_id).await else {
            return self.send(framed, &refuse(RETAIL_MAGIC_BOX_FAILED)).await;
        };
        let exchange = match self.magic_box_exchange(&request, snapshot.profile.level().level) {
            Ok(exchange) => exchange,
            Err(code) => {
                tracing::debug!(recipe = request.recipe, code, "magic box exchange refused");
                return self.send(framed, &refuse(code)).await;
            }
        };
        let result_type_id = exchange.result_type_id;
        let is_set = exchange.grants.len() > 1
            || exchange
                .grants
                .first()
                .is_some_and(|grant| grant.definition.type_id.get() != result_type_id);
        let (removed, granted) = match self
            .repository
            .exchange_magic_box(account_id, exchange)
            .await
        {
            Ok(MagicBoxOutcome::Exchanged { removed, granted }) => (removed, granted),
            Ok(MagicBoxOutcome::Refused(reason)) => {
                let code = match reason {
                    MagicBoxRefusal::Ingredients => RETAIL_MAGIC_BOX_INGREDIENTS,
                    MagicBoxRefusal::AlreadyOwned => RETAIL_MAGIC_BOX_ALREADY_OWNED,
                    MagicBoxRefusal::DoesNotFit => RETAIL_MAGIC_BOX_ADD_FAILED,
                };
                return self.send(framed, &refuse(code)).await;
            }
            Err(error) => {
                tracing::warn!(?error, "magic box exchange could not be saved");
                return self.send(framed, &refuse(RETAIL_MAGIC_BOX_FAILED)).await;
            }
        };
        let wire = |id: InventoryItemId| u32::try_from(id.get()).unwrap_or(0);
        let change = |item: &pangya_domain::InventoryQuantityChange| RetailStatusChange {
            type_id: item.type_id,
            id: wire(item.inventory_id),
            before: item.before,
            after: item.after,
            delta: i32::try_from(i64::from(item.after) - i64::from(item.before)).unwrap_or(0),
            flag_time: 0,
        };
        // A timed row shows its end as `after` and its hours as the change, with `flag_time` 2
        // (`item_manager.cpp:3334-3359`).
        let now = self.clock.now();
        let timed = |row: &MagicBoxGranted| {
            row.expires_at.map(|ends| {
                let hours = ends
                    .duration_since(now)
                    .map_or(0, |left| left.as_secs().div_ceil(3_600));
                (unix_seconds(ends), u32::try_from(hours).unwrap_or(u32::MAX))
            })
        };
        let mut changes: Vec<_> = removed.iter().map(change).collect();
        for row in &granted {
            let mut line = change(&row.change);
            if let Some((ends, hours)) = timed(row) {
                line.after = ends;
                line.delta = i32::try_from(hours).unwrap_or(i32::MAX);
                line.flag_time = 2;
            }
            changes.push(line);
        }
        self.send(
            framed,
            &RetailStatusUpdate {
                status_date_unix_time: unix_seconds(now),
                changes,
            },
        )
        .await?;
        let first = granted
            .first()
            .ok_or(GameRuntimeError::EconomyPersistence)?;
        // A set is shown as the set, with its first part's id (`channel.cpp:7192-7195`).
        let result = match (is_set, timed(first)) {
            (true, _) => RetailMagicBoxResult::Exchanged {
                recipe: request.recipe,
                type_id: result_type_id,
                inventory_id: wire(first.change.inventory_id),
                quantity: 1,
                quantity_after: 1,
                flag_time: 0,
            },
            (false, Some((ends, _))) => RetailMagicBoxResult::Exchanged {
                recipe: request.recipe,
                type_id: first.change.type_id,
                inventory_id: wire(first.change.inventory_id),
                quantity: 1,
                quantity_after: ends,
                flag_time: 2,
            },
            (false, None) => RetailMagicBoxResult::Exchanged {
                recipe: request.recipe,
                type_id: first.change.type_id,
                inventory_id: wire(first.change.inventory_id),
                quantity: first.change.after - first.change.before,
                quantity_after: first.change.after,
                flag_time: 0,
            },
        };
        self.send(framed, &result).await?;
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
