//! What a box gives.
//!
//! Draw rules are SuperSS-Dev's `BoxSystem::drawBox` (`Server Lib/Game Server/GAME/box_system.cpp:
//! 214-291`): one prize, a weighted spin over the box's active prizes; a prize that cannot be
//! duplicated is left out when the player already owns it; a "rare first" box spins only its rare
//! prizes until the player owns them all, then its common ones.
//!
//! The prize tables are operator data, read at startup from `data.box_table`: the only published
//! U.S. tables are K4T's (`Py_Game/Json/BoxRandomData.json`, GPL-3.0) and the SuperSS-Dev-Docker
//! seed (`dbinit/pangya_new_box*.sql`, no licence), neither of which this repository may copy
//! (`opensource-references/README.md`, "Licensing boundary"). `scripts/gen-box-table.py` writes
//! the file from a local SuperSS-Dev-Docker clone. Without a table every box is refused as
//! unknown.
//!
//! The format is line-based; `#` starts a comment and ids may be decimal or `0x` hex:
//!
//! ```text
//! box <type id> <opened type id or 0> <rare first: 0|1> <mail message...>
//! prize <type id> <weight> <quantity> <rarity 0-2> <duplicable: 0|1>
//! ```
//!
//! Each `prize` line belongs to the `box` line above it.

use std::collections::BTreeMap;

use pangya_data::Catalog;
use pangya_domain::{ItemDefinition, ItemStacking, ItemTypeId, MAX_MAIL_MESSAGE_BYTES};
use rand::RngCore;

/// The Spinning Cube, which needs a key (SuperSS `GAME/box_system.hpp:22-27`).
pub(crate) const SPINNING_CUBE: u32 = 0x1a00_015b;
/// The Spinning Cube's key.
pub(crate) const SPINNING_CUBE_KEY: u32 = 0x1a00_015c;
/// The Papel Box, which also gives thirty Spinning Cube keys (`box_system.hpp:29-30`;
/// SuperSS `GAME/channel.cpp:11930-11950`).
pub(crate) const PAPEL_BOX: u32 = 0x1a00_0208;
/// Keys the Papel Box gives.
pub(crate) const PAPEL_BOX_KEYS: u32 = 30;
/// The Pang Pouch, whose quantity is Pang credited on receipt; the mailbox cannot credit Pang,
/// so it is not drawn.
const PANG_POUCH: u32 = 0x1a00_0010;
/// Most prizes one box may list.
const MAX_PRIZES: usize = 1024;

/// One box.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoxDefinition {
    /// What opening it leaves behind, or 0.
    pub opened_type_id: u32,
    /// SuperSS `BOX_TYPE::ALL_RARE_OR_LUCKY_REWARD`.
    pub rare_first: bool,
    /// The prize mail's body.
    pub message: String,
    /// Prizes.
    pub prizes: Vec<BoxPrize>,
}

/// One prize row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BoxPrize {
    /// Catalog id.
    pub type_id: u32,
    /// Weight; SuperSS's lottery counts a weight of zero as 100 (`Game Server/UTIL/lottery.cpp:71`).
    pub weight: u32,
    /// Units.
    pub quantity: u32,
    /// 0 common, 1 rare, 2 super rare.
    pub rarity: u8,
    /// Whether it may be won again while owned.
    pub duplicable: bool,
}

/// Every box the server opens, by catalog id.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BoxTables(BTreeMap<u32, BoxDefinition>);

