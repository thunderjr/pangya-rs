//! Previewing a publish before it ships.
//!
//! [`publish`](crate::publish) authors the client's shop tables from the overlay, and that only
//! reaches players once a worker has authored and staged the archive. This renders the same
//! decision ahead of time: for every row the authoring would touch, what the client draws today
//! (the published table the server loaded) against what it will draw once the pending overlay is
//! published — price, currency, listing, banners and sale window — and which shop tab the row
//! lands in, so the console can show a publish before anyone commits to it.
//!
//! *Before* is read from the published client row itself ([`CatalogRecord::client_shop`]), and
//! *after* is [`ShopOverlay::authored_offer`], the exact function the publish document is
//! rendered from, applied the way `scripts/author-client-iff.py` applies it: a row that is not an
//! offer is cleared to unlisted, and a banner or window the offer leaves unset keeps the row's
//! own.

use std::time::SystemTime;

use axum::{
    Json,
    extract::{Query, State},
    response::{IntoResponse as _, Response},
};
use pangya_data::{CatalogKind, ClientShopRow};
use pangya_domain::{ItemDefinition, ShopCurrency, ShopOverlay};
use serde::{Deserialize, Serialize};

use crate::{AdminError, AdminState, Operator};

/// Largest page the preview returns.
const MAX_ITEMS: usize = 500;

#[derive(Debug, Deserialize)]
pub(crate) struct PreviewQuery {
    q: Option<String>,
    /// `true` restricts to rows the publish would change.
    changed: Option<bool>,
    /// Restricts to one tab, by its name as reported.
    tab: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

/// A price and its currency.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
struct Price {
    amount: u64,
    currency: &'static str,
}

/// One side of a row: what the client draws.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
struct Side {
    /// Whether the client's shop lists the row.
    listed: bool,
    /// The price it shows, `null` when it is not listed for sale.
    price: Option<Price>,
    is_new: bool,
    is_hot: bool,
    /// RFC 3339 UTC, both or neither.
    sale_start: Option<String>,
    sale_end: Option<String>,
}

/// Where the client's shop files a row.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
struct Placement {
    /// The shop tab.
    tab: &'static str,
    /// The category inside it.
    category: &'static str,
    /// Whether this category was seen in a real client. The rest are filed by family, which is
    /// how the tab is chosen, but their category names are this server's.
    category_attested: bool,
}

#[derive(Serialize)]
struct PreviewRow {
    type_id: u32,
    type_id_hex: String,
    kind: &'static str,
    table: &'static str,
    name: Option<String>,
    icon: Option<String>,
    #[serde(flatten)]
    placement: Placement,
    before: Side,
    after: Side,
    /// Which fields differ: `listed`, `price`, `currency`, `is_new`, `is_hot`, `sale_window`.
    changes: Vec<&'static str>,
}

#[derive(Serialize, Default)]
struct Summary {
    /// Rows the publish would author.
    rows: usize,
    /// Rows it would change.
    changed: usize,
    /// Rows it would newly list.
    added: usize,
    /// Rows it would stop listing.
    removed: usize,
    /// Listed before and after, at a different price or currency.
    repriced: usize,
}

#[derive(Serialize)]
struct PreviewBody {
    overlay_revision: i64,
    summary: Summary,
    items: Vec<PreviewRow>,
}

fn rfc3339(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn currency_text(cookie: bool) -> &'static str {
    if cookie {
        ShopCurrency::Cookie.as_str()
    } else {
        ShopCurrency::Pang.as_str()
    }
}

/// What the client draws for a published row.
fn published(row: ClientShopRow) -> Side {
    Side {
        listed: row.listed(),
        price: row.listed().then_some(Price {
            amount: u64::from(row.price),
            currency: currency_text(row.cookie()),
        }),
        is_new: row.is_new(),
        is_hot: row.is_hot(),
        sale_start: row.window.map(|(start, _)| rfc3339(start)),
        sale_end: row.window.map(|(_, end)| rfc3339(end)),
    }
}

/// What the client will draw once the pending overlay is authored.
fn pending(row: ClientShopRow, overlay: &ShopOverlay, definition: ItemDefinition) -> Side {
    let Some(offer) = overlay.authored_offer(definition) else {
        // Not an offer: the authoring clears the row to unlisted at the sentinel price and
        // leaves its banners and window alone.
        return Side {
            listed: false,
            price: None,
            ..published(row)
        };
    };
    let window = offer.sale_window.or(row.window);
    Side {
        listed: offer.listed,
        price: offer.listed.then_some(Price {
            amount: offer.price,
            currency: offer.currency.as_str(),
        }),
        is_new: offer.is_new.unwrap_or(row.is_new()),
        is_hot: offer.is_hot.unwrap_or(row.is_hot()),
        sale_start: window.map(|(start, _)| rfc3339(start)),
        sale_end: window.map(|(_, end)| rfc3339(end)),
    }
}

fn changes(before: &Side, after: &Side) -> Vec<&'static str> {
    let mut changed = Vec::new();
    if before.listed != after.listed {
        changed.push("listed");
    }
    if before.price.map(|price| price.amount) != after.price.map(|price| price.amount) {
        changed.push("price");
    }
    if before.price.map(|price| price.currency) != after.price.map(|price| price.currency) {
        changed.push("currency");
    }
    if before.is_new != after.is_new {
        changed.push("is_new");
    }
    if before.is_hot != after.is_hot {
        changed.push("is_hot");
    }
    if (&before.sale_start, &before.sale_end) != (&after.sale_start, &after.sale_end) {
        changed.push("sale_window");
    }
    changed
}

