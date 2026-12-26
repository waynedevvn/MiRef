# Board keeper ("Keep online")

The keeper is an always-on server (`crates/miref-keeper`, ALPN `e18keep/1`) that holds an **end-to-end encrypted**
copy of boards whose owner turned "Keep online" on, so a share link opens the board while every member device is
offline. Install and operate: `deploy/keeper/README.md`.

Keys travel in the link fragment and in sealed copies inside an owner-signed keep record. The keeper never joins a
board as a peer and is never in the access record. **No access record travels through it in readable form**: an
account's own devices pass theirs to each other inside an encrypted card (below).

View, Comment and Edit links without approval can open a kept board while the owner's devices are offline,
including links protected by a password. Email invitations, Workspace domains and approval links require an
owner or manager online once to admit a new device. The keeper does not receive link passwords or plaintext.
Revoking a link prevents new joins but people who already joined keep access until removed individually.
Removal rotates the online encryption key; downloaded copies remain on their devices, and offline peers learn
about access changes when they reconnect.

## Cards: one account on several devices

Devices signed in to the same Google account share an account key that the keeper never receives. For each board the
account keeps online, its devices store one encrypted **card** here (title, preview colours, the latest access
records). A new device lists the account's cards, opens a board with a proof made from the account key, and can read
it. It can edit once the keep record names it. Both steps also need a verified Google sign-in of the account the
board is bound to, so the account key alone gets nothing from the keeper, and neither does the sign-in alone.

A card is replaced only by a writer that names the revision it replaces, so when two devices write at the same time
the first one wins and the other one reads the new card and tries again.

The keeper can serve old state. A device that already has the board ignores an older card. A **new** device that is
served an old card and an old keep record builds on them without a new key epoch, so a person removed since then
could read that device's edits if the server operator helped them. The operator alone cannot: they have no key.

## Adding a device: the key register and the relay

The account key itself never reaches the server. For each account the keeper stores a small **register**: an 8-byte id
of the account key (a hash of a random 256-bit key, which tells nothing about the key) and a generation number. A
device signed in to the account reads it to know which key is the account's. The first device to write it wins; in
this version the entry is set once and not replaced.

To add a new device, it sends a request and the account's other signed-in devices receive it through the keeper. One
of them answers with a message sealed for the new device, and the keeper hands that to the new device. The keeper
passes both messages on without being able to read them. A request lives 10 minutes, is kept in memory only, and is
dropped when the keeper restarts (the device asks again). Requests and answers are never written to disk or to logs;
only counters are kept.

While a device is being added, the server sees for at most 10 minutes, in memory: the new device's name, its device
key and its Google sign-in token (the keeper already receives such a token when a device signs in), and the sealed
answer it cannot open.

Someone who controls the Google account and the keeper at the same time can hide a real request from the account's
devices, or answer a new device from a device of their own with a key they made while the keeper reports that key as
registered. That device would then protect the boards it makes afterwards with a key they know. Boards of the other
devices stay closed to them. This is accepted for now; the device code shown on both devices is the check against it.

## What the server sees

- The keep id of each board (a pseudonym), a salt, the founder's node id.
- The node id of every device in the access record, with one bit (may write) and who may sign. No names or emails.
- One public key per usable link, a hash of its id, expiry and write bit. Not the secret.
- Which node or link connects, when, for which board; the IP of a desktop that connects directly (browsers: via the relay).
- For each edit: time, size, signing key. The rough size of the snapshot. For each image: random id, ciphertext
  hash, padded size, who uploaded or downloaded it and when.
- When access changed and how often the key was changed.
- Once limits are per account: a keyed hash of the Google account id of the person who turns keeping on.
  The token is checked and dropped, never logged.
- Per account: the 8-byte id and generation of the account key (not the key).
- Per device that signed in: which account (the same keyed hash) its device key was verified for, and the day it was
  last used. It lets the device sign in again without a new Google token. It is removed on sign-out and after 90 days
  without use.
- For each board with a card: one ciphertext, padded to a multiple of 1 KiB, and the access revision number it
  belongs to. One public key per board for the account's devices, and when a device uses it to open the board.

It **cannot** see titles, items, text, image bytes, file names, member or guest names and emails, link secrets,
cursors or selections. It can refuse service, lose data or serve old state (clients then fall back to peers); it
cannot forge an edit or keep record. It can delete or ban a board but cannot moderate content.

## Limits

