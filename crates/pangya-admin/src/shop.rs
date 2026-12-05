//! The live shop overlay.
//!
//! The catalog is immutable and parsed once at startup, so this is the only way to change
//! what the server sells without a restart. Two things about it are worth stating plainly,
//! because getting either wrong produces a confusing player experience:
//!
//! *It changes what the server charges and permits, never what the client displays.* The
//! client renders shop names, prices and listing from its own IFF tables inside the PAK. An
//! item enabled here that the client does not list is purchasable by the protocol but not
//! reachable through the client's shop UI; a price changed here is charged, while the client
//! goes on showing its own. Both are surfaced in the response so the panel can flag them.
//!
//! *A write republishes immediately.* The game reads a `watch` snapshot rather than the
//! database, so the write path is responsible for pushing the new snapshot — and does so in
//! the same request, before answering.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use std::time::SystemTime;

use pangya_domain::{ItemDefinition, ItemTypeId, ShopCurrency, ShopOverride};
use serde::{Deserialize, Serialize};

use crate::{AdminError, AdminState, Operator, audit};

/// Largest page the overlay browser will return.
const MAX_ITEMS: usize = 300;

#[derive(Debug, Deserialize)]
pub(crate) struct ShopQuery {
    q: Option<String>,
    /// `true` restricts to items the server currently sells.
    offered: Option<bool>,
    /// `true` restricts to items whose server answer differs from the client's.
    drift: Option<bool>,
    limit: Option<usize>,
    offset: Option<usize>,
}

/// A price and the currency it is in, as the API reports one.
#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
struct Price {
    amount: u64,
    currency: &'static str,
}

fn price_of(definition: ItemDefinition) -> Option<Price> {
    definition.price().map(|(currency, amount)| Price {
        amount,
        currency: currency.as_str(),
    })
}

#[derive(Serialize)]
struct ShopRow {
    type_id: u32,
    type_id_hex: String,
    kind: &'static str,
    name: Option<String>,
    /// The client's own icon stem, for the same reason the catalog carries one.
    icon: Option<String>,
    /// What the client's own tables say, for comparison. `client_pang` is kept for older
    /// panels and is `null` for a Cookie row.
    client_pang: Option<u64>,
    client_price: Option<Price>,
    /// The override on this item, if any; each field `null` when it inherits.
    #[serde(rename = "override")]
    entry: Option<OverrideView>,
    override_enabled: Option<bool>,
    override_pang: Option<u64>,
    /// What the server will actually charge now. `null` means it will refuse to sell, which
    /// includes a row outside its sale window and every Cookie row (Cookie payments are not
    /// taken yet).
    effective_pang: Option<u64>,
    effective_price: Option<Price>,
    /// True when the server's answer differs from the client's own tables.
    ///
    /// Computed here rather than in the panel so one definition of "drift" exists.
    drift: bool,
}

/// One override as the API reports it.
#[derive(Serialize)]
struct OverrideView {
    enabled: Option<bool>,
    price: Option<u64>,
    currency: Option<&'static str>,
    is_new: Option<bool>,
    is_hot: Option<bool>,
    listed: Option<bool>,
    sale_start: Option<String>,
    sale_end: Option<String>,
}