/// A malformed box table.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
#[error("box table line {line}: {reason}")]
pub struct BoxTableError {
    /// One-based line number.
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

fn flag(word: Option<&str>) -> Option<bool> {
    match word? {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

impl BoxTables {
    /// Parses a table in the format above.
    ///
    /// # Errors
    /// Names the first malformed line: an unknown keyword, a bad field, a prize before any box,
    /// a box listed twice, a box without prizes, or an over-long message.
    pub fn parse(text: &str) -> Result<Self, BoxTableError> {
        let mut boxes: BTreeMap<u32, BoxDefinition> = BTreeMap::new();
        let mut current: Option<(u32, usize)> = None;
        let close = |boxes: &BTreeMap<u32, BoxDefinition>, current: Option<(u32, usize)>| {
            current.map_or(Ok(()), |(type_id, line)| {
                if boxes
                    .get(&type_id)
                    .is_some_and(|box_| box_.prizes.is_empty())
                {
                    Err(BoxTableError {
                        line,
                        reason: "box has no prizes",
                    })
                } else {
                    Ok(())
                }
            })
        };
        for (index, raw) in text.lines().enumerate() {
            let line = index + 1;
            let content = raw.split('#').next().unwrap_or("").trim();
            if content.is_empty() {
                continue;
            }
            let error = |reason| BoxTableError { line, reason };
            let mut words = content.split_whitespace();
            match words.next() {
                Some("box") => {
                    close(&boxes, current)?;
                    let type_id = number::<u32>(words.next()).ok_or(error("bad box id"))?;
                    let opened_type_id =
                        number::<u32>(words.next()).ok_or(error("bad opened id"))?;
                    let rare_first = flag(words.next()).ok_or(error("bad rare-first flag"))?;
                    let message = words.collect::<Vec<_>>().join(" ");
                    if message.is_empty()
                        || message.len() > MAX_MAIL_MESSAGE_BYTES
                        || !message.is_ascii()
                    {
                        return Err(error("message must be 1-512 ASCII bytes"));
                    }
                    let definition = BoxDefinition {
                        opened_type_id,
                        rare_first,
                        message,
                        prizes: Vec::new(),
                    };
                    if boxes.insert(type_id, definition).is_some() {
                        return Err(error("box listed twice"));
                    }
                    current = Some((type_id, line));
                }
                Some("prize") => {
                    let (type_id, _) = current.ok_or(error("prize before any box"))?;
                    let prize = BoxPrize {
                        type_id: number(words.next()).ok_or(error("bad prize id"))?,
                        weight: number(words.next()).ok_or(error("bad weight"))?,
                        quantity: number(words.next())
                            .filter(|quantity| *quantity > 0)
                            .ok_or(error("bad quantity"))?,
                        rarity: number(words.next())
                            .filter(|rarity| *rarity <= 2)
                            .ok_or(error("bad rarity"))?,
                        duplicable: flag(words.next()).ok_or(error("bad duplicable flag"))?,
                    };
                    if words.next().is_some() {
                        return Err(error("trailing fields"));
                    }
                    let prizes = &mut boxes
                        .get_mut(&type_id)
                        .ok_or(error("prize before any box"))?
                        .prizes;
                    if prizes.len() == MAX_PRIZES {
                        return Err(error("too many prizes"));
                    }
                    prizes.push(prize);
                }
                _ => return Err(error("expected `box` or `prize`")),
            }
        }
        close(&boxes, current)?;
        Ok(Self(boxes))
    }

    /// The box with this catalog id.
    #[must_use]
    pub fn find(&self, type_id: u32) -> Option<&BoxDefinition> {
        self.0.get(&type_id)
    }

    /// How many boxes the table holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the table holds no box.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A drawn prize.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Prize {
    /// Catalog id.
    pub type_id: ItemTypeId,
    /// Units.
    pub quantity: u32,
}

/// Draws one prize, or `None` when nothing in the box can be won.
///
/// Only prizes this server can deliver enter the spin: ones the catalog knows, in a quantity
/// its stack holds. A unique prize is one unit; SuperSS turns a timed mascot's quantity into
/// days (`channel.cpp:12148-12160`), which this inventory does not keep.
pub(crate) fn draw(
    catalog: &Catalog,
    definition: &BoxDefinition,
    owned: impl Fn(ItemTypeId) -> bool,
    rng: &mut impl RngCore,
) -> Option<Prize> {
    let eligible = |prize: &BoxPrize| -> Option<(Prize, u32)> {
        if prize.type_id == PANG_POUCH {
            return None;
        }
        let item: &ItemDefinition = catalog.item_definition(ItemTypeId::new(prize.type_id))?;
        let quantity = match item.stacking {
            ItemStacking::Unique => {
                if !prize.duplicable && owned(item.type_id) {
                    return None;
                }
                1
            }
            ItemStacking::Stackable { max_stack } => {
                if prize.quantity > max_stack {
                    return None;
                }
                prize.quantity
            }
        };
        let weight = if prize.weight == 0 { 100 } else { prize.weight };
        Some((
            Prize {
                type_id: item.type_id,
                quantity,
            },
            weight,
        ))
    };
    let pool_of = |wanted: &dyn Fn(&BoxPrize) -> bool| -> Vec<(Prize, u32)> {
        definition
            .prizes
            .iter()
            .filter(|prize| wanted(prize))
            .filter_map(eligible)
            .collect()
    };
    let mut pool = pool_of(&|prize| !definition.rare_first || prize.rarity != 0);
    if pool.is_empty() && definition.rare_first {
        pool = pool_of(&|prize| prize.rarity == 0);
    }
    let total: u64 = pool.iter().map(|(_, weight)| u64::from(*weight)).sum();
    if total == 0 {
        return None;
    }
    let mut ticket = rng.next_u64() % total;
    pool.into_iter().find_map(|(prize, weight)| {
        if ticket < u64::from(weight) {
            Some(prize)
        } else {
            ticket -= u64::from(weight);
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_parses_boxes_and_their_prizes() {
        let tables = BoxTables::parse(
            "# comment\n\
             box 0x1a00015b 0x1a000161 0 Openned Spinning Cube\n\
             prize 0x1a000033 800 1 0 0\n\
             prize 436207632 3 1000000 2 0 # pouch\n\
             box 1 0 1 Hi\n\
             prize 2 0 1 1 1\n",
        )
        .expect("parse");
        assert_eq!(tables.len(), 2);
        let cube = tables.find(SPINNING_CUBE).expect("cube");
        assert_eq!(cube.opened_type_id, 0x1a00_0161);
        assert_eq!(cube.message, "Openned Spinning Cube");
        assert_eq!(cube.prizes.len(), 2);
        assert_eq!(cube.prizes[1].quantity, 1_000_000);
        assert!(tables.find(1).expect("box").rare_first);
    }

    #[test]
    fn malformed_tables_name_the_line() {
        for (text, line) in [
            ("prize 1 1 1 0 0", 1),
            ("box 1 0 0 Hi\nbox 2 0 0 Hi\nprize 3 1 1 0 0", 1),
            ("box 1 0 0 Hi\nprize 3 1 0 0 0", 2),
            ("box 1 0 0 Hi\nprize 3 1 1 3 0", 2),
            ("box 1 0 2 Hi", 1),
            ("box 1 0 0", 1),
            ("crate 1", 1),
            ("box 1 0 0 Hi\nprize 3 1 1 0 0\nbox 1 0 0 Again", 3),
        ] {
            assert_eq!(
                BoxTables::parse(text).map_err(|error| error.line),
                Err(line),
                "{text}"
            );
        }
    }
}
