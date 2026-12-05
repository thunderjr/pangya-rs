//! Caddie roster and employment (issue #19).
//!
//! The roster (`0x0071`) and the handover's caddie block carry each caddie's employment, and the
//! two lifecycle requests follow SuperSS-Dev (`Game Server/GAME/channel.cpp:5675-5830`): `0x0039`
//! pays a monthly caddie's fee and is answered by `0x0093`, `0x006B` sets its holiday notice and
//! has no reply. Neither closes the session: a refusal is `0x0093 {1}`, a bad notice is ignored.

use super::*;
use pangya_domain::{CaddieFeeOutcome, InventoryItemId, OwnedCaddie};
use pangya_protocol::{RetailCaddieHolidayNotice, RetailCaddieHolidayPaid, RetailCaddieHolidayPay};

/// Client caddie lifecycle opcodes.
pub(crate) const RETAIL_CADDIE_OPCODES: [u16; 2] = [
    <RetailCaddieHolidayPay as DecodePacket>::OPCODE,
    <RetailCaddieHolidayNotice as DecodePacket>::OPCODE,
];

/// One owned caddie as the wire carries it at `now`.
pub(crate) fn retail_caddie(caddie: &OwnedCaddie, now: SystemTime) -> RetailCaddie {
    RetailCaddie {
        uid: u32::try_from(caddie.id.get()).unwrap_or(0),
        iff_id: caddie.type_id,
        parts_iff_id: 0,
        level: caddie.level,
        experience: caddie.experience,
        rent_flag: if caddie.monthly { 2 } else { 1 },
        days_left: caddie.days_left(now),
        parts_days_left: 0,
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
}