fn rfc3339(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

impl From<&ShopOverride> for OverrideView {
    fn from(entry: &ShopOverride) -> Self {
        Self {
            enabled: entry.enabled,
            price: entry.pang,
            currency: entry.currency.map(ShopCurrency::as_str),
            is_new: entry.is_new,
            is_hot: entry.is_hot,
            listed: entry.listed,
            sale_start: entry.sale_window.map(|(start, _)| rfc3339(start)),
            sale_end: entry.sale_window.map(|(_, end)| rfc3339(end)),
        }
    }
}

#[derive(Serialize)]
struct ShopBody {
    revision: i64,
    override_count: usize,
    items: Vec<ShopRow>,
}

/// `GET /shop`
pub(crate) async fn list(
    State(state): State<AdminState>,
    _operator: Operator,
    Query(query): Query<ShopQuery>,
) -> Result<Response, AdminError> {
    let catalog = state
        .catalog
        .as_ref()
        .ok_or(AdminError::Conflict("catalog_not_loaded"))?;
    let overlay = state.repository.load_shop_overlay().await?;
    let needle = query
        .q
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty());
    let limit = query.limit.unwrap_or(100).clamp(1, MAX_ITEMS);
    let offset = query.offset.unwrap_or(0);
    let now = SystemTime::now();

    let items = catalog
        .records()
        .filter_map(|(kind, record)| {
            let definition = record.definition().copied()?;
            let client_price = price_of(definition);
            let entry = overlay.get(definition.type_id);
            // The server trades Pang only, so a resolved Cookie row is not something it sells.
            let effective_price = overlay
                .resolve_at(definition, now)
                .and_then(price_of)
                .filter(|price| price.currency == ShopCurrency::Pang.as_str());
            Some(ShopRow {
                type_id: definition.type_id.get(),
                type_id_hex: format!("0x{:08x}", definition.type_id.get()),
                kind: crate::catalog::kind_text(kind),
                name: record.name().map(str::to_owned),
                icon: record.icon().map(str::to_owned),
                client_pang: definition.pang_price(),
                client_price,
                entry: entry.map(OverrideView::from),
                override_enabled: entry.and_then(|entry| entry.enabled),
                override_pang: entry.and_then(|entry| entry.pang),
                effective_pang: effective_price.map(|price| price.amount),
                effective_price,
                drift: effective_price != client_price,
            })
        })
        .filter(|row| {
            query
                .offered
                .is_none_or(|wanted| wanted == row.effective_price.is_some())
        })
        .filter(|row| query.drift.is_none_or(|wanted| wanted == row.drift))
        .filter(|row| match &needle {
            Some(needle) => {
                row.name
                    .as_ref()
                    .is_some_and(|name| name.to_lowercase().contains(needle))
                    || format!("{:08x}", row.type_id).contains(needle)
            }
            None => true,
        })
        .skip(offset)
        .take(limit)
        .collect::<Vec<_>>();

    Ok(Json(ShopBody {
        revision: overlay.revision(),
        override_count: overlay.len(),
        items,
    })
    .into_response())
}

/// `PUT /shop/{type_id}` body. Every field is optional; an absent or `null` field inherits the
/// client's own value. `pang` is the older name for `price` and is accepted when `price` is not
/// given.
#[derive(Debug, Deserialize)]
pub(crate) struct OverrideBody {
    enabled: Option<bool>,
    price: Option<u64>,
    pang: Option<u64>,
    currency: Option<String>,
    is_new: Option<bool>,
    is_hot: Option<bool>,
    listed: Option<bool>,
    /// RFC 3339; both ends or neither.
    sale_start: Option<String>,
    sale_end: Option<String>,
    note: Option<String>,
}

fn parse_time(value: &str) -> Result<SystemTime, AdminError> {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|time| SystemTime::from(time.with_timezone(&chrono::Utc)))
        .map_err(|_| AdminError::BadRequest("invalid_sale_window"))
}

impl OverrideBody {
    fn into_override(self, item_type_id: ItemTypeId) -> Result<ShopOverride, AdminError> {
        let price = self.price.or(self.pang);
        if price == Some(0) {
            // Zero is how the client's own tables spell "unavailable"; an override meaning
            // "free" would be indistinguishable from one meaning "not sold".
            return Err(AdminError::BadRequest("zero_price"));
        }
        let currency = self
            .currency
            .as_deref()
            .map(|text| ShopCurrency::parse(text).ok_or(AdminError::BadRequest("invalid_currency")))
            .transpose()?;
        let sale_window = match (self.sale_start.as_deref(), self.sale_end.as_deref()) {
            (None, None) => None,
            (Some(start), Some(end)) => {
                let (start, end) = (parse_time(start)?, parse_time(end)?);
                if start >= end {
                    return Err(AdminError::BadRequest("invalid_sale_window"));
                }
                Some((start, end))
            }
            _ => return Err(AdminError::BadRequest("invalid_sale_window")),
        };
        // A row drawn in the client's shop that the server refuses is the one state this
        // overlay exists to prevent, so listing a disabled row is refused outright.
        if self.listed == Some(true) && self.enabled == Some(false) {
            return Err(AdminError::BadRequest("listed_but_disabled"));
        }
        Ok(ShopOverride {
            item_type_id,
            enabled: self.enabled,
            pang: price,
            currency,
            is_new: self.is_new,
            is_hot: self.is_hot,
            listed: self.listed,
            sale_window,
        })
    }
}

