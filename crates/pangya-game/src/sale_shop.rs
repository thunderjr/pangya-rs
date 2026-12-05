//! Player sale shops (issue #14): the per-room state SuperSS-Dev keeps in its
//! `PersonalShopManager` (`Server Lib/Game Server/GAME/personal_shop_manager.cpp`,
//! `GAME/personal_shop.cpp`).
//!
//! Shops live in the room actor, in memory, as in SuperSS: one per player, removed when the
//! player leaves the room. Refusal codes are SuperSS's, which go out as their low 16 bits for
//! its own errors and as the handler's raw fallback otherwise.

use std::collections::BTreeMap;

use pangya_domain::PlayerConnectionId;

/// The lounge, the only room mode with shops (SuperSS `RoomInfo::TIPO::LOUNGE`,
/// `TYPE/pangya_game_st.h:2360-2363`; `personal_shop_manager.cpp:297-300`).
pub(crate) const LOUNGE_MODE: u8 = 0x02;
/// Visitors one shop serves at once (SuperSS `LIMIT_VISIT_ON_SAME_TIME`, `personal_shop.hpp`).
const MAX_VISITORS: usize = 15;
/// Highest unit price (SuperSS `personal_shop.cpp:27-34`).
pub(crate) const MAX_UNIT_PRICE: u64 = 9_999_999;

const fn wire(code: u32) -> u32 {
    code & 0xffff
}

/// Refusal codes (SuperSS `personal_shop_manager.cpp`).
pub(crate) mod codes {
    use super::wire;

    pub(crate) const OPEN_NOT_LOUNGE: u32 = wire(52_001_001);
    pub(crate) const OPEN_TOO_MANY: u32 = wire(5_200_102);
    pub(crate) const CLOSE_NO_SHOP: u32 = wire(5_200_151);
    pub(crate) const RENAME_EMPTY: u32 = wire(5_200_201);
    pub(crate) const RENAME_TAKEN: u32 = wire(5_200_202);
    pub(crate) const RENAME_NO_SHOP: u32 = wire(5_200_203);
    pub(crate) const STOCK_NO_SHOP: u32 = wire(5_200_252);
    pub(crate) const STOCK_FAILED: u32 = 5_200_250;
    pub(crate) const VISITS_NO_SHOP: u32 = wire(5_200_301);
    pub(crate) const EARNINGS_NO_SHOP: u32 = wire(5_200_351);
    pub(crate) const CANCEL_NO_SHOP: u32 = wire(5_200_401);
    pub(crate) const VIEW_NO_SHOP: u32 = wire(5_200_452);
    pub(crate) const VIEW_FULL: u32 = wire(5_200_453);
    pub(crate) const VIEW_FAILED: u32 = 5_200_450;
    pub(crate) const LEAVE_NO_SHOP: u32 = wire(5_200_502);
    pub(crate) const LEAVE_FAILED: u32 = 5_200_500;
    pub(crate) const BUY_NO_SHOP: u32 = wire(5_200_552);
    pub(crate) const BUY_FAILED: u32 = 5_200_550;
}

/// One item on sale.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SaleShopItem {
    /// Slot in the shop.
    pub slot: u32,
    /// Catalog id.
    pub item_type_id: u32,
    /// The seller's inventory id.
    pub inventory_id: u32,
    /// Units on sale.
    pub quantity: u32,
    /// Pang per unit.
    pub price: u64,
}

/// One shop.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SaleShop {
    name: Vec<u8>,
    /// `false` while its owner edits it (SuperSS `OPEN_EDIT`), `true` once stocked (`OPEN`).
    open: bool,
    items: Vec<SaleShopItem>,
    visitors: Vec<PlayerConnectionId>,
    visits: u32,
    earnings: u64,
}

