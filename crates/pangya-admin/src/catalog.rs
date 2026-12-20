//! Catalog browsing.
//!
//! Read-only. The catalog is parsed once at startup from the client's own IFF tables into an
//! immutable `Arc`, and nothing here can change it — what an operator *can* change is the
//! shop overlay layered on top, which is a separate table and a separate endpoint.
//!
//! The important thing this surface communicates is the difference between the two. The
//! client renders shop names, prices and listing from its own tables inside the PAK; the
//! server decides what it charges and permits. Those can disagree, and an operator needs to
//! see when they do.

use axum::{
    Json,
    extract::{Query, State},
    response::{IntoResponse as _, Response},
};
use pangya_data::{Catalog, CatalogKind};
use pangya_domain::{ItemSale, ItemStacking};
use serde::{Deserialize, Serialize};

use crate::{AdminError, AdminState, Operator};

/// Largest page the catalog browser will return.
///
/// `Part.iff` alone holds 7,325 rows, so an unbounded listing would be a self-inflicted
/// denial of service on the operator's own browser.
const MAX_ITEMS: usize = 300;

#[derive(Debug, Deserialize)]
pub(crate) struct CatalogQuery {
    kind: Option<String>,
    q: Option<String>,
    /// `true` restricts to items the client sells, `false` to items it does not.
    sold: Option<bool>,
    limit: Option<usize>,
    offset: Option<usize>,
    /// Comma-separated decimal type ids: only these rows, so a page can name what it shows in
    /// one request.
    ids: Option<String>,
}

#[derive(Serialize)]
struct CatalogItem {
    type_id: u32,
    /// Hexadecimal spelling, because that is how every other document in this project writes
    /// a type id and a decimal one invites transcription errors.
    type_id_hex: String,
    kind: &'static str,
    /// The client's own display name, absent for a table that carries none.
    name: Option<String>,
    /// The client's own icon base name — a bare stem such as `club01_01`, with no directory and
    /// no extension. Absent for the roughly one row in ten that carries none.
    ///
    /// The server does not resolve this to a file and holds no artwork; it publishes the stem so
    /// an operator surface can pair a row with the icon the client would draw, if that surface
    /// has been given the converted assets. See the panel's `/icons` mount.
    icon: Option<String>,
    /// The price the client's tables carry, or `null` when the client does not sell it.
    client_pang: Option<u64>,
    /// The Cookie price the client's tables carry for a cash row, `null` otherwise.
    client_cookie: Option<u64>,
    max_stack: Option<u32>,
    /// Stats, slots and drive bonus, for families that add to a loadout.
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<crate::item_details::ItemDetails>,
}

#[derive(Serialize)]
struct CatalogMeta {
    /// SHA-256 over canonical declared manifest metadata, as recorded in
    /// `matches.catalog_sha256` and `economy_operations.catalog_sha256`.
    fingerprint: String,
    manifest_version: u32,
    /// Items the client's own tables mark for sale.
    sold_count: usize,
    tables: Vec<TableCount>,
}

#[derive(Serialize)]
struct TableCount {
    kind: &'static str,
    count: usize,
}

/// `GET /catalog`
pub(crate) async fn list(
    State(state): State<AdminState>,
    _operator: Operator,
    Query(query): Query<CatalogQuery>,
) -> Result<Response, AdminError> {
    let catalog = catalog(&state)?;
    let kind = query.kind.as_deref().map(parse_kind).transpose()?;
    let needle = query
        .q
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty());
    let ids = query.ids.as_deref().map(parse_ids).transpose()?;
    let limit = query.limit.unwrap_or(100).clamp(1, MAX_ITEMS);
    let overrides = state.repository.list_part_card_slots().await?;
    let offset = query.offset.unwrap_or(0);

    let items = catalog
        .records()
        .filter(|(family, _)| kind.is_none_or(|wanted| *family == wanted))
        .filter(|(_, record)| {
            ids.as_ref()
                .is_none_or(|ids| ids.contains(&record.type_id.get()))
        })
        .filter(|(_, record)| {
            let sold = matches!(
                record.definition().map(|definition| definition.sale),
                Some(ItemSale::Pang(_))
            );
            query.sold.is_none_or(|wanted| wanted == sold)
        })
        .filter(|(_, record)| match &needle {
            // Matching the hexadecimal spelling too, so pasting a type id out of a log or an
            // evidence document finds the row.
            Some(needle) => {
                record
                    .name()
                    .is_some_and(|name| name.to_lowercase().contains(needle))
                    || format!("{:08x}", record.type_id.get()).contains(needle)
            }
            None => true,
        })
        .skip(offset)
        .take(limit)
        .map(|(family, record)| {
            let definition = record.definition();
            CatalogItem {
                type_id: record.type_id.get(),
                type_id_hex: format!("0x{:08x}", record.type_id.get()),
                kind: kind_text(family),
                name: record.name().map(str::to_owned),
                icon: record.icon().map(str::to_owned),
                client_pang: definition.and_then(|definition| match definition.sale {
                    ItemSale::Pang(price) => Some(price),
                    ItemSale::NotSold | ItemSale::Cookie(_) => None,
                }),
                client_cookie: definition.and_then(|definition| match definition.sale {
                    ItemSale::Cookie(price) => Some(price),
                    ItemSale::NotSold | ItemSale::Pang(_) => None,
                }),
                max_stack: definition.and_then(|definition| match definition.stacking {
                    ItemStacking::Stackable { max_stack } => Some(max_stack),
                    ItemStacking::Unique => None,
                }),
                details: crate::item_details::item_details(
                    catalog,
                    family,
                    record.type_id,
                    &overrides,
                ),
            }
        })
        .collect::<Vec<_>>();

    Ok(Json(items).into_response())
}