/// `PUT /shop/{type_id}`
pub(crate) async fn put(
    State(state): State<AdminState>,
    Operator(session): Operator,
    Path(type_id): Path<u32>,
    Json(body): Json<OverrideBody>,
) -> Result<Response, AdminError> {
    let item_type_id = ItemTypeId::new(type_id);
    if let Some(note) = body.note.as_ref()
        && note.chars().count() > 200
    {
        return Err(AdminError::BadRequest("note_too_long"));
    }
    let note = body.note.clone();
    let entry = body.into_override(item_type_id)?;
    if entry.is_empty() {
        // Inheriting every field is what "no override" means, and the schema refuses it.
        return Err(AdminError::BadRequest("empty_override"));
    }
    // Refusing an unknown id here rather than storing a row that can never take effect: the
    // overlay resolves against the catalog, so an id the catalog lacks is inert.
    let catalog = state
        .catalog
        .as_ref()
        .ok_or(AdminError::Conflict("catalog_not_loaded"))?;
    if catalog.item_definition(item_type_id).is_none() {
        return Err(AdminError::NotFound);
    }

    let revision = state
        .repository
        .set_shop_override(session.account_id, entry, note.clone())
        .await?;
    republish(&state).await?;
    let view = OverrideView::from(&entry);
    audit(
        &state,
        session.account_id,
        "shop.override.set",
        None,
        &serde_json::json!({
            "type_id": format!("0x{type_id:08x}"),
            "enabled": view.enabled,
            "pang": view.price,
            "currency": view.currency,
            "is_new": view.is_new,
            "is_hot": view.is_hot,
            "listed": view.listed,
            "sale_start": view.sale_start,
            "sale_end": view.sale_end,
            "note": note,
            "revision": revision,
        }),
    )
    .await?;
    Ok(Json(serde_json::json!({ "revision": revision })).into_response())
}

/// `DELETE /shop/{type_id}`
pub(crate) async fn delete(
    State(state): State<AdminState>,
    Operator(session): Operator,
    Path(type_id): Path<u32>,
) -> Result<Response, AdminError> {
    let revision = state
        .repository
        .clear_shop_override(ItemTypeId::new(type_id))
        .await?;
    republish(&state).await?;
    audit(
        &state,
        session.account_id,
        "shop.override.clear",
        None,
        &serde_json::json!({ "type_id": format!("0x{type_id:08x}"), "revision": revision }),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Reloads the overlay and pushes it to every live game connection.
///
/// Done inside the request, before answering, so an operator who sees a success knows the
/// change is in effect rather than queued. A missing publisher means the game service is not
/// composed in this process, which is normal when `[game]` is disabled.
async fn republish(state: &AdminState) -> Result<(), AdminError> {
    let Some(publisher) = state.shop_overlay.as_ref() else {
        return Ok(());
    };
    let overlay = state.repository.load_shop_overlay().await?;
    // A send failure means every receiver is gone, which is not an operator error.
    let _ = publisher.send(overlay);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(json: serde_json::Value) -> OverrideBody {
        serde_json::from_value(json).expect("body")
    }

    #[test]
    fn a_full_body_becomes_an_override() {
        let entry = body(serde_json::json!({
            "price": 300,
            "currency": "cookie",
            "is_new": true,
            "listed": true,
            "sale_start": "2026-12-06T00:00:00Z",
            "sale_end": "2027-01-01T00:00:00+00:00",
        }))
        .into_override(ItemTypeId::new(7))
        .expect("valid");
        assert_eq!(entry.pang, Some(300));
        assert_eq!(entry.currency, Some(ShopCurrency::Cookie));
        assert_eq!(entry.is_new, Some(true));
        assert!(entry.sale_window.is_some());
        // `pang` is still accepted for older panels.
        let legacy = body(serde_json::json!({ "pang": 5 }))
            .into_override(ItemTypeId::new(7))
            .expect("legacy");
        assert_eq!(legacy.pang, Some(5));
    }

    #[test]
    fn invalid_bodies_are_refused_with_a_reason() {
        for (json, reason) in [
            (serde_json::json!({ "price": 0 }), "zero_price"),
            (
                serde_json::json!({ "currency": "points" }),
                "invalid_currency",
            ),
            (
                serde_json::json!({ "sale_start": "2026-12-06T00:00:00Z" }),
                "invalid_sale_window",
            ),
            (
                serde_json::json!({
                    "sale_start": "2027-01-01T00:00:00Z",
                    "sale_end": "2026-01-01T00:00:00Z",
                }),
                "invalid_sale_window",
            ),
            (
                serde_json::json!({ "sale_start": "tomorrow", "sale_end": "later" }),
                "invalid_sale_window",
            ),
            (
                serde_json::json!({ "listed": true, "enabled": false }),
                "listed_but_disabled",
            ),
        ] {
            assert_eq!(
                body(json.clone()).into_override(ItemTypeId::new(7)),
                Err(AdminError::BadRequest(reason)),
                "{json}"
            );
        }
    }
}
