//! What a Scratchy card reveals.
//!
//! K4T's U.S. rules (`Py_Game/Functions/MiniGames/ScratchCardCoreSystem.cs:125-206`, table
//! `Py_Game/Json/ScratchCard.json`): one card of the first owned kind is spent; one prize is
//! drawn by weight; it is worth its table maximum one time in ten and one unit otherwise. K4T's
//! "two prizes" branch tests a generator seeded with a constant (`new Random(0x64).Next() < 10`,
//! `:153-160`), so it never fires and a card always reveals one prize. A unique prize the player
//! already owns is drawn again, as Papel does, instead of K4T's failing grant (`:183-186`).

//!
//! The cards and prize table are operator data, read at startup from `data.scratchy_table`:
//! the only published U.S. table is K4T's (`Py_Game/Json/ScratchCard.json`, GPL-3.0), which
//! this repository may not copy (`opensource-references/README.md`, "Licensing boundary").
//! `scripts/gen-scratchy-table.py` writes the file from a local K4T clone. Without a table
//! every play is refused. The format is line-based; `#` starts a comment and ids may be decimal
//! or `0x` hex:
//!
//! ```text
//! card <type id>                                   # one to four, in the order they are spent
//! prize <type id> <weight> <most units> <rarity 1|2>
//! ```

use pangya_data::Catalog;
use pangya_domain::{ItemDefinition, ItemStacking, ItemTypeId};
use rand::RngCore;

/// Most card kinds one table may name.
const MAX_CARDS: usize = 4;
/// Most prizes one table may list.
const MAX_PRIZES: usize = 1024;

/// One prize row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ScratchyPrize {
    type_id: u32,
    weight: u32,
    most: u32,
    rarity: u8,
}

/// The Scratchy cards and what they reveal.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScratchyTable {
    cards: Vec<u32>,
    prizes: Vec<ScratchyPrize>,
}

/// A malformed Scratchy table.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
#[error("scratchy table line {line}: {reason}")]
pub struct ScratchyTableError {
    /// One-based line number; `0` for the table as a whole.
    pub line: usize,
    /// What is wrong.
    pub reason: &'static str,
}

fn number<T: TryFrom<u64>>(word: Option<&str>) -> Option<T> {
    let word = word?;
    let value = match word.strip_prefix("0x").or_else(|| word.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok()?,
        None => word.parse().ok()?,
    };
    T::try_from(value).ok()
}

impl ScratchyTable {
    /// Parses a table in the format above.
    ///
    /// # Errors
    /// Names the first malformed line, or line `0` when no card or no prize is listed.
    pub fn parse(text: &str) -> Result<Self, ScratchyTableError> {
        let mut table = Self::default();
        for (index, raw) in text.lines().enumerate() {
            let line = index + 1;
            let content = raw.split('#').next().unwrap_or("").trim();
            if content.is_empty() {
                continue;
            }
            let error = |reason| ScratchyTableError { line, reason };
            let mut words = content.split_whitespace();
            match words.next() {
                Some("card") => {
                    let card = number::<u32>(words.next()).ok_or(error("bad card id"))?;
                    if table.cards.len() == MAX_CARDS || table.cards.contains(&card) {
                        return Err(error("too many or repeated cards"));
                    }
                    table.cards.push(card);
                }
                Some("prize") => {
                    let prize = ScratchyPrize {
                        type_id: number(words.next()).ok_or(error("bad prize id"))?,
                        weight: number(words.next())
                            .filter(|weight| *weight > 0)
                            .ok_or(error("bad weight"))?,
                        most: number(words.next())
                            .filter(|most| *most > 0)
                            .ok_or(error("bad quantity"))?,
                        rarity: number(words.next())
                            .filter(|rarity| (1..=2).contains(rarity))
                            .ok_or(error("bad rarity"))?,
                    };
                    if table.prizes.len() == MAX_PRIZES {
                        return Err(error("too many prizes"));
                    }
                    table.prizes.push(prize);
                }
                _ => return Err(error("expected `card` or `prize`")),
            }
            if words.next().is_some() {
                return Err(error("trailing fields"));
            }
        }
        if table.cards.is_empty() || table.prizes.is_empty() {
            return Err(ScratchyTableError {
                line: 0,
                reason: "a table needs a card and a prize",
            });
        }
        Ok(table)
    }

    /// Whether a table was loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    /// The cards in spending order, padded to four with the first (a repeat changes nothing).
    pub(crate) fn cards(&self) -> Option<[ItemTypeId; 4]> {
        let first = *self.cards.first()?;
        Some(std::array::from_fn(|index| {
            ItemTypeId::new(self.cards.get(index).copied().unwrap_or(first))
        }))
    }
}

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
pub(crate) fn draw(
    catalog: &Catalog,
    scratchy: &ScratchyTable,
    owned: impl Fn(ItemTypeId) -> bool,
    rng: &mut impl RngCore,
) -> Option<Prize> {
    let table: Vec<(ItemDefinition, u32, u8, u32)> = scratchy
        .prizes
        .iter()
        .filter_map(|prize| {
            let definition = *catalog.item_definition(ItemTypeId::new(prize.type_id))?;
            Some((definition, prize.most, prize.rarity, prize.weight))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_lists_cards_then_prizes() {
        let table = ScratchyTable::parse(
            "# comment\ncard 0x1a0000a3\ncard 436207664\nprize 0x1800000b 20 1 1\n",
        )
        .expect("parse");
        let cards = table.cards().expect("cards");
        assert_eq!(cards[0].get(), 0x1a00_00a3);
        assert_eq!(cards[1].get(), 0x1a00_0030);
        assert_eq!(cards[3].get(), 0x1a00_00a3, "padded with the first");
        for (text, line) in [
            ("prize 1 1 1 1", 0),
            ("card 1", 0),
            ("card 1\ncard 1", 2),
            ("card 1\nprize 1 0 1 1", 2),
            ("card 1\nprize 1 1 1 3", 2),
            ("card 1 2", 1),
            ("box 1", 1),
        ] {
            assert_eq!(
                ScratchyTable::parse(text).map_err(|error| error.line),
                Err(line),
                "{text}"
            );
        }
        assert!(ScratchyTable::default().cards().is_none());
    }
}