/// `GET /catalog/meta`
pub(crate) async fn meta(
    State(state): State<AdminState>,
    _operator: Operator,
) -> Result<Response, AdminError> {
    let catalog = catalog(&state)?;
    let body = CatalogMeta {
        fingerprint: hex(catalog.fingerprint().as_bytes()),
        manifest_version: catalog.manifest_version(),
        sold_count: catalog.shop_offers().len(),
        tables: catalog
            .table_counts()
            .into_iter()
            .map(|(kind, count)| TableCount {
                kind: kind_text(kind),
                count,
            })
            .collect(),
    };
    Ok(Json(body).into_response())
}

/// Returns the loaded catalog, or a refusal explaining why there is none.
///
/// The catalog only exists when `[game]` is enabled. Saying so is more useful than an empty
/// list, which an operator would reasonably read as "the client sells nothing".
fn catalog(state: &AdminState) -> Result<&Catalog, AdminError> {
    state
        .catalog
        .as_ref()
        .ok_or(AdminError::Conflict("catalog_not_loaded"))
}

/// Parses the `ids` filter, at most one page of them.
fn parse_ids(value: &str) -> Result<std::collections::BTreeSet<u32>, AdminError> {
    let ids = value
        .split(',')
        .filter(|id| !id.trim().is_empty())
        .map(|id| id.trim().parse::<u32>())
        .collect::<Result<std::collections::BTreeSet<_>, _>>()
        .map_err(|_| AdminError::BadRequest("invalid_ids"))?;
    if ids.len() > MAX_ITEMS {
        return Err(AdminError::BadRequest("invalid_ids"));
    }
    Ok(ids)
}

fn parse_kind(value: &str) -> Result<CatalogKind, AdminError> {
    match value {
        "character" => Ok(CatalogKind::Character),
        "club_set" => Ok(CatalogKind::ClubSet),
        "ball" => Ok(CatalogKind::Ball),
        "consumable" => Ok(CatalogKind::Consumable),
        "character_part" => Ok(CatalogKind::CharacterPart),
        "course" => Ok(CatalogKind::Course),
        "caddie" => Ok(CatalogKind::Caddie),
        "caddie_item" => Ok(CatalogKind::CaddieItem),
        "mascot" => Ok(CatalogKind::Mascot),
        "card" => Ok(CatalogKind::Card),
        "furniture" => Ok(CatalogKind::Furniture),
        "skin" => Ok(CatalogKind::Skin),
        "hair_style" => Ok(CatalogKind::HairStyle),
        "set_item" => Ok(CatalogKind::SetItem),
        "enchant" => Ok(CatalogKind::Enchant),
        "quest_item" => Ok(CatalogKind::QuestItem),
        "quest_stuff" => Ok(CatalogKind::QuestStuff),
        "achievement" => Ok(CatalogKind::Achievement),
        "caddie_magic_box" => Ok(CatalogKind::CaddieMagicBox),
        "caddie_magic_box_random" => Ok(CatalogKind::CaddieMagicBoxRandom),
        "club_workshop_level_limit" => Ok(CatalogKind::ClubWorkshopLevelLimit),
        "club_workshop_level_prob" => Ok(CatalogKind::ClubWorkshopLevelProb),
        "club_workshop_rank_exp" => Ok(CatalogKind::ClubWorkshopRankExp),
        "cut_in_information" => Ok(CatalogKind::CutInInformation),
        "character_mastery" => Ok(CatalogKind::CharacterMastery),
        "point_shop" => Ok(CatalogKind::PointShop),
        "aux_part" => Ok(CatalogKind::AuxPart),
        "grand_prix_data" => Ok(CatalogKind::GrandPrixData),
        "grand_prix_condition_equip" => Ok(CatalogKind::GrandPrixConditionEquip),
        "grand_prix_rank_reward" => Ok(CatalogKind::GrandPrixRankReward),
        "grand_prix_special_hole" => Ok(CatalogKind::GrandPrixSpecialHole),
        "grand_prix_ai_optional_data" => Ok(CatalogKind::GrandPrixAiOptionalData),
        "level_up_prize" => Ok(CatalogKind::LevelUpPrize),
        "ability" => Ok(CatalogKind::Ability),
        "time_limit_item" => Ok(CatalogKind::TimeLimitItem),
        _ => Err(AdminError::BadRequest("invalid_kind")),
    }
}

