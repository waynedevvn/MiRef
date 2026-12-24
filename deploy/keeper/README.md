# MiRef keeper: install and operate

What it is: see [`docs/keeper.md`](../../docs/keeper.md).

## Files

| File | Goes to |
|---|---|
| `miref-keeper.service` | `/etc/systemd/system/` (user `miref-keeper`, `MemoryMax=2G`, `CPUQuota=200%`) |
| `install.sh` | run once as root |
| `backup.sh`, `miref-keeper-backup.{service,timer}` | `/usr/local/bin/miref-keeper-backup`, nightly 03:30 UTC |
| `founders.txt.example`, `limits.json.example`, `backup.env.example` | `/etc/miref-keeper/` |

## Before installing (O1 checks, cost 0)

In the cloud provider console confirm: the VM is the Always Free A1 shape (4 OCPU, 24 GB), the boot volume is inside the
200 GB Always Free block storage with no second volume, outbound traffic is under the 10 TB included, `df -h /`
shows at least 30 GB free beyond the 110 GB the keeper may use.

## Install

1. Build the binary: `cargo build --release -p miref-keeper` (aarch64-linux for the A1 VM), copy it to the VM.
2. `sudo ./install.sh ./miref-keeper`. It creates the user, `/var/lib/miref-keeper` (0700), `/etc/miref-keeper/`
   and a random node key `node.key` (0600). It never replaces an existing key.
3. **Back up the key now** (below).
4. Founders: open to every node (owner decision 24/11). For a closed list put node ids in
   `/etc/miref-keeper/founders.txt` (one 64-hex id per line) and add `--founders` to `ExecStart`.
5. Firewall: UDP 47182 in the cloud firewall **and** the host (`sudo ufw allow 47182/udp`).
   The metrics port 9091 stays on `127.0.0.1`; nothing else is opened. Caddy is not involved.
6. Create `/etc/miref-keeper/relay.env` with `MIREF_KEEPER_RELAY=https://relay.example.org`, using your relay's public URL.
7. `sudo systemctl enable --now miref-keeper miref-keeper-backup.timer`.

## First start: the node id

`journalctl -u miref-keeper -n 20`: the first line printed is the keeper's node id (64 hex), the second its
address. Set `MIREF_KEEPER=<node id>@<relay url>` when launching a desktop client, or set
`MIREF_DEFAULT_KEEPER` to that address when building a client. Logs show ids shortened to 8 characters, never
payload or a token.

## Optional limits

To change a limit, copy `limits.json.example` to `/etc/miref-keeper/limits.json` and add
`--limits /etc/miref-keeper/limits.json` to `ExecStart`. Missing fields keep their defaults (spec 14.4).

## Accounts (per-account limits, wave 8)

By default (`--accounts off`), boards are counted per founder device and `--founders` is optional (absent = any node).
Before homepage downloads reopen (plan task O5), switch to per-account counting in `ExecStart`:

```text
--accounts required \
--client-id <google-oauth-client-id> \
--account-key /etc/miref-keeper/account.key
```

