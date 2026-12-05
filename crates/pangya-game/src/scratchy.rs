//! What a Scratchy card reveals.
//!
//! K4T's U.S. rules (`Py_Game/Functions/MiniGames/ScratchCardCoreSystem.cs:125-206`, table
//! `Py_Game/Json/ScratchCard.json`): one card of the first owned kind is spent; one prize is
//! drawn by weight; it is worth its table maximum one time in ten and one unit otherwise. K4T's
//! "two prizes" branch tests a generator seeded with a constant (`new Random(0x64).Next() < 10`,
//! `:153-160`), so it never fires and a card always reveals one prize. A unique prize the player
//! already owns is drawn again, as Papel does, instead of K4T's failing grant (`:183-186`).

use pangya_data::Catalog;
use pangya_domain::{ItemDefinition, ItemStacking, ItemTypeId};
use rand::RngCore;

/// Scratchy cards, in the order K4T tries them (`ScratchCard.json` `SupplyTypeID`..`4`).
pub const SCRATCHY_CARDS: [u32; 4] = [0x1a00_00a3, 0x1a00_0030, 0x1a00_0033, 0x1a00_0034];

/// `(catalog id, most units, rarity, weight)` from `ScratchCard.json`; rarity is its `TypeRare`.
const PRIZES: &[(u32, u32, u8, u32)] = &[
    (0x1800_000b, 1, 1, 20),
    (0x1800_000a, 1, 1, 20),
    (0x1800_000e, 1, 1, 20),
    (0x1800_0009, 1, 1, 20),
    (0x1800_0006, 5, 1, 20),
    (0x1a00_0272, 1, 2, 20),
    (0x080e_2800, 1, 2, 5),
    (0x2440_2013, 1, 2, 10), // listed twice at 5
    (0x2440_e009, 1, 2, 5),
    (0x2440_a00f, 1, 2, 5),
];

/// Draws allowed before a play is refused; owned uniques are redrawn.
const MAX_ATTEMPTS: usize = 64;

/// The prize one card reveals.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Prize {
    /// The prize's catalog definition.
    pub definition: ItemDefinition,
    /// Units won.
    pub quantity: u32,
    /// Table rarity, 1 or 2.
    pub rarity: u8,
}

/// Draws one card's prize, or `None` when nothing in the table can be granted.
pub fn draw(
    catalog: &Catalog,
    owned: impl Fn(ItemTypeId) -> bool,
    rng: &mut impl RngCore,
) -> Option<Prize> {
    let table: Vec<(ItemDefinition, u32, u8, u32)> = PRIZES
        .iter()
        .filter_map(|&(type_id, most, rarity, weight)| {
            let definition = *catalog.item_definition(ItemTypeId::new(type_id))?;
            Some((definition, most, rarity, weight))
        })
        .collect();
    let total: u32 = table.iter().map(|entry| entry.3).sum();
    if total == 0 {
        return None;
    }
    for _ in 0..MAX_ATTEMPTS {
        let mut ticket = rng.next_u32() % total;
        let &(definition, most, rarity, _) = table.iter().find(|entry| {
            if ticket < entry.3 {
                true
            } else {
                ticket -= entry.3;
                false
            }
        })?;
        let unique = definition.stacking == ItemStacking::Unique;
        if unique && owned(definition.type_id) {
            continue;
        }
        let quantity = if !unique && rng.next_u32() % 100 < 10 {
            most
        } else {
            1
        };
        return Some(Prize {
            definition,
            quantity,
            rarity,
        });
    }
    None
}