pub(crate) const fn kind_text(value: CatalogKind) -> &'static str {
    match value {
        CatalogKind::Character => "character",
        CatalogKind::ClubSet => "club_set",
        CatalogKind::Ball => "ball",
        CatalogKind::Consumable => "consumable",
        CatalogKind::CharacterPart => "character_part",
        CatalogKind::Course => "course",
        CatalogKind::Caddie => "caddie",
        CatalogKind::CaddieItem => "caddie_item",
        CatalogKind::Mascot => "mascot",
        CatalogKind::Card => "card",
        CatalogKind::Furniture => "furniture",
        CatalogKind::Skin => "skin",
        CatalogKind::HairStyle => "hair_style",
        CatalogKind::SetItem => "set_item",
        CatalogKind::Enchant => "enchant",
        CatalogKind::QuestItem => "quest_item",
        CatalogKind::QuestStuff => "quest_stuff",
        CatalogKind::Achievement => "achievement",
        CatalogKind::CaddieMagicBox => "caddie_magic_box",
        CatalogKind::CaddieMagicBoxRandom => "caddie_magic_box_random",
        CatalogKind::ClubWorkshopLevelLimit => "club_workshop_level_limit",
        CatalogKind::ClubWorkshopLevelProb => "club_workshop_level_prob",
        CatalogKind::ClubWorkshopRankExp => "club_workshop_rank_exp",
        CatalogKind::CutInInformation => "cut_in_information",
        CatalogKind::CharacterMastery => "character_mastery",
        CatalogKind::PointShop => "point_shop",
        CatalogKind::AuxPart => "aux_part",
        CatalogKind::GrandPrixData => "grand_prix_data",
        CatalogKind::GrandPrixConditionEquip => "grand_prix_condition_equip",
        CatalogKind::GrandPrixRankReward => "grand_prix_rank_reward",
        CatalogKind::GrandPrixSpecialHole => "grand_prix_special_hole",
        CatalogKind::GrandPrixAiOptionalData => "grand_prix_ai_optional_data",
        CatalogKind::LevelUpPrize => "level_up_prize",
        CatalogKind::Ability => "ability",
        CatalogKind::TimeLimitItem => "time_limit_item",
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ids_filter_takes_decimal_ids_and_refuses_anything_else() {
        assert_eq!(
            parse_ids("67108864, 268435456,,").map(|ids| ids.into_iter().collect::<Vec<_>>()),
            Ok(vec![67_108_864, 268_435_456])
        );
        assert_eq!(
            parse_ids("0x10"),
            Err(AdminError::BadRequest("invalid_ids"))
        );
        let too_many = (0..=MAX_ITEMS).map(|id| id.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_ids(&too_many.join(",")),
            Err(AdminError::BadRequest("invalid_ids"))
        );
    }

    #[test]
    fn the_kind_vocabulary_is_closed_and_round_trips() {
        for name in [
            "character",
            "club_set",
            "ball",
            "consumable",
            "character_part",
            "course",
            // Added when the shop was widened past the original six.
            "caddie",
            "caddie_item",
            "mascot",
            "card",
            "furniture",
            "skin",
            "hair_style",
            "set_item",
            // Server-only tables: stat upgrade prices (#17) and daily quests (#8).
            "enchant",
            "quest_item",
            "quest_stuff",
            "achievement",
            // Cadie's Magic Box recipes and draws (#19).
            "caddie_magic_box",
            "caddie_magic_box_random",
            // Club workshop tables (#18).
            "club_workshop_level_limit",
            "club_workshop_level_prob",
            "club_workshop_rank_exp",
            // Cut-in animations (#25).
            "cut_in_information",
            // Character mastery steps (#17).
            "character_mastery",
            // Legacy Tiki shop offers (#20).
            "point_shop",
            // Rings and other aux parts (#25).
            "aux_part",
            // Grand Prix tables (#16).
            "grand_prix_data",
            "grand_prix_condition_equip",
            "grand_prix_rank_reward",
            "grand_prix_special_hole",
            "grand_prix_ai_optional_data",
            // Level-up prizes (#125).
            "level_up_prize",
            "ability",
            // Item buffs (#26).
            "time_limit_item",
        ] {
            let kind = parse_kind(name).expect("known kind");
            assert_eq!(kind_text(kind), name);
        }
        // Still-unparsed client tables. `addon_part` is the pointed one: it is excluded on
        // purpose because its type-id tags collide with Character and CharacterPart, so it must
        // not become accepted by someone widening this list mechanically.
        for name in ["addon_part", "club", "counter_item", ""] {
            assert_eq!(
                parse_kind(name),
                Err(AdminError::BadRequest("invalid_kind")),
                "a family the loader does not parse must be refused, not silently ignored"
            );
        }
    }

    #[test]
    fn the_fingerprint_renders_as_lowercase_hex() {
        assert_eq!(hex(&[0x00, 0x0f, 0xb3, 0xff]), "000fb3ff");
    }
}