- `--accounts off | required`: default `off`. With `required`, founding a board requires a valid Google ID token whose
  nonce matches the caller's node id; boards are counted per Google account (20 per account across all of a person's
  devices) and `--founders` is ignored. Boards founded before accounts were turned on are bound to an account the
  first time an owner device opens them signed in, and accept no new images before that. Account cards (the list of
  a person's boards on their other devices, see `docs/keeper.md`) work only with `required`. Each is stored as
  `boards/<keep id>/card.bin`, counts as stored bytes, is in the nightly backup, and goes with the board on `rm`.
- `--client-id <id>`: Google OAuth client id (`aud` claim). Required when `--accounts required`. May be repeated or
  given as a comma-separated list to accept multiple audiences (for example during an OAuth client switch).
- `--account-key <file>`: 32-byte random key for `blake3_keyed(account_key, sub)[..16]` (mode `0600`). Created on
  first start if missing (defaults to `<data>/account.key` when omitted). Because the unit sets `ProtectSystem=strict`
  with only `/var/lib/miref-keeper` writable, pre-create `/etc/miref-keeper/account.key` (`head -c 32 /dev/urandom`,
  owned by `miref-keeper`, mode `0600`) before starting if storing it under `/etc/miref-keeper/`, or omit
  `--account-key` to keep it in `/var/lib/miref-keeper/account.key`.
- `--certs <file>`: reads JWKS from a local file instead of fetching `https://www.googleapis.com/oauth2/v3/certs`
  over HTTPS once an hour. **For tests only — never put `--certs` in `miref-keeper.service`.**

## Optional R2 blob tier (plan task O4 — off by default)

By default (`--r2` omitted), encrypted images live on the Linux VM disk only (spec §14.2, D4). `miref-keeper.service`
deliberately does **not** pass `--r2`. Turn it on only on the owner's decision (task O4), typically when stored data
approaches the 100 GB alert.

When enabled, new images are still committed to local disk first, copied to the R2 bucket in the background (with
retries; a file is never evicted before its current hash is stored in R2), evicted LRU once the local blob cache
exceeds `cache_max_bytes`, and fetched back on a cache miss (verifying blake3 before serving). On first start with
`--r2`, any existing blobs on disk are discovered and queued for background copy automatically, and restarts resume
any unfinished copies from `<data>/r2_state.json`.

### How O4 turns it on

1. Create a Cloudflare R2 bucket (for example `miref-keeper-blobs`) and an R2 API token scoped to that bucket only
   (Object Read & Write).
2. Store the secret access key in `/etc/miref-keeper/r2.secret` (owned by `miref-keeper:miref-keeper`, mode `0600`).
3. Create `/etc/miref-keeper/r2.json` (owned by `miref-keeper:miref-keeper`, mode `0640`):

```json
{
  "endpoint": "https://<account-id>.r2.cloudflarestorage.com",
  "bucket": "miref-keeper-blobs",
  "access_key_id": "<r2-access-key-id>",
  "secret_key_file": "/etc/miref-keeper/r2.secret",
  "region": "auto",
  "cache_max_bytes": 85899345920
}
```

   Optional fields: `region` (default `"auto"`), `prefix` (default `""`), `cache_max_bytes` (default 80 GiB).
4. Add `--r2 /etc/miref-keeper/r2.json` to `ExecStart` in `/etc/systemd/system/miref-keeper.service` (and if growing
   total stored data beyond 110 GB, raise `storage_stop_bytes` in `/etc/miref-keeper/limits.json`; keep
   `min_disk_free_bytes` and `cache_max_bytes` comfortably within the VM's free disk).
5. `sudo systemctl daemon-reload && sudo systemctl restart miref-keeper`.

### Cost note

Turning `--r2` on ends the "cost 0" guarantee once stored images pass Cloudflare R2's 10 GB/month free tier: storage
above 10 GB is about **$0.015 per GB/month** (plus Class A/B operation fees above R2's free monthly allowance; egress
from R2 is free, while provider outbound traffic stays under the 8 TB/month keeper budget).

## Budgets and alerts (D14)

| Budget | Value | Alert |
|---|---|---|
| Storage | 110 GB of the free disk | 80 GB: plan the R2 move. 100 GB: ask the owner to run K11/O4. 110 GB or under 20 GB free: no new boards or images |
| Traffic | 8 TB sent a month (the provider includes its stated traffic allowance) | over 6 TB; at 8 TB image downloads are refused until next month |
| Backup | 8 GB on the VM disk, at most 14 daily copies | newest copy older than 36 h; `backup.sh` exits 1 if one copy does not fit |

Metrics (Prometheus text, `curl http://127.0.0.1:9091/metrics`): `miref_keeper_stored_bytes`,
`miref_keeper_disk_free_bytes`, `miref_keeper_bytes_sent_month`, `miref_keeper_boards`,
`miref_keeper_connections_open`, `miref_keeper_refusals_total{reason}`. Wire the alerts into the VM's existing
watch job; also alert when the process is down.

## Admin commands

Run on the VM as the service user (`sudo -u miref-keeper miref-keeper ...`; `--data /var/lib/miref-keeper`).

```text
miref-keeper ls   --data /var/lib/miref-keeper             # kept boards
miref-keeper rm   <keep id>  --data ...                    # delete a board
miref-keeper ban  <keep id | node id>  --data ...          # refuse it from now on
miref-keeper unban <keep id | node id> --data ...
```

The keeper cannot read a board, so it cannot moderate content; it can only delete or ban.

## Backup

`backup.sh` runs nightly as root. It archives `/var/lib/miref-keeper` **without `boards/*/blobs/`** to
`/var/backups/miref-keeper/<date>.tar.gz` on the VM's own disk, then deletes the oldest copies until at most 14
remain and the total is under 8 GB. No R2 (owner decision 24/11). A copy on the same disk does not survive losing
the VM: now and then copy the newest archive off the server (`scp <ssh-user>@<host>:/var/backups/miref-keeper/...`,
as root-readable files: `sudo cat` it through ssh).

**Images are not backed up.** After a disk loss the documents come back and member devices upload the missing
images the next time they open the board.

## Restore

1. `systemctl stop miref-keeper`.
2. Move `/var/lib/miref-keeper` aside, take the chosen `/var/backups/miref-keeper/<date>.tar.gz`, extract it into
   a new `/var/lib/miref-keeper`, `chown -R miref-keeper:miref-keeper`, `chmod 0700`.
3. Restore `/etc/miref-keeper/node.key` from the key backup (same node id, so clients still find it).
4. `systemctl start miref-keeper`. A client catches up from its cursor; a member device re-uploads missing images.

## Back up the key

`/etc/miref-keeper/node.key` is the keeper's identity, built into the clients. Losing it means a client update.
Copy it once off the server into the owner's password manager (for example `base64 < node.key`). Once accounts
(wave 8) are on, also back up the account key. Never put either in this repo, on the VM disk backups, or in a log.

## Cost table (spec 14.6)

| Item | Use | Why it costs nothing |
|---|---|---|
| Compute | one process, capped 2 GB and 2 cores | existing Always Free A1 VM |
| Disk | at most 110 GB of the 143 GB free | no new volume (a second volume is the first thing that costs money) |
| Traffic | at most 8 TB a month, enforced | the provider includes its stated traffic allowance |
| Backup | at most 8 GB on the same disk | counted in the 143 GB free |

"Cost 0" ends if: images go to R2 above the free 10 GB (about $0.015 per GB a month, task K11/O4), a second disk
is added, or the traffic budget exceeds your provider limits.
