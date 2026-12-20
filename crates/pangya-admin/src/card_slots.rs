//! Card slots a part opens, set per part by the operator.
//!
//! The counts live in the client's own `Part.iff` (`character_slot`, `flag_caddie_card_slot`,
//! `npc_slot`), so an override is not live: it is stored here, rendered into the shop document's
//! `card_slots` array by [`publish`](crate::publish), authored into the table by
//! `scripts/author-client-iff.py`, and reaches players with the next client data publish. The
//! server reads the authored table back through `Catalog::part_card_slots`.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use pangya_data::{Catalog, CatalogKind};
use pangya_domain::{ItemTypeId, PartCardSlotOverride};
use serde::{Deserialize, Serialize};

use crate::{AdminError, AdminState, Operator, audit};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Counts {
    character: u8,
    caddie: u8,
    npc: u8,
}

#[derive(Serialize)]
pub(crate) struct SlotRow {
    type_id: u32,
    type_id_hex: String,
    name: Option<String>,
    icon: Option<String>,
    /// What the loaded client table says; `null` when the catalog cannot read it.
    retail: Option<Counts>,
    /// The operator's counts, published with the next client data publish; `null` for none.
    #[serde(rename = "override")]
    override_counts: Option<Counts>,
}

fn catalog(state: &AdminState) -> Result<&Catalog, AdminError> {
    state
        .catalog
        .as_ref()
        .ok_or(AdminError::Conflict("catalog_not_loaded"))
}

/// The part a path names, refused unless it is a `Part.iff` row.
fn part(catalog: &Catalog, type_id: u32) -> Result<ItemTypeId, AdminError> {
    let id = ItemTypeId::new(type_id);
    if type_id >> 26 != 2 || !catalog.contains(CatalogKind::CharacterPart, id) {
        return Err(AdminError::BadRequest("not_a_part"));
    }
    Ok(id)
}

fn row(catalog: &Catalog, type_id: ItemTypeId, override_counts: Option<Counts>) -> SlotRow {
    let record = catalog.record(CatalogKind::CharacterPart, type_id);
    SlotRow {
        type_id: type_id.get(),
        type_id_hex: format!("0x{:08x}", type_id.get()),
        name: record.and_then(|record| record.name()).map(str::to_owned),
        icon: record.and_then(|record| record.icon()).map(str::to_owned),
        retail: catalog.part_card_slots(type_id).map(|slots| Counts {
            character: u8::try_from(slots.character).unwrap_or(u8::MAX),
            caddie: u8::try_from(slots.caddie).unwrap_or(u8::MAX),
            npc: u8::try_from(slots.npc).unwrap_or(u8::MAX),
        }),
        override_counts,
    }
}

const fn counts(entry: &PartCardSlotOverride) -> Counts {
    Counts {
        character: entry.character,
        caddie: entry.caddie,
        npc: entry.npc,
    }
}

/// `GET /card-slots`: every override.
pub(crate) async fn list(
    State(state): State<AdminState>,
    _operator: Operator,
) -> Result<Json<Vec<SlotRow>>, AdminError> {
    let catalog = catalog(&state)?;
    let entries = state.repository.list_part_card_slots().await?;
    Ok(Json(
        entries
            .iter()
            .map(|entry| row(catalog, entry.item_type_id, Some(counts(entry))))
            .collect(),
    ))
}

/// `GET /card-slots/{type_id}`: one part's retail counts and override.
pub(crate) async fn read(
    State(state): State<AdminState>,
    _operator: Operator,
    Path(type_id): Path<u32>,
) -> Result<Json<SlotRow>, AdminError> {
    let catalog = catalog(&state)?;
    let id = part(catalog, type_id)?;
    let entries = state.repository.list_part_card_slots().await?;
    let current = entries.iter().find(|entry| entry.item_type_id == id);
    Ok(Json(row(catalog, id, current.map(counts))))
}

/// `PUT /card-slots/{type_id}`
pub(crate) async fn put(
    State(state): State<AdminState>,
    Operator(session): Operator,
    Path(type_id): Path<u32>,
    Json(body): Json<Counts>,
) -> Result<Json<SlotRow>, AdminError> {
    let catalog = catalog(&state)?;
    let id = part(catalog, type_id)?;
    let max = PartCardSlotOverride::MAX_SLOTS;
    if body.character > max || body.caddie > max || body.npc > max {
        return Err(AdminError::BadRequest("card_slots_out_of_range"));
    }
    let before = state
        .repository
        .list_part_card_slots()
        .await?
        .into_iter()
        .find(|entry| entry.item_type_id == id)
        .map(|entry| counts(&entry));
    state
        .repository
        .set_part_card_slots(
            session.account_id,
            PartCardSlotOverride {
                item_type_id: id,
                character: body.character,
                caddie: body.caddie,
                npc: body.npc,
            },
        )
        .await?;
    audit(
        &state,
        session.account_id,
        "shop.card_slots.set",
        None,
        &serde_json::json!({
            "type_id": format!("0x{type_id:08x}"),
            "before": before,
            "after": body,
        }),
    )
    .await?;
    Ok(Json(row(catalog, id, Some(body))))
}

/// `DELETE /card-slots/{type_id}`: back to the retail counts at the next publish.
pub(crate) async fn delete(
    State(state): State<AdminState>,
    Operator(session): Operator,
    Path(type_id): Path<u32>,
) -> Result<Response, AdminError> {
    let catalog = catalog(&state)?;
    let id = part(catalog, type_id)?;
    if !state.repository.clear_part_card_slots(id).await? {
        return Err(AdminError::NotFound);
    }
    audit(
        &state,
        session.account_id,
        "shop.card_slots.clear",
        None,
        &serde_json::json!({ "type_id": format!("0x{type_id:08x}") }),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