/// The shop tab and category a row is filed under, by its family.
///
/// The tabs are the client's: Item, Clothes, Caddie, Mascot, Decoration and Card Holic
/// (`docs/SPEC_SHOP_COVERAGE.md`), plus the character tab. Four categories were seen in a real
/// client (`docs/evidence/REAL_CLIENT_SHOP_2026-08-09.md:33-38`): Clothes / Accessories,
/// Item / Club Sets, Item / Comet and Item / Active Items.
fn placement(kind: CatalogKind, type_id: u32) -> Placement {
    let place = |tab, category, category_attested| Placement {
        tab,
        category,
        category_attested,
    };
    match kind {
        CatalogKind::Character => place("Character", "Characters", false),
        CatalogKind::ClubSet => place("Item", "Club Sets", true),
        CatalogKind::Ball => place("Item", "Comet", true),
        // `Item.iff` rows tagged 0x18 are the active items (Spin Mastery is one).
        CatalogKind::Consumable if type_id >> 24 == 0x18 => place("Item", "Active Items", true),
        CatalogKind::Consumable => place("Item", "Items", false),
        CatalogKind::CharacterPart => place("Clothes", "Parts", false),
        CatalogKind::SetItem => place("Clothes", "Sets", false),
        CatalogKind::HairStyle => place("Clothes", "Hair", false),
        CatalogKind::AuxPart => place("Clothes", "Rings", false),
        CatalogKind::Caddie => place("Caddie", "Caddies", false),
        CatalogKind::CaddieItem => place("Caddie", "Caddie Items", false),
        CatalogKind::Mascot => place("Mascot", "Mascots", false),
        CatalogKind::Furniture => place("Decoration", "Furniture", false),
        CatalogKind::Skin => place("Decoration", "Skins", false),
        CatalogKind::Card => place("Card Holic", "Cards", false),
        _ => place("None", "None", false),
    }
}