/// A shop request, from its owner or a visitor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SaleShopCommand {
    /// Open one's shop for editing (`0x0076`).
    OpenEdit,
    /// Finish editing without restocking (`0x0074`).
    CancelEdit,
    /// Close one's shop (`0x0075`).
    Close,
    /// Rename one's shop (`0x0079`).
    Rename(Vec<u8>),
    /// Stock one's shop and open it (`0x007C`); already checked against the inventory.
    Stock(Vec<SaleShopItem>),
    /// Browse the shop of the member with this account uid (`0x0077`).
    View(u32),
    /// Stop browsing that shop (`0x0078`).
    Leave(u32),
    /// Visits one's shop has had (`0x007A`).
    Visits,
    /// Pang one's shop has earned (`0x007B`).
    Earnings,
    /// Hold units of one item for a purchase (`0x007D`), before the sale is committed.
    Reserve {
        /// Owner account uid.
        owner_uid: u32,
        /// The item as the buyer saw it, with the units wanted.
        item: SaleShopItem,
    },
    /// The held units sold: credit the owner and tell the shop.
    Settle {
        /// Owner account uid.
        owner_uid: u32,
        /// The item, with the units sold.
        item: SaleShopItem,
        /// Pang the owner received.
        credit: u64,
        /// `1` item-family consumable, `3` anything else.
        kind: u8,
    },
    /// The sale failed: put the held units back.
    Release {
        /// Owner account uid.
        owner_uid: u32,
        /// The item, with the units held.
        item: SaleShopItem,
    },
}

/// What the requester gets back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SaleShopReply {
    /// The room was told; the requester hears it with everyone else.
    Announced,
    /// Refused with this code.
    Refused(u32),
    /// A shop's contents.
    Viewed {
        /// Owner nickname.
        owner_nickname: String,
        /// Owner account uid.
        owner_uid: u32,
        /// Shop name.
        name: Vec<u8>,
        /// Items on sale.
        items: Vec<SaleShopItem>,
    },
    /// Stopped browsing.
    Left,
    /// Visits since the shop opened.
    Visits(u32),
    /// Pang earned.
    Earnings(u64),
    /// The shop's stock, now open.
    Stocked(Vec<SaleShopItem>),
    /// Units held for a purchase.
    Reserved {
        /// Owner account uid.
        owner_uid: u32,
        /// The item with the units held, at the shop's price.
        item: SaleShopItem,
    },
    /// The sale or release was applied.
    Applied,
}

/// What one member hears about a sale.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SaleShopNotice {
    /// The shop's stock changed (`0x00ED`), to the owner and every visitor.
    Sold {
        /// Owner nickname.
        owner_nickname: String,
        /// Owner account uid.
        owner_uid: u32,
        /// The item, with the units sold.
        item: SaleShopItem,
        /// Whether the shop has nothing left.
        sold_out: bool,
    },
    /// The owner's side of the sale (`0x00EC`, removed).
    Paid {
        /// The item, with the units sold.
        item: SaleShopItem,
        /// Pang received.
        credit: u64,
        /// `1` item-family consumable, `3` anything else.
        kind: u8,
    },
}

/// What the whole room hears.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SaleShopAnnouncement {
    /// A shop opened for editing (`0x00E5`).
    EditOpened {
        /// Owner nickname.
        nickname: String,
        /// Owner account uid.
        uid: u32,
    },
    /// Editing finished (`0x00E3`).
    EditCancelled {
        /// Owner nickname.
        nickname: String,
    },
    /// A shop closed (`0x00E4`).
    Closed {
        /// Owner nickname.
        nickname: String,
        /// Owner account uid.
        uid: u32,
    },
    /// A shop was renamed (`0x00E8`).
    Renamed {
        /// New name.
        name: Vec<u8>,
        /// Owner account uid.
        uid: u32,
        /// Owner nickname.
        nickname: String,
    },
}

/// The requester as the shop logic needs it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ShopActor {
    pub connection_id: PlayerConnectionId,
    pub uid: u32,
    pub nickname: String,
}

/// A room member another member may address by account uid.
pub(crate) struct ShopMember<'a> {
    pub connection_id: PlayerConnectionId,
    pub uid: u32,
    pub nickname: &'a str,
}

/// Every shop in one room.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SaleShops(BTreeMap<PlayerConnectionId, SaleShop>);

