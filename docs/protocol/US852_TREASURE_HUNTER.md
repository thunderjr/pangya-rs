# Treasure Hunter (U.S. 852)

How finished holes fill the Treasure Hunter meter and how the meter becomes items at the end of a
game. The behaviour follows SuperSS-Dev (`Server Lib/Game Server/`); PacketDoc
(`gameservice/server/0131`–`0134.ksy`) supplies the layouts.

## Points

Each finished hole adds points to a meter (`0x0132 {u32 points}`):

| Score | Points |
|---|---|
| Hole in one (any par) | 100 |
| Albatross | 100 |
| Eagle | 50 |
| Birdie | 30 |
| Par | 15 |
| Bogey … +4 | 1 |
| Worse | 0 |

The bogey row is SuperSS's: its switch has no `break` between +1 and +4
(`GAME/treasure_hunter_system.cpp:301-309`), so all four earn 1. It is kept as written.

Each hole also adds the player's card bonus (`TYPE/game_type.hpp:770-791`,
`GAME/game.cpp:933-1001`): caddie cards in slots 5–8 of the equipped character set an all-score
(effect 8), par (9), birdie (10) or eagle (14) bonus; a running special card with effect 18 adds
to the all-score bonus. A hole in one takes the all-score bonus only.

- **Practice, tournament, Grand Prix:** one meter per player, shown before each `0x0065`.
- **Versus:** one meter for the room. Every player's bonus is summed once at the start; each
  player's finished hole adds its points plus that sum; the total is broadcast once all have
  finished the hole (`GAME/versus_base.cpp:4695-4746`).

## The draw

At the end of a game the meter opens `max(1, points × course point / 1000 / 100)` boxes
(`treasure_hunter_system.cpp:352-386`, server rate 100). Each box is one weighted pick, with
replacement, from the operator's item table; an item allowing more than one yields
`1..=max_quantity` (the Pang Pouch always its full amount). The draw is seeded from the match,
so every player of a versus room draws the same boxes.

- **Versus:** one draw from the room meter, dealt in turn from the best place among players who
  did not quit (`versus_base.cpp:4748-4788`). `0x0133` (every player's items) comes between the
  final `0x0065` and the standings `0x0066`.
- **Tournament:** each player draws from its own meter; `0x0133` (own items) follows the placard
  `0x0079`.
- **Practice:** no draw (`GAME/practice.cpp:443`). **Grand Prix:** no draw.

Each player's items are filed into the inventory once per match (`treasure_grants`), and listed
in `0x0134` after the client's end-of-game report `0x0006`. Practice sends `0x0134` empty.

## Operator data (migration `0080_treasure_hunter.sql`)

Neither reference ships item rows, so the table is operator data:

- `treasure_items (item_type_id, max_quantity, weight, active, note)`. `weight` 0 counts as 100.
  Only items the catalog defines are drawn; a unique item is drawn one at a time. The default
  rows are authored for this server from the U.S. client's everyday consumables: Spin Mastery,
  Curve Mastery, Lucky Pangya, Nerve Stabilizer, Strength Boost, Silent Wind, Power Milk and Time
  Booster. Change or deactivate them with SQL until the admin panel can edit them.
- `course_treasure_points (course, points)`: 0–1,000 per course, seeded at 1,000 for the 21
  U.S. courses.

## Course points

Every course carries a treasure point (`TreasureHunterSystem`, `treasure_hunter_system.cpp:
66-69, 482-517`). A versus match or a tournament started on a course takes one point from it
(`GAME/versus.cpp:43-57`, `GAME/tourney.cpp:61-65`; Practice takes none), never below zero.
Every 30 minutes a course below 1,000 regrows 50, capped at 1,000; the server counts the
regrowth when a course is read instead of running a timer. The login sends every course's point
as `0x0131` for the course select bar, which shows nothing below about 720 (PacketDoc
`server/0131.ksy`). SuperSS also re-sends `0x0131` to everyone on its 30-minute tick; this server
sends it at login only.

## Not yet applied

Angel Wings (+30 with a quit rate under 3 %), motion items (+20), mascots and rings with a drop
rate above 100 (+15 each), the Special Shuffle Course table, Match teams' red/blue meters, and
Approach mode's boxes.
