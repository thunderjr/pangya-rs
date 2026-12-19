# Running the U.S. client against this server

> **There is an installer for most of this.**
> [`thunderjr/pangya-client`](https://github.com/thunderjr/pangya-client) automates §1, §5, and §6
> — acquiring the client, writing `rugburn.json`, installing Rugburn, and the registry profile.
> This document remains the specification it implements, and the reference for the parts it does
> not cover: §2–§4 (catalog extraction and server configuration) and §7 (QA automation).
>
> Note that §6's `IntegratedPak = "0"` is **disputed**; see [`RELATED.md`](RELATED.md).

Operator guide for pointing a legally held PangYa U.S. client at a local `pangya-rs`
instance. Nothing described here is committed to the repository: the client, its PAK
archives, and everything extracted from them live only under the gitignored `local-data/`
tree, and `scripts/check-proprietary-assets.sh` fails the build if any of it is staged.

## Current state — read this first

The client is a Windows x86 binary, so it must run on Windows (or Wine/a VM). The server
builds and runs anywhere Rust and PostgreSQL do.

| Stage | State |
|---|---|
| Client startup: string catalog, patch `updatelist`, theme content | **Verified against the real client.** It performs 33 HTTP requests against this server, accepts all of them, and mounts its full 84-file PAK series. |
| Client reaches its login screen | **Verified.** Requires the resource flattening and `patch_number` settings below. |
| LoginService login | **Verified.** The client authenticates: `account authenticated`, opcode `0x0001` in and out. |
| First-character setup | **Partly verified.** Character Creation is shown and the chosen character is accepted and persisted, but the setup state does not advance, so a returning login repeats it. Blocker 14 in `PROGRESS.md`. |
| Server list, GameService handover onward | **Unverified** — gated on blocker 14. |
| GameService auth + bootstrap | Complete when `game.retail_bootstrap = true`, proven end to end over encrypted TCP in CI, **unverified** against a client. |
| Rooms, one scored hole | Routed and proven over TCP in CI, **unverified** against a client. |

Everything past first-character setup is therefore still gated on blocker 14.

## 1. Obtain and extract the client

The client is not distributed here. Community preservation archives carry the final U.S.
build; the highest available is `PangYa_Client_US_851.zip` (2,362,368,969 bytes). Its patch
level is 851 while the protocol version it speaks is `852.00` — both are correct, see
`evidence/US_CLIENT_ACQUISITION_2026-08-07.md`. The client's own crash log confirms both,
and adds a packet version of `2016110200`.

Unpack the archive somewhere outside the repository, or under `local-data/`.

## 2. Extract the catalog

Course and item data live in the `gb`-suffixed PAK series. The vendored
`pangbox--pangfiles` reference builds a CLI that reads them. macFUSE is not needed for
extraction, so build with the `nofuse` tag:

```bash
cd opensource-references/pangbox--pangfiles
CGO_ENABLED=0 go build -tags nofuse -o /tmp/pang ./cmd/pang

/tmp/pang pak-extract -region us -o local-data/us851-data \
  $(ls local-data/us851/projectg700gb+.pak local-data/us851/projectg7*.pak \
       local-data/us851/projectg8*.pak | sort -t g -k3 -V)
```

Order matters: the set is one incremental archive and later members override earlier ones.

The catalog lands at `local-data/us851-data/data/pangya_gb.iff`. **That file is itself a ZIP
container** holding 39 per-family tables. Standard `unzip` skips its entries as "volume
label" because of how their attributes are set, so extract it with any permissive ZIP
reader, for example:

```bash
python3 -c "
import zipfile, os
z = zipfile.ZipFile('local-data/us851-data/data/pangya_gb.iff')
os.makedirs('local-data/us851-data/iff', exist_ok=True)
for n in z.namelist():
    open('local-data/us851-data/iff/' + n, 'wb').write(z.read(n))
"
```

## 3. Write the catalog manifest

The loader takes an explicit manifest so every file is hash-pinned and bounded. Use
`manifest_version = 3`, the real-client schema. Compute each table's header values and
digest:

```bash
python3 -c "
import struct, hashlib
for n in ['Character','ClubSet','Ball','Item','Part','Course','Enchant']:
    d = open(f'local-data/us851-data/iff/{n}.iff','rb').read()
    c,b,v = struct.unpack_from('<HHI', d, 0)
    print(n, 'count=%d binding=%d version=%d record_size=%d' % (c,b,v,(len(d)-8)//c),
          hashlib.sha256(d).hexdigest())
"
```

Then write `local-data/us851-data/iff/manifest.toml` with one `[[files]]` block per table:

```toml
manifest_version = 3

[[files]]
filename = "Character.iff"
sha256 = "<digest>"
kind = "character"      # character | club_set | ball | consumable | character_part | course |
                        # caddie | caddie_item | mascot | card | furniture | skin | hair_style |
                        # set_item | enchant | quest_item | quest_stuff | achievement |
                        # caddie_magic_box | caddie_magic_box_random
count = 10
binding = 0
version = 13
record_size = 380
```

`Item.iff` maps to `kind = "consumable"`, `Part.iff` to `kind = "character_part"`,
`Enchant.iff` to `kind = "enchant"`, `QuestItem.iff` to `kind = "quest_item"` and
`QuestStuff.iff` to `kind = "quest_stuff"` (the daily quest lineup, issue #8; without them
the lineup is empty), `Achievement.iff` to `kind = "achievement"` (issue #9; without it the
achievement window is empty), and `CadieMagicBox.iff`/`CadieMagicBoxRandom.iff` to
`kind = "caddie_magic_box"`/`"caddie_magic_box_random"` (Cadie's Magic Box, issue #19; without
them every exchange is refused). `character`, `club_set`, and `ball` are required; the rest
are optional.

`scripts/author-client-iff.py` (run by `scripts/publish-shop.sh` → `sync-client-shop.sh`)
writes all twenty of these tables, the server-only `Enchant.iff`, `QuestItem.iff`,
`QuestStuff.iff`, `Achievement.iff` and both Magic Box tables included, from the authored
`pangya_gb.iff`, so a shop publish ships upgrade prices, the daily quest tables, the
achievements and the Magic Box without a hand-edited manifest.

`Enchant.iff` prices character stat upgrades (client `0x0188`, issue #17). Without it every
upgrade is refused with SuperSS-Dev's "no enchant" status `0x05200504` — the client stays
connected, nothing is charged. `Part.iff` is what opens upgrade slots: a stat can be raised only
as far as the worn, owned parts' slot counts allow, so a character in starter clothes has none.

Note the loader keeps the `.iff` extension out of the repository entirely — the asset guard
rejects that extension anywhere it scans, and `local-data/` is pruned from the scan.

### Course par is operator-declared

The client's `Course.iff` record is a presentation row: identifier, display and Korean
names, map directory, short name, a length-prefixed property XML filename, and one float.
**It carries no par.** Per-hole par lives in the course's own data inside the PAK series.
When the catalog includes the PAK series' `Course.iff`, retail rooms score each hole against
that per-hole par and the declared value below is only the fallback.

So with a real-client catalog you must declare par yourself:

```toml
[game.solo_practice]
enabled = true
course_id = 671088640   # 0x28000000, "BLUE LAGOON"
course_par = 4
```

The catalog is still what makes the value meaningful: a par declared for a course the client
does not have is rejected at startup. Leaving `course_par = 0` with a real-client catalog
fails startup with a message naming the problem, rather than guessing a number.

Real U.S. catalog identifiers, for reference: characters `0x04000000`–`0x04000009`, club sets
from `0x10000000`, balls from `0x14000000`, courses from `0x28000000`. The `[starter]`
defaults in `config/local.example.toml` (`67108864` and `268435456`) are the first character
and the first club set, so they validate against the real catalog unchanged.

## 4. Configure the server

Start from `config/local.example.toml`. The parts that matter here:

```toml
[game]
enabled = true
# Required for a real client; the synthetic bootstrap it replaces is not retail-compatible.
retail_bootstrap = true

[data]
catalog_required_m3 = true
iff_directory = "./local-data/us851-data/iff"
manifest = "manifest.toml"

# The static HTTP contract the client needs before it will start at all.
[client_web]
enabled = true
bind = "127.0.0.1:8090"
advertise = "127.0.0.1:8090"    # must be reachable from the client's machine
region = "us"
client_directory = "./local-data/us851"
entries = "paks"
translation_catalog = "./local-data/us851-data/translation_us.xml"
theme_directory = "./local-data/us851/extrares"
```

Set `DATABASE_URL`, run the migrations, and create an account. The client sends its
password as an MD5 digest, which the server treats as a transport secret and stores under
Argon2id; see `CONFIGURATION.md` for the account-creation command and its secret sources.

Keep every listener on loopback. Any non-loopback bind requires
`--acknowledge-public-bind`.

Startup logs `client patch web service ready` with the size of the generated update list.
For the unmodified U.S. series with `entries = "paks"` that is 14,560 bytes.

**`patch_number` must not exceed the client's own patch level.** With a higher number the client
loads, renders its scene, re-checks the `updatelist`, and then never offers a login dialog at
all — it believes an update is pending. For this build set `patch_number = 851`.

**Raise `security.login_timeout` for first-time setup.** The shipped 15 seconds closes the
connection while the client's own Character Creation screen is still open. Something like
`300s` is appropriate while setting an account up.

### The translation catalog

`translation_catalog` points at the **plaintext** catalog XML; the service base64-encodes it
the way the client expects. The document is a flat sequence:

```xml
<TEXT><KEY>101</KEY><DEV></DEV><SERVICE>Disconnected from server…</SERVICE></TEXT>
```

This content is the client's own localized strings, so it is operator-supplied and not
shipped here. Omitting `translation_catalog` serves an empty body, which the client accepts;
it then falls back to its own `.dat` strings and any string it expects only from the service
is missing.

## 5. Redirect the client

The client hardcodes the retail endpoints, so it needs Rugburn — a drop-in replacement for
`ijl15.dll` that disables GameGuard and rewrites Winsock connections. It lists U.S. 431–852
as supported, which covers this build; it identifies this client as US 852. It is vendored
at `opensource-references/pangbox--rugburn` and builds with MinGW32:

```bash
docker run --rm -v "$PWD/opensource-references/pangbox--rugburn":/src -w /src debian:bookworm \
  bash -c 'apt-get update -qq && apt-get install -y -qq g++-mingw-w64-i686 make && make'
```

1. Back up the client's existing `ijl15.dll`.
2. Copy Rugburn's `out/ijl15.dll` into the client directory.
3. Write `rugburn.json`. Its JSON parser rejects empty objects and arrays, so every key you
   include needs at least one entry. Point both the HTTP rewrites and the login port at this
   server:

```json
{
  "UrlRewrites": {
    "http://[a-zA-Z0-9:.]+/(.*)": "http://<server>:8090/$0"
  },
  "PortRewrites": [
    { "FromPort": 10803, "ToPort": 10103, "ToAddr": "<server>" },
    { "FromPort": 10103, "ToPort": 10103, "ToAddr": "<server>" }
  ]
}
```

`$0` is the **first capture group**, not the whole match. A single catch-all rewrite that
preserves the path is enough, because `[client_web]` serves every path the client asks for.
The client dials **10803**; 10103 is included because other builds in the family use it.

Run `ProjectG.exe` directly, from the client directory. The launcher and updater are not
involved; Rugburn sets `PANGYA_ARG` so the updater check is skipped.

## 6. Client-side prerequisites that are not the server's

These are properties of the client install and the machine running it. All were found the hard way.

### An audio device must exist

PangYa initialises Miles Sound System during startup. On a host with **no** audio device at
all it shows a modal "Miles Sound System" error repeatedly and cannot proceed. A virtual
device is enough — nothing needs to be audible. Under QEMU, an HDA controller with a null
backend does it:

```
-audiodev none,id=snd0 -device intel-hda -device hda-output,audiodev=snd0
```

### Every resource must be a loose file in the client directory

This is the big one. The client asks for resources by **bare file name** — `chat.bin`,
`[s_pointer1.png`, and so on — and does not find them inside its PAK series. Putting them under
`data/` on disk does not help either; they have to be directly in the client directory.

Fortunately the whole extracted tree flattens cleanly: 41,192 files with 41,192 distinct base
names, no collisions. Flatten all of it into the client directory:

```bash
mkdir -p /tmp/flat
cd local-data/us851-data/data
find . -type f -exec sh -c 'ln "$1" "/tmp/flat/$(basename "$1")"' _ {} \;
COPYFILE_DISABLE=1 tar -cf /tmp/flat.tar -C /tmp/flat .
# then, in the client directory on Windows:
#   tar.exe -xf flat.tar -C C:\pangya\us851
```

Without this the client throws `WAppException("Cannot open file.")` for the first `.bin` it
wants, and after that a null-pointer access violation for the first cursor image.

### `IntegratedPak` must exist in the registry

Retail's updater writes `HKLM\SOFTWARE\WOW6432Node\Ntreev USA\Pangya\IntegratedPak`. A copied
install has no such value, and without it the client shows "Plesae re-install the game or run
the update program first." (the typo is the client's) and exits — **before** it fetches the
`updatelist`, so it is not a server-side problem.

```powershell
New-ItemProperty -Path 'HKLM:\SOFTWARE\WOW6432Node\Ntreev USA\Pangya' `
  -Name 'IntegratedPak' -Value '0' -PropertyType String -Force
```

`0` means "no integrated pak", which is correct for a client whose PAK series is separate
files. With it set, the client accepts the update list and mounts all 84 archives.

### If the client cannot reach a listener that is definitely bound

On macOS the Application Firewall gates *incoming* connections per application. A freshly
built, unsigned `pangya-server` is not on its allow list, so a remote peer completes the TCP
handshake and then never receives a byte — while the same listener answers correctly on
loopback. Either allow the binary in System Settings, or keep the server on loopback and
publish it with `scripts/tailnet-forward.py`, which forwards through the interpreter:

```bash
./scripts/tailnet-forward.py <this-host-ip> 10103 20201 8090
```

### Two startup failures that produce no server-side diagnostic

Both were hit deploying to a container host on 2026-08-09; neither logs anything.
[`evidence/REAL_CLIENT_HOMELAB_PRACTICE_2026-08-09.md`](evidence/REAL_CLIENT_HOMELAB_PRACTICE_2026-08-09.md)
is the full account.

**"string load failed" can mean another service holds the client web port.** `[client_web]`
defaults to `8090`, which is a popular port. The client issues plain HTTP to whatever address it
is told; if something else is there — especially anything terminating TLS — it answers wrongly and
the client exits with the same message it shows when the service is absent. `pangya-server` never
sees the request, so its log is silent. Check the port answers *your* server before anything else:

```bash
curl -s -o /dev/null -w '%{http_code} %{size_download}\n' http://<server>:8090/Translation/Read.aspx
# expect: 200 24324
```

**"`<name>.pak` file has been corrupted" means the updatelist disagrees with the client's copy of
that archive.** The client validates the series in order and names only the first failure, so a
set with several wrong archives surfaces one error at a time and rewards fixing them one at a time
with another error. Diff the whole set instead. `PangYa_Client_US_851.zip` carries every archive's
CRC-32 in its central directory, so no extraction is needed:

```bash
unzip -v PangYa_Client_US_851.zip | grep -i '\.pak' \
  | awk '{print $8, $1, $7}' | sed 's|.*/||' | sort > /tmp/pristine.txt
```

**`local-data/us851/` is not a clean client.** `scripts/sync-client-shop.sh` writes its authored
`projectg850gb.pak` back into that tree, and `--replace-in-pak` runs have also left an authored
`projectg700gb+.pak` and `projectg851gb.pak` there, plus a stray `projectg852gb.pak` that is a
duplicate of `851` and not in the retail series. Serve archives from the zip, or from a directory
you know has never been authored into — the pristine copies displaced by those runs are kept in
`local-data/custom-shop/original-*.pak`.

The authored archive and the authored catalog (`custom-shop/iff-gb`) are a matched pair. Serving
one with the other is its own silent failure: purchases refused with `stage: "not_in_catalog"` for
items the client displays perfectly happily.

## 7. Where it stops today

With everything above in place the client logs in, sets a nickname and first character, picks the
server and channel, reaches the lobby with its avatar and menu bar, opens the shop and completes a
purchase, and creates, joins, and leaves rooms. Every one of those is client-verified; the
evidence is in `PROGRESS.md`, blockers 13-24.

What has not been put in front of a client is the versus hole. The server plays and settles one
between two headless clients in CI, and the room now stays live while you sit in it so the host's
Start button unlocks, but no real client has yet loaded the hole. That is the open gate, and
§7.1 is the procedure for it.

### 7.1 Driving a versus hole

A versus hole needs two players and only one of them has to be a real client. Two real ones
*can* now be driven on one desktop — `Set-PangyaTarget` switches the acting instance and proves
each switch by pixels; see "How the automation drives two windows" — but `pangya-test-client`
can still take the other seat over the same retail wire when one real client is enough:

```bash
cargo build --release -p pangya-server -p pangya-test-client

# Join the room the real client made. Its number is in the room's own header.
scripts/second-seat.sh --username rsp5 --room <NUMBER>
```

The script resolves the account, mints a fresh bearer — a handover is single use, so every
attempt needs one — and passes it through the environment rather than the command line. It can
also host, with `--host` instead of `--room`, printing the room number for the real client to
join. `RUST_LOG=debug` prints every frame in order, which is the fastest way to see what the
real client did and did not answer.

Then:

1. Enable `[game.stroke_two]`. `config/retail-local.example.toml` ships it enabled, with the
   course and par matching `[game.solo_practice]` for the local catalog fallback.
2. **Create a two-player room with the desired 3/6/9/18-hole card and course.** The room
   profile is authoritative: the retail match plan retains the selected course, hole count,
   progression mode, and deterministic full-card ordering, then settles the whole card once.
3. Set `protocol.unknown_opcode_policy = "capture"` for the run. The client sends in-match
   opcodes this server does not handle; `RETAIL_ACCEPTED_MATCH_OPCODES` covers the ones known
   from upstream, and capture turns anything else into a bounded metadata record instead of a
   dropped connection. Collect them all from one pass, implement the batch, then flip back to
   `disconnect` and re-verify. Do not leave capture on afterwards.
4. Raise `security.idle_timeout`. The client sends nothing while it sits in the lobby, and the
   shipped ten minutes is short enough to lose a session while the second client is being set
   up. The client reports it as "Game Disconnected from the server."

The order on the wire, for reading a log: the host's `0x000e` produces `0x0076`, `0x0052`,
`0x009e`, and `0x005b` **to both clients**; each client answers `0x0011`; when both have, both
receive `0x0053` and `0x0063` naming the same player. A shot is `0x0012` — relayed to the other
client as `0x0055` — then `0x001c`, which ends the turn (`0x00cc`) and starts the next
(`0x0063`). `0x0031` finishes a player's hole without charging a stroke, and the second one
settles the match: `0x0065` then `0x0066` with the standings.

### Automating the client's UI

The client reads its mouse through DirectInput, so it ignores `SetCursorPos` completely and its
in-engine cursor will not follow it. Synthetic clicks therefore do nothing to its own widgets,
even though keyboard input works. Drive it with **relative** `SendInput` deltas instead: push the
cursor into a corner with a large negative delta to pin it, then move by the target offset. After
pinning, engine coordinates equal client-area pixels, so a widget at screen `(x, y)` is reached by
moving `(x - client_left, y - client_top)`.

### If you need to know what the client is failing on

The client is protected with WinLicense, so a debugger is terminated on attach and the packed
image's symbol names are meaningless. Diagnose from inside the process: Rugburn is already
injected as `ijl15.dll`, so a first-chance `AddVectoredExceptionHandler` in its `DllMain` can read
the RTTI type name out of an MSVC throw's `ThrowInfo` and print any strings the thrown object
points at, guarding each dereference with `VirtualQuery` and returning
`EXCEPTION_CONTINUE_SEARCH` so nothing changes. It can also dump the unpacked image out of memory
so a faulting address can be disassembled offline. See
`evidence/REAL_CLIENT_STARTUP_2026-08-07.md`.

Packet-body logging stays off; `logging.packet_bodies = true` is rejected. Report opcodes and
observed behavior rather than captures, and never commit a capture.

### Scripted client automation

`C:\tools\pangya-client.ps1` on the Windows VM wraps the whole startup path — launch, login,
nickname, character confirmation, server and channel selection — so none of it has to be
rediscovered per session. Dot-source it and call the functions:

```powershell
. C:\tools\pangya-client.ps1
Start-PangyaClient                       # kills any running client, launches, anchors the window
Invoke-PangyaLogin -Id 'user' -Password 'secret'
Set-PangyaNickname -Nickname 'Someone'   # first login only
Confirm-PangyaCharacter                  # first login only, when the roster is shown
Select-PangyaServer                      # double-clicks the first server row
Invoke-PangyaDoubleClick 494 222         # enters the channel from the right-hand pane
```

Four things in that script are load-bearing, and each one cost a debugging session:

- **The window is moved to the screen origin.** Because the engine cursor is driven by relative
  deltas from a corner pin, the OS cursor ends up at the same coordinates as the engine cursor.
  At the window's default placement that point is outside the client, so the click activates
  another window and the client dismisses its modal login dialog. Anchoring keeps every click
  inside the window. All coordinates in the script are client-area pixels, so they hold wherever
  the window ends up.
- **Keystrokes use SendInput scan codes, not `SendKeys`.** `SendKeys` targets the foreground
  window and will silently type somewhere else.
- **Double clicks must fit inside the OS double-click time.** A settle delay between the two taps
  pushes the second press past 500 ms and the list row only ever selects, so the server or
  channel never opens.
- **Wait for the list to actually render before clicking a row.** Clicking row one before the
  server list arrives selects a blank row, and the client reports that as `Server is full` — the
  same message it shows for a genuinely full server, which makes this easy to misread as a
  protocol defect.

PowerShell also needs `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned`; without it
dot-sourcing fails and the calls afterwards look like they ran but did nothing.

Because the login-to-game handover is single-use and short-lived, run the flow briskly: several
minutes of manual poking between login and server selection expires it, and GameService then
rejects the auth at `stage: "handover_consume"`.

### Funding an account for shop testing

`scripts/grant-balance.sh` credits pang and points through the server's own
`account grant` command, which takes a row lock, refuses rather than wraps on overflow, and emits
an operator audit line. Updating `profiles` with `psql` skips all three.

```bash
export DATABASE_URL=postgres://...
scripts/grant-balance.sh --username rsp3 --pang 5000000 --points 10000
scripts/grant-balance.sh --account-id 147 --pang 1000000
```

The lobby header reads its balances from the two frames that close the bootstrap (`0x0095` pang,
`0x0096` points), so a grant applied while the client is connected shows up on the next login
rather than immediately.

### Detecting "Server is full."

`Test-PangyaServerFull` in `C:\tools\pangya-client.ps1` watches the red label under the server
list and returns whether it appeared. It samples for a few seconds because the label blinks.

Worth knowing: that one message covers two unrelated causes. It is what a real client shows when
the server list is malformed — a missing channel-count byte per entry produced it for a long time
— and it is *also* what it shows when a list row is clicked before the list has rendered, which
is an automation artifact rather than a server fault. `Enter-PangyaChannel` calls the check on its
last attempt so a run that fails reports the client's own diagnosis instead of a generic timeout.

### Where the client's item tables come from

The client resolves `pangya_gb.iff` — a ZIP holding `ClubSet.iff`, `Ball.iff`, `Item.iff`,
`Part.iff` and the rest — through its **PAK chain**, not from a loose file. The install carries a
long series (`projectg700gb+.pak` through `projectg820gb.pak`), and a later PAK supersedes the
same-named entry in an earlier one, so the winning copy is whichever the newest PAK provides.

A catalog built from an older copy loads and validates cleanly, and is still wrong: it silently
lacks every item added since. The symptom is a purchase refused with
`stage: "not_in_catalog"` for an id that sits inside a family's range but is absent from the
table. `pangbox/pangfiles` (`pak`) implements the overlay.

Note also that the shop's names, prices and listing are rendered from the client's own tables.
`data.price_override_pang` changes what the server *charges*, never what the client *displays*.

### Extracting the client's item tables

```bash
scripts/extract-client-iff.py --client-dir local-data/us851 --region us --list
scripts/extract-client-iff.py --client-dir local-data/us851 --out local-data/us851-data/pak-iff
```

The script reads each PAK's trailer and file table (XTEA-deciphering entry metadata and paths
where flagged), decompresses the entry with the client's LZ77 variant, and keeps the copy from
the newest PAK. Point `data.iff_directory` at a directory holding the unzipped tables plus a
manifest built from their real counts, versions and record sizes.

Do not skip this and use a loose `pangya_gb.iff`: an older copy loads and validates cleanly while
silently lacking every item added since.

### Authoring and manually synchronizing a custom shop

Keep the pristine winning PAK and extracted IFF archive under ignored `local-data/`. Define offers
in `local-data/custom-shop/catalog.json`; every offer must name an active row already present in
the supplied client data. The author refuses invented metadata, hides all other managed rows, and
normalizes the retail money nibble to Pang (`0`/`2`; a Points row with nibble `1` becomes the
non-tradeable Pang form).

One command builds both sides from the **same authored ZIP**:

```bash
scripts/sync-client-shop.sh
```

Defaults are:

- base archive: `local-data/us851-data/pak-iff/pangya_gb.iff`
- pristine mounted PAK: `local-data/custom-shop/projectg850gb-original.pak`
- offer catalog: `local-data/custom-shop/catalog.json`
- server output: `local-data/custom-shop/iff-gb`
- client/patch output: `local-data/us851/projectg850gb.pak`

Override any path with `PANGYA_BASE_IFF`, `PANGYA_BASE_PAK`, `PANGYA_SHOP_CATALOG`,
`PANGYA_SHOP_OUTPUT_DIR`, `PANGYA_SERVER_IFF_DIR`, or `PANGYA_PATCH_DIR`. The command emits the
client PAK SHA-256, server manifest SHA-256, and authored offer report. It writes all generated
proprietary data only under `local-data/`, writes the server manifest last, and atomically stages
the client PAK only after authoring succeeds.

Restart the server after the command so `data.iff_directory` reloads the new manifest, then copy
or download the reported `projectg850gb.pak` into the client's install while the client is
stopped. This is intentionally a manual synchronization flow; updater transport belongs to the
future dedicated updater. Never use a reconstructed PAK as the pristine base.

The reusable retail verification flow now includes both purchase confirmations:

```powershell
. C:\tools\pangya-client.ps1
Open-PangyaShop
Select-PangyaShopCategory -Top Item -Sub Comet
Invoke-PangyaShopFirstItemPurchase  # Buy Item, then nested "Are you sure"
```

### The notice dialog trap

A stray click on the player-list pane opens a "You have left a message" notice. While it is up it
swallows every later click, so a run fails somewhere unrelated and looks like a server fault.
`Invoke-PangyaClick` and `Invoke-PangyaDoubleClick` therefore clear a pending notice before every
click; `Dismiss-PangyaNotice` passes `-SkipNoticeCheck` on its own click so it cannot recurse.

Wiring the check into one high-level step is not enough — that was the first attempt, and any
other step still lost its clicks.

### Playing a hole needs two clients

A real client will not start a versus room that holds fewer players than its capacity, and the
Make Room dialog's smallest versus capacity is two: the room header reads `3 hole (1/2)` and the
master's button stays on Ready rather than becoming Start.

The client also holds a single-instance lock, so a second launch produces no process by default.
That is solved at runtime rather than by a second machine — see the next section.

### Running two clients on one host

A versus room needs a second player, and the client refuses to start a second instance: it creates
a named mutex and gives up if it already exists. The executable is WinLicense-packed, so it cannot
be patched statically. The single-instance check is defeated at runtime instead, from Rugburn,
which already hooks `kernel32`.

`AllowMultipleInstances` in `rugburn.json` turns on a `CreateMutexA`/`OpenMutexA` hook that appends
a per-process suffix to every *named* mutex, so each instance gets its own namespace and the check
never sees an existing one. Unnamed mutexes are already per-process and pass through untouched.
The option is off by default; it is only useful against a local server.

```jsonc
{
  "UrlRewrites": { ... },
  "AllowMultipleInstances": "TRUE",
  "PortRewrites": [ ... ]
}
```

Set-up used here: a second copy of the client in its own directory (`us851b`) with the rebuilt
`ijl15.dll` and the option enabled, leaving the first install untouched. Both originals are kept
as `ijl15.dll.orig`. Build the DLL with the repo's own toolchain:

```bash
docker run --rm -v "$PWD":/w -w /w debian:bookworm-slim \
  sh -c "apt-get update -qq && apt-get install -y -qq g++-mingw-w64-i686 make && make"
```

#### How the automation drives two windows

This is the part that does not generalise for free. Clicks are relative `SendInput` deltas
measured from a corner pin, so the OS cursor ends up at the same screen coordinates as the engine
cursor, and every coordinate in the script is a client-area pixel of a window sitting at the
screen origin. **Only one window can be at the origin at a time.**

Worse, input focus decides which instance acts on the synthetic input, and the focused client
holds its DirectInput devices *exclusively*: Alt+Tab and friends are suppressed, clicks on other
windows are eaten, and `SetForegroundWindow` is refused. Focus can only be given up, not taken —
minimising a DirectInput game forces it to unacquire, and minimising the foreground window
releases the foreground lock.

`Set-PangyaTarget -ProcessId N` therefore minimises every instance, restores the chosen one,
moves it to the origin (verified — the restore animation swallows an early move), gives it one
real title-bar click to seal the activation, and then *proves* the switch: the engine draws its
own cursor, so the target's pixels must change under a probe point in step with a synthetic
mouse move (`Test-PangyaCursorFollows`). If the probe fails after three attempts it throws
instead of silently driving the wrong client. Non-target instances stay minimised. On screens
without the lobby chat bar, pass a probe point over static UI — sign-in uses the login dialog's
`-ProbeX 325 -ProbeY 237`.

```powershell
. C:\tools\pangya-client.ps1
Get-PangyaInstances                       # ProcessId / Hwnd / Path
Set-PangyaTarget -ProcessId 10652         # minimise the others, anchor + prove this one
Invoke-PangyaClick 108 570                # opens the Multiplay directory on 10652
Set-PangyaTarget -ProcessId 8480          # switch back to the first
```

### Configuration

`config/retail-local.example.toml` is the configuration an unmodified U.S. 852 client needs — the
plain local example plus the retail deltas, with the settings that fail silently called out at the
top of the file. Copy it to an ignored local file rather than editing it in place.

`DATABASE_URL` stays in the environment; no secret belongs in that file.

### Where the harness lives

`scripts/windows/pangya-client.ps1` is the tracked copy. The VM runs it from
`C:\tools\pangya-client.ps1`, so the two must be kept in step — copy it out after editing here,
and copy it back after editing there:

```powershell
# repo -> VM (via the host's shared folder)
Copy-Item '\\host.lan\Data\pangya-client.ps1' 'C:\tools\pangya-client.ps1' -Force
# VM -> repo
Copy-Item 'C:\tools\pangya-client.ps1' '\\host.lan\Data\pangya-client.ps1' -Force
```

The tracked copy is a tidied version of what grew on the VM: definitions now precede their use,
the duplicated widget-position and wait helpers are merged, and the window-targeting plumbing sits
above the input helpers that depend on it. It is functionally the same script, but it has not yet
been run from the VM in that form, so **sync it and dot-source it once before trusting a long
run**. PowerShell resolves functions at call time, so the previous ordering worked by accident
rather than by design.

The VM also needs `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned`. Without it dot-sourcing
fails and every later call looks like it ran but did nothing — which is indistinguishable from the
client ignoring input.

Every coordinate in the script is a client-area pixel and every screen probe is a hand-picked
pixel region, so both are bound to this client build and window size. If a wait starts passing or
failing wrongly, re-verify the region against a screenshot before suspecting the server.
