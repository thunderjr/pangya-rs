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

use pangya_data::{CardInfo, CardKind, CardRarity, Catalog};
use pangya_domain::{ItemTypeId, SpecialCardEffect};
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

/// What using a special card does, from its `Card.iff` effect, following SuperSS
/// `channel::requestUseCardSpecial` (`GAME/channel.cpp:13125-13290`):
///
/// - effect 1 adds its amount of experience, effect 4 its amount of Pang;
/// - effect 17 adds a Pang draw from 100 to its amount;
/// - effects 2, 3, 5–16 and 18–34 run for the card's minutes (Pang %, experience %, stat
///   steps, wind, rain, treasure, club mastery and the rest).
///
/// `None` for an effect SuperSS does not know, an amount it would refuse, or a timed card
/// without a duration.
pub fn special_card_effect(info: &CardInfo, rng: &mut impl RngCore) -> Option<SpecialCardEffect> {
    let amount = info.effect_amount;
    match info.effect {
        1 if amount > 0 => Some(SpecialCardEffect::Experience(u32::from(amount))),
        4 if amount > 0 => Some(SpecialCardEffect::Pang(u32::from(amount))),
        17 if amount >= 100 => {
            let spread = u32::from(amount - 100) + 1;
            Some(SpecialCardEffect::Pang(100 + rng.next_u32() % spread))
        }
        2 | 3 | 5..=16 | 18..=34 if info.minutes > 0 => Some(SpecialCardEffect::Timed {
            effect: info.effect,
            amount,
            minutes: info.minutes,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod special_card_tests {
    use pangya_data::{CardInfo, CardKind, CardRarity};
    use pangya_domain::SpecialCardEffect;
    use rand::SeedableRng;
    use rand_chacha::ChaCha8Rng;

    use super::special_card_effect;

    fn card(effect: u16, effect_amount: u16, minutes: u16) -> CardInfo {
        CardInfo {
            kind: CardKind::Special,
            rarity: CardRarity::Normal,
            volume: 1,
            effect,
            effect_amount,
            minutes,
        }
    }

    #[test]
    fn experience_and_pang_cards_pay_their_amount() {
        let mut rng = ChaCha8Rng::seed_from_u64(1);
        assert_eq!(
            special_card_effect(&card(1, 25, 0), &mut rng),
            Some(SpecialCardEffect::Experience(25))
        );
        assert_eq!(
            special_card_effect(&card(4, 2000, 0), &mut rng),
            Some(SpecialCardEffect::Pang(2000))
        );
    }

    #[test]
    fn pang_draw_stays_between_one_hundred_and_the_amount() {
        let mut rng = ChaCha8Rng::seed_from_u64(7);
        for _ in 0..500 {
            let Some(SpecialCardEffect::Pang(pang)) =
                special_card_effect(&card(17, 3000, 0), &mut rng)
            else {
                panic!("a Pang draw");
            };
            assert!((100..=3000).contains(&pang));
        }
    }

    #[test]
    fn timed_cards_need_a_duration() {
        let mut rng = ChaCha8Rng::seed_from_u64(3);
        assert_eq!(
            special_card_effect(&card(2, 10, 120), &mut rng),
            Some(SpecialCardEffect::Timed {
                effect: 2,
                amount: 10,
                minutes: 120
            })
        );
        assert_eq!(special_card_effect(&card(3, 10, 0), &mut rng), None);
    }

    #[test]
    fn unknown_effects_and_empty_amounts_are_refused() {
        let mut rng = ChaCha8Rng::seed_from_u64(5);
        assert_eq!(special_card_effect(&card(0, 0, 0), &mut rng), None);
        assert_eq!(special_card_effect(&card(35, 1, 60), &mut rng), None);
        assert_eq!(special_card_effect(&card(1, 0, 0), &mut rng), None);
        assert_eq!(special_card_effect(&card(17, 99, 0), &mut rng), None);
    }
}

/// A caddie card that calms the wind for the player who wears it, from SuperSS
/// `Game::getPlayerWindFlag`/`initCardWindPlayer` (`GAME/game.cpp:869-930`). The flag is read
/// from the first caddie card in slots 5–8 of the equipped character with effect 3, 12, 13 or
/// 17, and lowers the zero-based strength the client is sent (`GAME/versus_base.cpp:235-240`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WindCard {
    /// No wind card.
    #[default]
    None,
    /// Effect 12: a 9 m wind blows 1 m less.
    Normal,
    /// Effect 3: every wind above 1 m blows 1 m less.
    Rare,
    /// Effect 17: a strong wind (6 m and up) blows 2 m less.
    SuperRare,
    /// Effect 13: a strong wind blows 2 m less, a weak one above 1 m 1 m less.
    Secret,
}

impl WindCard {
    /// The flag a caddie card's effect sets, if it is a wind effect.
    #[must_use]
    pub const fn from_caddie_effect(effect: u16) -> Self {
        match effect {
            3 => Self::Rare,
            12 => Self::Normal,
            13 => Self::Secret,
            17 => Self::SuperRare,
            _ => Self::None,
        }
    }

    /// How much this card takes off a zero-based wind strength (`0` is 1 m, `8` is 9 m).
    #[must_use]
    pub const fn reduction(self, strength: u8) -> u8 {
        match self {
            Self::Normal if strength == 8 => 1,
            Self::Rare if strength > 0 => 1,
            Self::SuperRare | Self::Secret if strength >= 5 => 2,
            Self::Secret if strength > 0 => 1,
            _ => 0,
        }
    }
}

/// The wind card a character's twelve card slots hold: the first card in the caddie slots
/// 5–8 that `caddie_effect` names as a caddie card with a wind effect.
pub fn wind_card(slots: &[u32], caddie_effect: impl Fn(u32) -> Option<u16>) -> WindCard {
    slots
        .iter()
        .skip(4)
        .take(4)
        .filter_map(|card| caddie_effect(*card))
        .map(WindCard::from_caddie_effect)
        .find(|card| *card != WindCard::None)
        .unwrap_or_default()
}

#[cfg(test)]
mod wind_card_tests {
    use super::{WindCard, wind_card};

    #[test]
    fn only_a_caddie_slot_card_with_a_wind_effect_counts() {
        let effect = |card: u32| {
            card.checked_sub(100)
                .and_then(|effect| u16::try_from(effect).ok())
        };
        let mut slots = [0_u32; 12];
        slots[0] = 113; // character slot: ignored
        slots[5] = 108; // caddie card, treasure effect
        slots[6] = 117; // caddie card, wind effect 17
        slots[9] = 103; // NPC slot: ignored
        assert_eq!(wind_card(&slots, effect), WindCard::SuperRare);
        slots[6] = 0;
        assert_eq!(wind_card(&slots, effect), WindCard::None);
    }

    #[test]
    fn each_wind_card_calms_the_winds_superss_names() {
        let cut = |card: WindCard| (0..=8).map(|wind| card.reduction(wind)).collect::<Vec<_>>();
        assert_eq!(cut(WindCard::None), [0; 9]);
        assert_eq!(cut(WindCard::Normal), [0, 0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(cut(WindCard::Rare), [0, 1, 1, 1, 1, 1, 1, 1, 1]);
        assert_eq!(cut(WindCard::SuperRare), [0, 0, 0, 0, 0, 2, 2, 2, 2]);
        assert_eq!(cut(WindCard::Secret), [0, 1, 1, 1, 1, 2, 2, 2, 2]);
    }

    #[test]
    fn only_the_four_wind_effects_are_wind_cards() {
        assert_eq!(WindCard::from_caddie_effect(13), WindCard::Secret);
        assert_eq!(WindCard::from_caddie_effect(8), WindCard::None);
    }
}