impl SaleShops {
    /// Applies one listing request, without the sale notices. `members` resolves account uids;
    /// `lounge` and `capacity` are the room's mode check and size.
    #[cfg(test)]
    pub(crate) fn apply(
        &mut self,
        actor: &ShopActor,
        command: SaleShopCommand,
        lounge: bool,
        capacity: u8,
        members: &[ShopMember<'_>],
    ) -> (SaleShopReply, Option<SaleShopAnnouncement>) {
        let (reply, announcement, _) =
            self.apply_with_notices(actor, command, lounge, capacity, members);
        (reply, announcement)
    }

    /// As [`Self::apply`], also returning what individual members hear about a sale.
    pub(crate) fn apply_with_notices(
        &mut self,
        actor: &ShopActor,
        command: SaleShopCommand,
        lounge: bool,
        capacity: u8,
        members: &[ShopMember<'_>],
    ) -> (
        SaleShopReply,
        Option<SaleShopAnnouncement>,
        Vec<(PlayerConnectionId, SaleShopNotice)>,
    ) {
        match command {
            SaleShopCommand::Reserve { owner_uid, item } => (
                self.reserve(actor, owner_uid, item, members),
                None,
                Vec::new(),
            ),
            SaleShopCommand::Settle {
                owner_uid,
                item,
                credit,
                kind,
            } => {
                let notices = self.settle(owner_uid, item, credit, kind, members);
                (SaleShopReply::Applied, None, notices)
            }
            SaleShopCommand::Release { owner_uid, item } => {
                self.release(owner_uid, item, members);
                (SaleShopReply::Applied, None, Vec::new())
            }
            other => {
                let (reply, announcement) =
                    self.apply_listing(actor, other, lounge, capacity, members);
                (reply, announcement, Vec::new())
            }
        }
    }

    fn owner_of<'a>(members: &'a [ShopMember<'a>], uid: u32) -> Option<&'a ShopMember<'a>> {
        members.iter().find(|member| member.uid == uid)
    }

    /// Holds units for a purchase, as SuperSS checks them (`personal_shop.cpp:395-480`): the
    /// shop is open, the buyer is browsing it, the item is the one listed in that slot, and
    /// the units are in stock. A shop that runs out keeps going, as in SuperSS.
    fn reserve(
        &mut self,
        actor: &ShopActor,
        owner_uid: u32,
        wanted: SaleShopItem,
        members: &[ShopMember<'_>],
    ) -> SaleShopReply {
        let Some(shop) = Self::owner_of(members, owner_uid)
            .and_then(|owner| self.0.get_mut(&owner.connection_id))
        else {
            return SaleShopReply::Refused(codes::BUY_NO_SHOP);
        };
        let quantity = wanted.quantity.max(1);
        let listed = shop.items.iter().position(|item| {
            item.slot == wanted.slot
                && item.inventory_id == wanted.inventory_id
                && item.item_type_id == wanted.item_type_id
        });
        let (true, true, Some(index)) = (
            shop.open,
            shop.visitors.contains(&actor.connection_id),
            listed,
        ) else {
            return SaleShopReply::Refused(codes::BUY_FAILED);
        };
        if shop.items[index].quantity < quantity {
            return SaleShopReply::Refused(codes::BUY_FAILED);
        }
        let mut held = shop.items[index];
        held.quantity = quantity;
        shop.items[index].quantity -= quantity;
        if shop.items[index].quantity == 0 {
            shop.items.remove(index);
        }
        SaleShopReply::Reserved {
            owner_uid,
            item: held,
        }
    }

    fn settle(
        &mut self,
        owner_uid: u32,
        item: SaleShopItem,
        credit: u64,
        kind: u8,
        members: &[ShopMember<'_>],
    ) -> Vec<(PlayerConnectionId, SaleShopNotice)> {
        let Some(owner) = Self::owner_of(members, owner_uid) else {
            return Vec::new();
        };
        let Some(shop) = self.0.get_mut(&owner.connection_id) else {
            return Vec::new();
        };
        shop.earnings = shop.earnings.saturating_add(credit);
        let sold = SaleShopNotice::Sold {
            owner_nickname: owner.nickname.to_owned(),
            owner_uid,
            item,
            sold_out: shop.items.is_empty(),
        };
        let mut notices = vec![(
            owner.connection_id,
            SaleShopNotice::Paid { item, credit, kind },
        )];
        notices.push((owner.connection_id, sold.clone()));
        notices.extend(shop.visitors.iter().map(|visitor| (*visitor, sold.clone())));
        notices
    }

    fn release(&mut self, owner_uid: u32, item: SaleShopItem, members: &[ShopMember<'_>]) {
        let Some(shop) = Self::owner_of(members, owner_uid)
            .and_then(|owner| self.0.get_mut(&owner.connection_id))
        else {
            return;
        };
        match shop
            .items
            .iter_mut()
            .find(|listed| listed.slot == item.slot)
        {
            Some(listed) => listed.quantity = listed.quantity.saturating_add(item.quantity),
            None => {
                shop.items.push(item);
                shop.items.sort_by_key(|listed| listed.slot);
            }
        }
    }

    fn apply_listing(
        &mut self,
        actor: &ShopActor,
        command: SaleShopCommand,
        lounge: bool,
        capacity: u8,
        members: &[ShopMember<'_>],
    ) -> (SaleShopReply, Option<SaleShopAnnouncement>) {
        use SaleShopReply::Refused;
        match command {
            SaleShopCommand::OpenEdit => {
                if !lounge {
                    return (Refused(codes::OPEN_NOT_LOUNGE), None);
                }
                // SuperSS allows `max_player * 0.8` shops, and counts the caller's own one too
                // (`personal_shop_manager.cpp:312-315`).
                let limit = usize::from(capacity) * 4 / 5;
                if self.0.len() >= limit && !self.0.contains_key(&actor.connection_id) {
                    return (Refused(codes::OPEN_TOO_MANY), None);
                }
                self.0.entry(actor.connection_id).or_default().open = false;
                (
                    SaleShopReply::Announced,
                    Some(SaleShopAnnouncement::EditOpened {
                        nickname: actor.nickname.clone(),
                        uid: actor.uid,
                    }),
                )
            }
            SaleShopCommand::CancelEdit => {
                let Some(shop) = self.0.get_mut(&actor.connection_id) else {
                    return (Refused(codes::CANCEL_NO_SHOP), None);
                };
                shop.open = true;
                (
                    SaleShopReply::Announced,
                    Some(SaleShopAnnouncement::EditCancelled {
                        nickname: actor.nickname.clone(),
                    }),
                )
            }
            SaleShopCommand::Close => {
                if self.0.remove(&actor.connection_id).is_none() {
                    return (Refused(codes::CLOSE_NO_SHOP), None);
                }
                (
                    SaleShopReply::Announced,
                    Some(SaleShopAnnouncement::Closed {
                        nickname: actor.nickname.clone(),
                        uid: actor.uid,
                    }),
                )
            }
            SaleShopCommand::Rename(name) => {
                if name.is_empty() || name.contains(&0) {
                    return (Refused(codes::RENAME_EMPTY), None);
                }
                if self
                    .0
                    .iter()
                    .any(|(owner, shop)| *owner != actor.connection_id && shop.name == name)
                {
                    return (Refused(codes::RENAME_TAKEN), None);
                }
                let Some(shop) = self.0.get_mut(&actor.connection_id) else {
                    return (Refused(codes::RENAME_NO_SHOP), None);
                };
                shop.name.clone_from(&name);
                (
                    SaleShopReply::Announced,
                    Some(SaleShopAnnouncement::Renamed {
                        name,
                        uid: actor.uid,
                        nickname: actor.nickname.clone(),
                    }),
                )
            }
            SaleShopCommand::Stock(items) => {
                let Some(shop) = self.0.get_mut(&actor.connection_id) else {
                    return (Refused(codes::STOCK_NO_SHOP), None);
                };
                if items.is_empty() {
                    return (Refused(codes::STOCK_FAILED), None);
                }
                shop.items.clone_from(&items);
                shop.open = true;
                (SaleShopReply::Stocked(items), None)
            }
            SaleShopCommand::View(owner_uid) => {
                let Some(owner) = members.iter().find(|member| member.uid == owner_uid) else {
                    return (Refused(codes::VIEW_NO_SHOP), None);
                };
                let Some(shop) = self.0.get_mut(&owner.connection_id) else {
                    return (Refused(codes::VIEW_NO_SHOP), None);
                };
                if !shop.open
                    || shop.items.is_empty()
                    || shop.visitors.contains(&actor.connection_id)
                {
                    return (Refused(codes::VIEW_FAILED), None);
                }
                if shop.visitors.len() >= MAX_VISITORS {
                    return (Refused(codes::VIEW_FULL), None);
                }
                shop.visitors.push(actor.connection_id);
                shop.visits = shop.visits.saturating_add(1);
                (
                    SaleShopReply::Viewed {
                        owner_nickname: owner.nickname.to_owned(),
                        owner_uid,
                        name: shop.name.clone(),
                        items: shop.items.clone(),
                    },
                    None,
                )
            }
            SaleShopCommand::Leave(owner_uid) => {
                let shop = members
                    .iter()
                    .find(|member| member.uid == owner_uid)
                    .and_then(|owner| self.0.get_mut(&owner.connection_id));
                let Some(shop) = shop else {
                    return (Refused(codes::LEAVE_NO_SHOP), None);
                };
                let before = shop.visitors.len();
                shop.visitors
                    .retain(|visitor| *visitor != actor.connection_id);
                if shop.visitors.len() == before {
                    return (Refused(codes::LEAVE_FAILED), None);
                }
                (SaleShopReply::Left, None)
            }
            SaleShopCommand::Visits => match self.0.get(&actor.connection_id) {
                Some(shop) => (SaleShopReply::Visits(shop.visits), None),
                None => (Refused(codes::VISITS_NO_SHOP), None),
            },
            SaleShopCommand::Earnings => match self.0.get(&actor.connection_id) {
                Some(shop) => (SaleShopReply::Earnings(shop.earnings), None),
                None => (Refused(codes::EARNINGS_NO_SHOP), None),
            },
            // Handled by `apply_with_notices`.
            SaleShopCommand::Reserve { .. }
            | SaleShopCommand::Settle { .. }
            | SaleShopCommand::Release { .. } => (Refused(codes::BUY_FAILED), None),
        }
    }

    /// Drops a departing member's shop and their place in any shop's visitors. SuperSS drops
    /// the shop silently (`room.cpp:429-430`) but leaves a departed visitor listed.
    pub(crate) fn remove_member(&mut self, connection_id: PlayerConnectionId) {
        self.0.remove(&connection_id);
        for shop in self.0.values_mut() {
            shop.visitors.retain(|visitor| *visitor != connection_id);
        }
    }

    /// The sign over a member in the lounge: the shop's name once it is open, as SuperSS's
    /// `getPersonShop` reports it (`personal_shop_manager.cpp:247-272`).
    pub(crate) fn sign(&self, connection_id: PlayerConnectionId) -> Option<Vec<u8>> {
        self.0
            .get(&connection_id)
            .filter(|shop| shop.open)
            .map(|shop| shop.name.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: u64) -> PlayerConnectionId {
        PlayerConnectionId::new(value).unwrap_or_else(|_| unreachable!())
    }

    fn actor(value: u64) -> ShopActor {
        ShopActor {
            connection_id: id(value),
            uid: u32::try_from(value).unwrap_or(0) + 100,
            nickname: format!("player{value}"),
        }
    }

    fn item() -> SaleShopItem {
        SaleShopItem {
            slot: 0,
            item_type_id: 0x0800_0001,
            inventory_id: 7,
            quantity: 1,
            price: 500,
        }
    }

    #[test]
    fn a_shop_opens_in_the_lounge_stocks_is_browsed_and_closes() {
        let mut shops = SaleShops::default();
        let (seller, buyer) = (actor(1), actor(2));
        let members = [
            ShopMember {
                connection_id: seller.connection_id,
                uid: seller.uid,
                nickname: &seller.nickname,
            },
            ShopMember {
                connection_id: buyer.connection_id,
                uid: buyer.uid,
                nickname: &buyer.nickname,
            },
        ];
        let apply = |shops: &mut SaleShops, who: &ShopActor, command, lounge| {
            shops.apply(who, command, lounge, 10, &members)
        };
        assert_eq!(
            apply(&mut shops, &seller, SaleShopCommand::OpenEdit, false).0,
            SaleShopReply::Refused(codes::OPEN_NOT_LOUNGE)
        );
        assert!(matches!(
            apply(&mut shops, &seller, SaleShopCommand::OpenEdit, true),
            (
                SaleShopReply::Announced,
                Some(SaleShopAnnouncement::EditOpened { uid: 101, .. })
            )
        ));
        assert_eq!(
            shops.sign(seller.connection_id),
            None,
            "editing shows no sign"
        );
        assert_eq!(
            apply(&mut shops, &buyer, SaleShopCommand::View(101), true).0,
            SaleShopReply::Refused(codes::VIEW_FAILED),
            "not open yet"
        );
        assert!(matches!(
            apply(
                &mut shops,
                &seller,
                SaleShopCommand::Rename(b"Deals".to_vec()),
                true
            ),
            (
                SaleShopReply::Announced,
                Some(SaleShopAnnouncement::Renamed { .. })
            )
        ));
        assert_eq!(
            apply(
                &mut shops,
                &seller,
                SaleShopCommand::Stock(vec![item()]),
                true
            )
            .0,
            SaleShopReply::Stocked(vec![item()])
        );
        assert_eq!(shops.sign(seller.connection_id), Some(b"Deals".to_vec()));
        assert!(matches!(
            apply(&mut shops, &buyer, SaleShopCommand::View(101), true).0,
            SaleShopReply::Viewed { ref items, .. } if items == &vec![item()]
        ));
        assert_eq!(
            apply(&mut shops, &buyer, SaleShopCommand::View(101), true).0,
            SaleShopReply::Refused(codes::VIEW_FAILED),
            "already browsing"
        );
        assert_eq!(
            apply(&mut shops, &seller, SaleShopCommand::Visits, true).0,
            SaleShopReply::Visits(1)
        );
        assert_eq!(
            apply(&mut shops, &buyer, SaleShopCommand::Leave(101), true).0,
            SaleShopReply::Left
        );
        assert_eq!(
            apply(&mut shops, &buyer, SaleShopCommand::Leave(101), true).0,
            SaleShopReply::Refused(codes::LEAVE_FAILED)
        );
        assert_eq!(
            apply(&mut shops, &seller, SaleShopCommand::Earnings, true).0,
            SaleShopReply::Earnings(0)
        );
        assert!(matches!(
            apply(&mut shops, &seller, SaleShopCommand::Close, true),
            (
                SaleShopReply::Announced,
                Some(SaleShopAnnouncement::Closed { .. })
            )
        ));
        assert_eq!(
            apply(&mut shops, &seller, SaleShopCommand::Close, true).0,
            SaleShopReply::Refused(codes::CLOSE_NO_SHOP)
        );
    }

    #[test]
    fn a_purchase_holds_units_then_settles_or_puts_them_back() {
        let mut shops = SaleShops::default();
        let (seller, buyer) = (actor(1), actor(2));
        let members = [
            ShopMember {
                connection_id: seller.connection_id,
                uid: seller.uid,
                nickname: &seller.nickname,
            },
            ShopMember {
                connection_id: buyer.connection_id,
                uid: buyer.uid,
                nickname: &buyer.nickname,
            },
        ];
        let mut run =
            |who: &ShopActor, command| shops.apply_with_notices(who, command, true, 10, &members);
        let stocked = SaleShopItem {
            quantity: 2,
            ..item()
        };
        let _ = run(&seller, SaleShopCommand::OpenEdit);
        let _ = run(&seller, SaleShopCommand::Stock(vec![stocked]));
        let one = SaleShopItem {
            quantity: 1,
            ..item()
        };
        assert_eq!(
            run(
                &buyer,
                SaleShopCommand::Reserve {
                    owner_uid: 101,
                    item: one
                }
            )
            .0,
            SaleShopReply::Refused(codes::BUY_FAILED),
            "only a visitor buys"
        );
        let _ = run(&buyer, SaleShopCommand::View(101));
        assert_eq!(
            run(
                &buyer,
                SaleShopCommand::Reserve {
                    owner_uid: 999,
                    item: one
                }
            )
            .0,
            SaleShopReply::Refused(codes::BUY_NO_SHOP)
        );
        assert_eq!(
            run(
                &buyer,
                SaleShopCommand::Reserve {
                    owner_uid: 101,
                    item: one
                }
            )
            .0,
            SaleShopReply::Reserved {
                owner_uid: 101,
                item: one
            }
        );
        let two = SaleShopItem {
            quantity: 2,
            ..item()
        };
        assert_eq!(
            run(
                &buyer,
                SaleShopCommand::Reserve {
                    owner_uid: 101,
                    item: two
                }
            )
            .0,
            SaleShopReply::Refused(codes::BUY_FAILED),
            "one unit is held"
        );
        let _ = run(
            &buyer,
            SaleShopCommand::Release {
                owner_uid: 101,
                item: one,
            },
        );
        assert!(matches!(
            run(
                &buyer,
                SaleShopCommand::Reserve {
                    owner_uid: 101,
                    item: two
                }
            )
            .0,
            SaleShopReply::Reserved { .. }
        ));
        let (reply, _, notices) = run(
            &buyer,
            SaleShopCommand::Settle {
                owner_uid: 101,
                item: two,
                credit: 950,
                kind: 1,
            },
        );
        assert_eq!(reply, SaleShopReply::Applied);
        assert_eq!(notices.len(), 3);
        assert!(matches!(
            notices[0],
            (to, SaleShopNotice::Paid { credit: 950, .. }) if to == seller.connection_id
        ));
        assert!(
            notices[1..]
                .iter()
                .all(|(_, notice)| matches!(notice, SaleShopNotice::Sold { sold_out: true, .. }))
        );
        assert_eq!(notices[2].0, buyer.connection_id);
        assert_eq!(
            run(&seller, SaleShopCommand::Earnings).0,
            SaleShopReply::Earnings(950)
        );
    }

    #[test]
    fn names_are_unique_and_a_departure_clears_shop_and_visits() {
        let mut shops = SaleShops::default();
        let (first, second) = (actor(1), actor(2));
        let members = [
            ShopMember {
                connection_id: first.connection_id,
                uid: first.uid,
                nickname: &first.nickname,
            },
            ShopMember {
                connection_id: second.connection_id,
                uid: second.uid,
                nickname: &second.nickname,
            },
        ];
        for who in [&first, &second] {
            let _ = shops.apply(who, SaleShopCommand::OpenEdit, true, 10, &members);
        }
        let _ = shops.apply(
            &first,
            SaleShopCommand::Rename(b"A".to_vec()),
            true,
            10,
            &members,
        );
        assert_eq!(
            shops
                .apply(
                    &second,
                    SaleShopCommand::Rename(b"A".to_vec()),
                    true,
                    10,
                    &members
                )
                .0,
            SaleShopReply::Refused(codes::RENAME_TAKEN)
        );
        let _ = shops.apply(
            &first,
            SaleShopCommand::Stock(vec![item()]),
            true,
            10,
            &members,
        );
        let _ = shops.apply(&second, SaleShopCommand::View(101), true, 10, &members);
        shops.remove_member(second.connection_id);
        shops.remove_member(first.connection_id);
        assert_eq!(shops, SaleShops::default());
        // Two shops fill a two-seat room's 80 percent.
        let mut shops = SaleShops::default();
        assert_eq!(
            shops
                .apply(&first, SaleShopCommand::OpenEdit, true, 2, &members)
                .0,
            SaleShopReply::Announced
        );
        assert_eq!(
            shops
                .apply(&second, SaleShopCommand::OpenEdit, true, 2, &members)
                .0,
            SaleShopReply::Refused(codes::OPEN_TOO_MANY)
        );
    }
}
