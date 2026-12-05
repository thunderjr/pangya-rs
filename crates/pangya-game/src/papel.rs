//! What a Papel play draws.
//!
//! Draw rules are SuperSS-Dev's `PapelShopSystem::dropBalls`/`dropBigBall`
//! (`Server Lib/Game Server/GAME/papel_shop_system.cpp:529-672`): one to five balls for Papel
//! Shuffle and ten for Big Papel (`papel_shop_system.hpp:23-28`), each an independent weighted
//! spin; a rare prize is always one unit and any other one to three; a prize that cannot stack
//! and is already owned is drawn again; each ball gets a colour 0–2. The prize table is
//! pangbox's U.S. default (`gameconfig/default.json:28-45`); SuperSS's own table is Japanese
//! and K4T's weights rare items above common ones.

use pangya_data::Catalog;
use pangya_domain::{ItemDefinition, ItemStacking, ItemTypeId};
use rand::RngCore;

/// Pang price of one Papel Shuffle (SuperSS `pangya_papel_shop_config.price_normal`; K4T
/// `PapelCoreSystem.cs:104`).
pub const PAPEL_PRICE: u64 = 900;
/// Pang price of one Big Papel (SuperSS `price_big`; K4T `PapelCoreSystem.cs:183`; pangbox
/// `conn.go:550`).
pub const BIG_PAPEL_PRICE: u64 = 10_000;
/// Papel coupons, any one of which pays a Papel Shuffle instead of Pang (SuperSS
/// `pangya_papel_shop_coupon`; K4T `BlackPapelData.json` `SupplyTypeID`s).
pub const PAPEL_COUPONS: [u32; 3] = [0x1a00_0028, 0x1a00_0029, 0x1a00_002a];

/// `(catalog id, weight, rarity)`; rarity 0 common, 1 cookie, 2 rare.
const PRIZES: &[(u32, u32, u8)] = &[
    (0x1800_0000, 100, 0), // Spin Mastery
    (0x1800_0001, 100, 0), // Curve Mastery
    (0x1800_0004, 180, 0), // Strength Boost (listed twice at 90)
    (0x1800_0008, 150, 0), // Tranquilizer
    (0x1800_0007, 150, 0), // Lucky Pangya
    (0x1a00_0029, 20, 0),  // Papel coupon
    (0x1800_0006, 20, 1),  // Silent Wind
    (0x1400_0001, 20, 1),  // Bomber Comet
    (0x1800_0009, 20, 1),  // Power Calipers
    (0x1400_0002, 20, 1),  // Blue Star Comet
    (0x1400_0003, 20, 1),  // Love Comet
    (0x1400_0005, 20, 1),  // Water Comet
    (0x1a00_0000, 35, 1),
    (0x1800_000a, 20, 1), // Dual Lucky Pangya
    (0x1800_000b, 20, 1), // Dual Tranquilizer
    (0x0814_4046, 2, 2),
];

/// Draw attempts allowed per ball before a play is refused; owned uniques are redrawn.
const MAX_ATTEMPTS: usize = 64;

/// One ball: what it grants and how it shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ball {
    /// The prize's catalog definition.
    pub definition: ItemDefinition,
    /// Units won.
    pub quantity: u32,
    /// Ball colour 0–2.
    pub color: u8,
    /// Prize rarity 0–2.
    pub rarity: u8,
}

/// Draws one play's balls: `balls` of them, or `None` when the table has nothing grantable.
///
/// `owned` says whether the player already holds an item; a unique prize already owned, or
/// already drawn in this play, is drawn again.
pub fn draw(
    catalog: &Catalog,
    balls: usize,
    owned: impl Fn(ItemTypeId) -> bool,
    rng: &mut impl RngCore,
) -> Option<Vec<Ball>> {
    let table: Vec<(ItemDefinition, u32, u8)> = PRIZES
        .iter()
        .filter_map(|(type_id, weight, rarity)| {
            let definition = *catalog.item_definition(ItemTypeId::new(*type_id))?;
            Some((definition, *weight, *rarity))
        })
        .collect();
    let total: u32 = table.iter().map(|(_, weight, _)| weight).sum();
    if total == 0 {
        return None;
    }
    let mut drawn: Vec<Ball> = Vec::with_capacity(balls);
    let mut attempts = 0;
    while drawn.len() < balls {
        attempts += 1;
        if attempts > balls * MAX_ATTEMPTS {
            return None;
        }
        let mut ticket = rng.next_u32() % total;
        let (definition, _, rarity) = *table.iter().find(|(_, weight, _)| {
            if ticket < *weight {
                true
            } else {
                ticket -= weight;
                false
            }
        })?;
        let unique = definition.stacking == ItemStacking::Unique;
        if unique
            && (owned(definition.type_id)
                || drawn
                    .iter()
                    .any(|ball| ball.definition.type_id == definition.type_id))
        {
            continue;
        }
        let quantity = if unique || rarity == 2 {
            1
        } else {
            1 + rng.next_u32() % 3
        };
        drawn.push(Ball {
            definition,
            quantity,
            color: u8::try_from(rng.next_u32() % 3).unwrap_or(0),
            rarity,
        });
    }
    Some(drawn)
}

/// How many balls one Papel Shuffle drops: one to five.
pub fn papel_balls(rng: &mut impl RngCore) -> usize {
    1 + (rng.next_u32() % 5) as usize
}

/// How many balls one Big Papel drops.
pub const BIG_PAPEL_BALLS: usize = 10;
