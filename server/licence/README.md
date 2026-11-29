# MiRef commercial licence API

Receives commercial-licence requests from the form at
<https://miref.e18.us/licence>, appends them to a JSONL file and optionally
sends a notification.

Python 3.10 or newer, standard library only. No pip packages, no build step.

## Files

| File | Purpose |
| --- | --- |
| `licence_server.py` | HTTP API (`POST /api/licence`, `GET /api/licence/health`) |
| `test_licence_server.py` | Unit and HTTP tests |
| `miref-licence.service` | systemd unit (DynamicUser, hardened) |
| `Caddyfile.snippet` | Route to paste into the existing `miref.e18.us` site block |

## API

`POST /api/licence` with `Content-Type: application/json` or
`application/x-www-form-urlencoded`.

Fields: `name`, `email`, `use` are required; `company`, `country`,
`team_size` are optional. `website` is the honeypot: when it is filled the
server answers `{"ok": true}` and stores nothing.

Responses are JSON:

- `200 {"ok": true}` — saved (or honeypot).
- `400 {"ok": false, "error": "..."}` — missing/invalid/too-long field.
- `403` — the `Origin` header is foreign or `null`.
- `408` — the request body took longer than the server's read deadline.
- `413` — body over 8 KB.
- `415` — body is neither JSON nor form encoded.
- `429` — rate limited; `Retry-After` is set.
- `500` — the JSONL file could not be written; the rate-limit slot is released.

A native form post (no JavaScript) asks for `text/html` in `Accept` and gets a
small static confirmation or correction page instead of JSON, so an applicant
never lands on `{"ok":true}`. The page contains only fixed text: no field is
echoed back. The `fetch` path sends `Accept: application/json` and keeps the
JSON responses.

`GET /api/licence/health` returns `200 ok` as `text/plain`. Every other method
or path gets `405` or `404`. Over capacity the server answers `503` before it
starts another handler thread.

Limits: 8 KB request body; 200 characters each for name/company/country,
254 for email, 4000 for use. Rate limits are 5 accepted requests per hour per
IP, 20 per day per IP and 200 per day globally. The counts live in memory and
reset when the service restarts. A refused request does not create an entry for
an unseen IP, and a failed append gives its reserved slot back.

`Origin` policy: a missing `Origin` (curl, some native clients) is allowed, as
is `https://miref.e18.us` (with or without `:443`). Anything else, including
`null`, is rejected with `403` before the rate limiter runs, so another website
cannot spend a visitor's quota.

Slow clients: the handler aborts a body read after 10 seconds in total (not
just per socket read), header/idle reads time out after 15 seconds, at most 16
request handlers run at once, and at most 4 notification workers run at once.
All of these stay below the unit's `TasksMax=32`.

## Install

The service is small enough to live in `/opt/miref-licence`:

```sh
sudo install -d -m 0755 /opt/miref-licence
sudo install -m 0644 licence_server.py /opt/miref-licence/licence_server.py
sudo install -m 0644 miref-licence.service /etc/systemd/system/miref-licence.service
sudo systemctl daemon-reload
sudo systemctl enable --now miref-licence
```

`DynamicUser=yes` and `StateDirectory=miref-licence` create and own
`/var/lib/miref-licence` on first start; there is no account to make by hand.
The data file is `/var/lib/miref-licence/requests.jsonl`, mode `0600`.

Check it before touching Caddy:

```sh
curl -fsS http://127.0.0.1:4820/api/licence/health   # -> ok
journalctl -u miref-licence -e
```

## Notification (optional)

Create `/etc/miref-licence.env` (mode `0600`, read by the unit) with one line:

```sh
NOTIFY_URL=https://ntfy.sh/miref-licence-<random-topic>
```

The server POSTs a short plain-text summary to that URL, with the header
`Title: New MiRef licence request`, in a background thread with a 5 second
timeout. At most four notification workers run at once; if they are all busy
the notification is skipped. Any failure is ignored: the request has already
been stored and the visitor still sees success.

## Caddy

Open `/etc/caddy/Caddyfile`, find the `miref.e18.us { ... }` block and apply
`Caddyfile.snippet`:

1. Add the two `handle` blocks for `POST /api/licence` and
   `GET /api/licence/health` before the static file handler.
2. Replace `@badmethod not method GET HEAD` with the block form that also
   excludes the two API paths. The snippet adds an exact method+path 405 guard
   for both API paths, ordered before the static fallback, so a `POST` to the
   health check or a `PUT` to the submission endpoint is a 405 from Caddy even
   if the backend is down.
3. Validate and reload:

```sh
caddy validate --config /etc/caddy/Caddyfile
sudo systemctl reload caddy
```

`request_body { max_size 16KB }` needs Caddy 2.10 or newer (it is marked
experimental there). Check `caddy version`. Both licence `handle` blocks also
carry their own upstream timeouts in a `reverse_proxy { transport http { ... } }`
block: `dial_timeout 3s`, `response_header_timeout 15s`, `read_timeout 15s` and
`write_timeout 15s`. They are scoped to the licence routes, so do not add a
global `servers { timeouts { ... } }` block: it would change every site
on the server and is not needed here. The Python handler enforces its own
10 second body-read deadline as well.

Smoke test through the public host:

```sh
curl -fsS https://miref.e18.us/api/licence/health
curl -i -X POST https://miref.e18.us/api/licence \
  -H 'Content-Type: application/json' \
  -d '{"name":"Test","email":"test@example.com","use":"Smoke test"}'
curl -i https://miref.e18.us/          # still 200
curl -i -X POST https://miref.e18.us/styles.css   # still 405
```

The reverse proxy appends the client address to `X-Forwarded-For`. The Python
server trusts that header only because it binds to `127.0.0.1`; never expose
port 4820 directly.

## Tests

From the repo root:

```sh
python3 -I -m unittest discover server/licence
```

The HTTP tests start the real server through `build_server` on an ephemeral
loopback port and use a temporary data directory; no network access is needed.
Application cases call `LicenceApp.submit` and `RateLimiter.hit` directly
instead of paying for a server per case.

## Operations

- Backup: copy `requests.jsonl` (it is append-only).
- Retention: there is no rotation; trim the file if needed.
- Update: copy the new `licence_server.py` to `/opt/miref-licence/`, then
  `sudo systemctl restart miref-licence`.
- Logs: `journalctl -u miref-licence` (request lines, no form contents).