Images 2 GB per board and 256 MB each; 4 MB per entry, 64 MB per snapshot, 128 MB log; 20 kept boards per
founder device (per account before downloads reopen); 10 appends/s (burst 40); 8 connections per node; closed
test: only node ids in `--founders`. Keeper storage: alerts at 80 and 100 GB, no new boards or images at 110 GB
or under 20 GB free disk. Traffic 8 TB a month. Cards 64 KB each, one per board; reading, writing and listing them
shares the 10 per second limit, except that listing has its own limit of 6 calls a minute per account. The
key register shares the 10 per second limit. Add-device requests: 8 KB each, answers 4 KB, 3 open and 6 started per
hour per account. A board unopened by a signer for 180 days is deleted; a signed-in device that lists
its account's boards counts as use of all of them. A board
over a limit keeps working peer-to-peer; the owner sees the Problem state.

## LAN-only mode (D13)

The app contacts the keeper for a board only while that board uses the Internet (`keep::allowed`). In LAN-only
mode nothing goes to the keeper (no connection, probe, upload or re-seal) and the toggle is disabled. A
`Ctrl::Keep` record from a LAN peer is still checked and stored. Native hosts: `--lan-only`.

## Run one locally for tests

```sh
export CARGO_TARGET_DIR=...            # the shared target dir
cargo run -p miref-keeper -- serve --data /tmp/keeper --key /tmp/keeper.key --relay none --metrics 127.0.0.1:9091
```

The first two stdout lines are the node id and the address. `--relay none` runs without a relay (LAN or loopback
only). Point a client at it with `MIREF_KEEPER=<node id>@<relay url>` (desktop), `--keeper` (`miref-host`), or the
`keeper=` page parameter (dev web builds with `dev-links`). Without `--founders`, any node may found a board.
To test per-account limits locally, pass `--accounts required --client-id <id> --account-key <file> --certs <jwks>`
(`--certs` is for tests only; production fetches Google's certs over HTTPS every hour). `--client-id` accepts a
comma-separated list and may be repeated (for example `--client-id <new-id> --client-id <legacy-id>` during an OAuth
client switch; the account hash still depends only on `sub`).
Admin: `miref-keeper ls|rm|ban|unban ... --data /tmp/keeper`. Integration tests start a keeper in-process
(`crates/miref-keeper/tests`, K8).

## Pictures for browsers over HTTPS

A page decrypts every packet of a relayed connection itself, on one thread. With `--web-blobs 127.0.0.1:9093
--web-blobs-url https://<site>/pic` the keeper also serves its blobs, still encrypted, to the browser's own download.
A reader who has the board open asks for an address over its keeper connection (`BlobReq::Pass`); the address opens that
board's ciphertext for 10 minutes. Without the two options, or with an older keeper, pages read over the relay as before.

The web server in front hands `/pic/` on and takes the prefix off (Caddy):

```
handle_path /pic/* {
    reverse_proxy 127.0.0.1:9093
}
```

The address is a permission, so keep `/pic/` out of the access log.

## Small copies

A shared board says for each picture what stands in for it (`studio:small` in the document, `ref_core::small`): a blur of about
25 bytes and, for heavy pictures, a JPEG or PNG at most 512 px long. Devices that may edit the board make them, also for boards
from before Beta 70. The keeper stores the small files like any other picture and cannot tell them apart. Whoever opens the board
asks for all small files first, then for the originals. Exports, copies and edits always read the original.

The app fetches every original. A browser fetches one only when it shows sharper than its small copy (more than 512 device pixels
long), when it is selected, or when something needs it: a copy, an export, a colour pick (`small::Enough`). A small copy that does
not come within four quiet seconds is not waited for any more.

## Added PNG pictures

A PNG that is dropped, pasted or downloaded into a board is kept as a [Kyomi](https://github.com/waynedevvn/kyomi) file when that
is at least 8 % smaller (`ref_core::pack`; in a browser `web/src/canvas/kyomi.ts` with the wasm module of `crates/miref-kyomi`).
Pixels, colour profile, EXIF and notes stay the same. It keeps its `.png` name, and whatever leaves the board (save, copy, drag,
export, PureRef file) is a PNG again: no other program opens Kyomi files. PNGs with 16 bits, animation or unusual colour
descriptions are kept as they are, and so are pictures already on a board and those of imported boards.

MiRef before this version shows a missing picture for Kyomi files, and so for pictures added to a shared board by a newer one.
Whole boards saved to a file keep their pictures as they are stored, so they need this version too.
