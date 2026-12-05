//! What a card pack yields.
//!
//! Neither reference database ships its pack tables: SuperSS keeps pack contents in
//! `pangya_new_card_pack`/`pangya_new_cards` with no seed rows (`bk-squema-mysql.sql:2483-2516`).
//! K4T, written against the U.S. client, states them in code (`Py_Game/ItemList/CardList.cs:
//! 44-74,247-331`), so those rules are used here:
//!
//! - Pangya Card Pack #1–#4 draw three cards from book (volume) 1–4.
//! - The Gold, Silver, Bronze and Platinum tickets draw one card from every book.
//! - The Grand Prix and Fresh Up! packs draw three cards of rarity Rare or better.
//! - Weights are Normal 100, Rare 6, Super Rare 2, Secret 1, or for the rare-only packs Rare 100,
//!   Super Rare 10, Secret 4; one pack never repeats a card (`SetCanDup(false)`, `:142`).
//!
//! Card boxes are not in K4T's table. SuperSS opens a box as three cards from the book its own
//! `Card.iff` row names (`GAME/card_system.cpp:109-143`); its box weights read uninitialised
//! memory, so the normal weights above stand in.

use pangya_data::{CardKind, CardRarity, Catalog};
use pangya_domain::ItemTypeId;
use rand::RngCore;

/// Which cards a pack draws from, how many, and how they are weighted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PackRule {
    pool: Pool,
    draws: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Pool {
    Volume(u16),
    All,
    RareOnly,
}

fn pack_rule(catalog: &Catalog, pack: ItemTypeId) -> Option<PackRule> {
    let info = catalog.card(pack)?;
    match info.kind {
        CardKind::BoxPack if info.volume > 0 => Some(PackRule {
            pool: Pool::Volume(info.volume),
            draws: 3,
        }),
        CardKind::Pack => {
            let (pool, draws) = match pack.get() {
                0x7cc0_0000 => (Pool::Volume(1), 3),
                0x7cc0_0004 => (Pool::Volume(2), 3),
                0x7cc0_0005 => (Pool::Volume(3), 3),
                0x7cc0_0007 => (Pool::Volume(4), 3),
                0x7cc0_0001 | 0x7cc0_0002 | 0x7cc0_0003 | 0x7cc0_0006 => (Pool::All, 1),
                0x7cc0_0008 | 0x7cc0_000a => (Pool::RareOnly, 3),
                _ => return None,
            };
            Some(PackRule { pool, draws })
        }
        _ => None,
    }
}

const fn weight(pool: Pool, rarity: CardRarity) -> u32 {
    match (pool, rarity) {
        (Pool::RareOnly, CardRarity::Normal) => 0,
        (Pool::RareOnly, CardRarity::Rare) => 100,
        (Pool::RareOnly, CardRarity::SuperRare) => 10,
        (Pool::RareOnly, CardRarity::Secret) => 4,
        (_, CardRarity::Normal) => 100,
        (_, CardRarity::Rare) => 6,
        (_, CardRarity::SuperRare) => 2,
        (_, CardRarity::Secret) => 1,
    }
}

/// Draws the cards one opening of `pack` yields, or `None` when `pack` is not an openable pack
/// this server knows, or its pool holds fewer cards than it draws.
pub fn draw_pack(
    catalog: &Catalog,
    pack: ItemTypeId,
    rng: &mut impl RngCore,
) -> Option<Vec<ItemTypeId>> {
    let rule = pack_rule(catalog, pack)?;
    let mut pool: Vec<(ItemTypeId, u32)> = catalog
        .drawable_cards()
        .filter(|(_, info)| match rule.pool {
            Pool::Volume(volume) => info.volume == volume,
            Pool::All | Pool::RareOnly => true,
        })
        .map(|(type_id, info)| (type_id, weight(rule.pool, info.rarity)))
        .filter(|(_, weight)| *weight > 0)
        .collect();
    if pool.len() < rule.draws {
        return None;
    }
    let mut drawn = Vec::with_capacity(rule.draws);
    for _ in 0..rule.draws {
        let total: u32 = pool.iter().map(|(_, weight)| weight).sum();
        let mut ticket = rng.next_u32() % total;
        let index = pool.iter().position(|(_, weight)| {
            if ticket < *weight {
                true
            } else {
                ticket -= weight;
                false
            }
        })?;
        drawn.push(pool.swap_remove(index).0);
    }
    Some(drawn)
}

/// Pang one card costs to give up in an exchange: Normal 1,000, Rare 2,000, Super Rare 5,000
/// (SuperSS `GAME/channel.cpp:12930`). Secret cards cannot be exchanged (`:12888`).
#[must_use]
pub const fn exchange_fee(rarity: CardRarity) -> Option<u64> {
    match rarity {
        CardRarity::Normal => Some(1_000),
        CardRarity::Rare => Some(2_000),
        CardRarity::SuperRare => Some(5_000),
        CardRarity::Secret => None,
    }
}

/// Draws the card a three-card exchange yields.
///
/// SuperSS (`GAME/card_system.cpp:339-376`) draws once from every card in books 1–5, adding
/// `3 × (rarity + 1) × 20` to the weight of each non-Normal card, where `rarity` is that of the
/// last card given up (`GAME/channel.cpp:12928`). Its base weights are per-card database values
/// the dump does not carry, so K4T's pack weights stand in for them.
pub fn draw_exchange(
    catalog: &Catalog,
    last_rarity: CardRarity,
    rng: &mut impl RngCore,
) -> Option<ItemTypeId> {
    let bonus = 3 * (last_rarity as u32 + 1) * 20;
    let pool: Vec<(ItemTypeId, u32)> = catalog
        .drawable_cards()
        .filter(|(_, info)| (1..=5).contains(&info.volume))
        .map(|(type_id, info)| {
            let base = weight(Pool::All, info.rarity);
            let weight = if info.rarity == CardRarity::Normal {
                base
            } else {
                base + bonus
            };
            (type_id, weight)
        })
        .collect();
    let total: u32 = pool.iter().map(|(_, weight)| weight).sum();
    if total == 0 {
        return None;
    }
    let mut ticket = rng.next_u32() % total;
    pool.into_iter().find_map(|(type_id, weight)| {
        if ticket < weight {
            Some(type_id)
        } else {
            ticket -= weight;
            None
        }
    })
}