/// `GET /shop/preview`
pub(crate) async fn preview(
    State(state): State<AdminState>,
    _operator: Operator,
    Query(query): Query<PreviewQuery>,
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

    let mut summary = Summary::default();
    let mut items = Vec::new();
    for (kind, record) in catalog.records() {
        let Some(table) = kind.authorable_client_table() else {
            continue;
        };
        let (Some(definition), Some(row)) = (record.definition().copied(), record.client_shop())
        else {
            continue;
        };
        let before = published(row);
        let after = pending(row, &overlay, definition);
        let changed = changes(&before, &after);
        summary.rows += 1;
        if !changed.is_empty() {
            summary.changed += 1;
        }
        match (before.listed, after.listed) {
            (false, true) => summary.added += 1,
            (true, false) => summary.removed += 1,
            (true, true) if changed.contains(&"price") || changed.contains(&"currency") => {
                summary.repriced += 1;
            }
            _ => {}
        }
        let placement = placement(kind, record.type_id.get());
        let wanted = query
            .changed
            .is_none_or(|wanted| wanted != changed.is_empty())
            && query
                .tab
                .as_deref()
                .is_none_or(|tab| tab.eq_ignore_ascii_case(placement.tab))
            && needle.as_ref().is_none_or(|needle| {
                record
                    .name()
                    .is_some_and(|name| name.to_lowercase().contains(needle))
                    || format!("{:08x}", record.type_id.get()).contains(needle)
            });
        if wanted {
            items.push(PreviewRow {
                type_id: record.type_id.get(),
                type_id_hex: format!("0x{:08x}", record.type_id.get()),
                kind: crate::catalog::kind_text(kind),
                table,
                name: record.name().map(str::to_owned),
                icon: record.icon().map(str::to_owned),
                placement,
                before,
                after,
                changes: changed,
            });
        }
    }
    let items = items.into_iter().skip(offset).take(limit).collect();
    Ok(Json(PreviewBody {
        overlay_revision: overlay.revision(),
        summary,
        items,
    })
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pangya_domain::{
        ItemCompatibility, ItemDurability, ItemKind, ItemSale, ItemStacking, ItemTypeId,
        ShopOverride,
    };
    use std::time::Duration;

    fn row(flag: u8, banner: u8) -> ClientShopRow {
        ClientShopRow {
            price: 6000,
            flag,
            banner,
            window: None,
        }
    }

    fn definition() -> ItemDefinition {
        ItemDefinition {
            type_id: ItemTypeId::new(0x1000_0001),
            kind: ItemKind::ClubSet,
            sale: ItemSale::Cookie(6000),
            stacking: ItemStacking::Unique,
            durability: ItemDurability::Nondurable,
            compatibility: ItemCompatibility::Any,
        }
    }

    fn overlay(entry: Option<ShopOverride>) -> ShopOverlay {
        ShopOverlay::new(1, entry.into_iter().collect())
    }

    fn entry() -> ShopOverride {
        ShopOverride {
            item_type_id: ItemTypeId::new(0x1000_0001),
            enabled: None,
            pang: None,
            currency: None,
            is_new: None,
            is_hot: None,
            listed: None,
            sale_window: None,
        }
    }

    #[test]
    fn a_retail_cash_row_republishes_in_pang_with_its_banners() {
        // A listed Cookie row with the Hot banner and no override: the publish keeps it listed
        // at its price, turns it to Pang, and keeps its banner.
        let before = published(row(0x21, 0x02));
        let after = pending(row(0x21, 0x02), &overlay(None), definition());
        assert_eq!(
            before.price,
            Some(Price {
                amount: 6000,
                currency: "cookie"
            })
        );
        assert_eq!(
            after.price,
            Some(Price {
                amount: 6000,
                currency: "pang"
            })
        );
        assert!(after.is_hot && !after.is_new);
        assert_eq!(changes(&before, &after), ["currency"]);
    }

    #[test]
    fn an_override_reprices_badges_and_windows_a_row() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let end = start + Duration::from_secs(3_600);
        let after = pending(
            row(0x20, 0),
            &overlay(Some(ShopOverride {
                pang: Some(250),
                is_new: Some(true),
                sale_window: Some((start, end)),
                ..entry()
            })),
            ItemDefinition {
                sale: ItemSale::Pang(6000),
                ..definition()
            },
        );
        let before = published(row(0x20, 0));
        assert_eq!(after.price.map(|price| price.amount), Some(250));
        assert!(after.is_new);
        assert_eq!(after.sale_start.as_deref(), Some("2027-01-15T08:00:00Z"));
        assert_eq!(changes(&before, &after), ["price", "is_new", "sale_window"]);
    }

    #[test]
    fn a_disabled_or_unlisted_row_leaves_the_shop() {
        let disabled = pending(
            row(0x20, 0),
            &overlay(Some(ShopOverride {
                enabled: Some(false),
                ..entry()
            })),
            definition(),
        );
        assert!(!disabled.listed && disabled.price.is_none());
        let unlisted = pending(
            row(0x20, 0),
            &overlay(Some(ShopOverride {
                listed: Some(false),
                ..entry()
            })),
            definition(),
        );
        assert!(!unlisted.listed);
        assert_eq!(
            changes(&published(row(0x20, 0)), &unlisted),
            ["listed", "price", "currency"]
        );
    }

    #[test]
    fn the_four_attested_categories_are_marked() {
        let attested = [
            placement(CatalogKind::ClubSet, 0x1000_0061),
            placement(CatalogKind::Ball, 0x1400_00c9),
            placement(CatalogKind::Consumable, 0x1800_0000),
        ];
        assert!(attested.iter().all(|place| place.category_attested));
        assert_eq!(attested[2].category, "Active Items");
        let filed = placement(CatalogKind::Consumable, 0x1a00_0264);
        assert_eq!((filed.tab, filed.category_attested), ("Item", false));
    }
}
