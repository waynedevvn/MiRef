# Board keeper ("Keep online")

The keeper is an always-on server (`crates/miref-keeper`, ALPN `e18keep/1`) that holds an **end-to-end encrypted**
copy of boards whose owner turned "Keep online" on, so a share link opens the board while every member device is
offline. Install and operate: `deploy/keeper/README.md`.

Keys travel in the link fragment and in sealed copies inside an owner-signed keep record. The keeper never joins a
board as a peer and is never in the access record; **no access record travels through it.**

View, Comment and Edit links without approval can open a kept board while the owner's devices are offline,
including links protected by a password. Email invitations, Workspace domains and approval links require an
owner or manager online once to admit a new device. The keeper does not receive link passwords or plaintext.
Revoking a link prevents new joins but people who already joined keep access until removed individually.
Removal rotates the online encryption key; downloaded copies remain on their devices, and offline peers learn
about access changes when they reconnect.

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

It **cannot** see titles, items, text, image bytes, file names, member or guest names and emails, link secrets,
cursors or selections. It can refuse service, lose data or serve old state (clients then fall back to peers); it
cannot forge an edit or keep record. It can delete or ban a board but cannot moderate content.

## Limits

Images 2 GB per board and 256 MB each; 4 MB per entry, 64 MB per snapshot, 128 MB log; 20 kept boards per
founder device (per account before downloads reopen); 10 appends/s (burst 40); 8 connections per node; closed
test: only node ids in `--founders`. Keeper storage: alerts at 80 and 100 GB, no new boards or images at 110 GB
or under 20 GB free disk. Traffic 8 TB a month. A board unopened by a signer for 180 days is deleted. A board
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
