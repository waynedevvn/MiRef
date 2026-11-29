#!/usr/bin/env python3
"""MiRef commercial licence request API.

Python 3 standard library only. The server binds to loopback and is meant to sit
behind Caddy, which adds X-Forwarded-For / X-Real-IP for the real client.
"""

from __future__ import annotations

import json
import os
import re
import sys
import threading
import time
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Callable, Iterable

MAX_BODY = 8 * 1024
# Keep the sum of these two bounds, plus the main thread, below the unit's
# TasksMax=32. The handler slots include handlers waiting on a body read.
MAX_CONCURRENT_HANDLERS = 16
MAX_NOTIFY_WORKERS = 4
REQUEST_TIMEOUT = 15.0
BODY_READ_TIMEOUT = 10.0
ALLOWED_ORIGIN = "https://miref.e18.us"

FIELD_LIMITS = {
    "name": 200,
    "company": 200,
    "country": 200,
    "email": 254,
    "use": 4000,
    "team_size": 40,
}
HONEYPOT = "website"
EMAIL_RE = re.compile(r"[^@\s]+@[^@\s]+\.[^@\s]+")

MSG_TOO_LARGE = "That request is too large."
MSG_UNREADABLE = "We couldn't read that request."
MSG_UNSUPPORTED = "Unsupported request format."
MSG_TOO_LONG = "That entry is too long."
MSG_NEED_NAME = "Please add your name."
MSG_NEED_EMAIL = "Please add a valid email address."
MSG_NEED_USE = "Please tell us how you plan to use MiRef."
MSG_RATE = "Too many requests. Please try again later."
MSG_STORE = "We couldn't save your request. Please try again."
MSG_NOT_FOUND = "Not found."
MSG_METHOD = "Method not allowed."
MSG_TIMEOUT = "That request took too long."
MSG_ORIGIN = "This form can only be submitted from miref.e18.us."

HTML_TITLES = {
    200: "Request received",
    400: "Request not sent",
    403: "Request not sent",
    408: "Request not sent",
    411: "Request not sent",
    413: "Request not sent",
    415: "Request not sent",
    429: "Too many requests",
    500: "Request not saved",
}
HTML_MESSAGES = {
    200: "Thanks — we have your request. We will reply to the email address you gave us, usually within two business days.",
    400: "Please go back and check the form: your name, a valid email address and how you plan to use MiRef are required, and long entries are not accepted.",
    403: MSG_ORIGIN,
    408: MSG_TIMEOUT,
    411: MSG_UNREADABLE,
    413: MSG_TOO_LARGE,
    415: MSG_UNSUPPORTED,
    429: MSG_RATE,
    500: MSG_STORE,
}


def now_iso() -> str:
    """Current UTC time as an ISO 8601 string with a Z suffix."""
    return datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def wants_html(accept: str) -> bool:
    """True for a native form post that asks for a page, not for the JSON API."""
    value = (accept or "").lower()
    return "text/html" in value and "application/json" not in value


def html_page(status: int) -> bytes:
    """Static human-readable page for native form posts.

    Every word here is a constant: no field, header or error text from the
    request is interpolated into the page.
    """
    title = HTML_TITLES.get(status, "Request not sent")
    message = HTML_MESSAGES.get(status, "We couldn't handle that request. Please go back and try again.")
    return (
        "<!doctype html>\n"
        '<html lang="en">\n'
        "<head>\n"
        '<meta charset="utf-8">\n'
        '<meta name="viewport" content="width=device-width, initial-scale=1">\n'
        f"<title>{title} · MiRef</title>\n"
        "</head>\n"
        "<body>\n"
        "<main>\n"
        f"<h1>{title}</h1>\n"
        f"<p>{message}</p>\n"
        '<p><a href="/licence">Back to the licence page</a></p>\n'
        "</main>\n"
        "</body>\n"
        "</html>\n"
    ).encode("utf-8")


def origin_allowed(origin: str | None) -> bool:
    """Allow a missing Origin or the exact same-origin site; reject the rest.

    Browsers send Origin for form posts, so a foreign site cannot spend a
    visitor's rate-limit quota. Clients without an Origin (curl, some native
    forms) stay allowed; `null` is a browser's opaque origin and is rejected.
    """
    value = (origin or "").strip()
    if not value:
        return True
    if value.lower() == "null":
        return False
    try:
        parts = urllib.parse.urlsplit(value)
        port = parts.port
    except ValueError:
        return False
    if parts.scheme.lower() != "https" or (parts.hostname or "").lower() != "miref.e18.us":
        return False
    if port not in (None, 443):
        return False
    if parts.username or parts.password or parts.path not in ("", "/") or parts.query or parts.fragment:
        return False
    return True


class RateLimiter:
    """Sliding-hour and fixed-UTC-day counters, per IP and globally.

    Only accepted submissions are counted, so a visitor typing a wrong email a
    few times is not locked out.
    """

    def __init__(
        self,
        per_hour: int = 5,
        per_day: int = 20,
        global_per_day: int = 200,
        clock: Callable[[], float] = time.time,
    ) -> None:
        self.per_hour = per_hour
        self.per_day = per_day
        self.global_per_day = global_per_day
        self._clock = clock
        self._lock = threading.Lock()
        self._hour_hits: dict[str, list[float]] = {}
        self._day_hits: dict[tuple[str, str], int] = {}
        self._global_day = ""
        self._global_hits = 0

    @staticmethod
    def _today(now: float) -> str:
        return datetime.fromtimestamp(now, timezone.utc).date().isoformat()

    def hit(self, ip: str) -> tuple[bool, int | None]:
        """Reserve one request slot. Returns (allowed, retry_after_seconds).

        A rejected request must not create an entry for an unseen IP, or a
        flood of distinct addresses would grow the map until midnight even
        though every one of them was refused.
        """
        now = self._clock()
        today = self._today(now)
        with self._lock:
            if today != self._global_day:
                self._global_day = today
                self._global_hits = 0
                self._day_hits = {key: count for key, count in self._day_hits.items() if key[0] == today}
                self._hour_hits = {
                    key: [stamp for stamp in stamps if now - stamp < 3600]
                    for key, stamps in self._hour_hits.items()
                }
                self._hour_hits = {key: stamps for key, stamps in self._hour_hits.items() if stamps}
            hits = [stamp for stamp in self._hour_hits.get(ip, []) if now - stamp < 3600]
            day_count = self._day_hits.get((today, ip), 0)
            if len(hits) >= self.per_hour:
                return False, max(1, int(3600 - (now - hits[0])))
            if day_count >= self.per_day:
                return False, self._seconds_to_utc_midnight(now)
            if self._global_hits >= self.global_per_day:
                return False, self._seconds_to_utc_midnight(now)
            hits.append(now)
            self._hour_hits[ip] = hits
            self._day_hits[(today, ip)] = day_count + 1
            self._global_hits += 1
            return True, None

    def release(self, ip: str) -> None:
        """Give back one slot reserved by `hit` when the request was not stored."""
        now = self._clock()
        today = self._today(now)
        with self._lock:
            if today != self._global_day:
                return  # The counters already reset at midnight.
            hits = self._hour_hits.get(ip)
            if not hits:
                return
            hits.pop()
            if not hits:
                del self._hour_hits[ip]
            key = (today, ip)
            day_count = self._day_hits.get(key, 0)
            if day_count <= 1:
                self._day_hits.pop(key, None)
            else:
                self._day_hits[key] = day_count - 1
            if self._global_hits > 0:
                self._global_hits -= 1

    @staticmethod
    def _seconds_to_utc_midnight(now: float) -> int:
        moment = datetime.fromtimestamp(now, timezone.utc)
        tomorrow = moment.replace(hour=0, minute=0, second=0, microsecond=0).timestamp() + 86400
        return max(1, int(tomorrow - now))


class Notifier:
    """Fire-and-forget POST to an ntfy-compatible endpoint."""

    def __init__(
        self,
        url: str,
        timeout: float = 5.0,
        opener: Callable[..., object] = urllib.request.urlopen,
        max_workers: int = MAX_NOTIFY_WORKERS,
    ) -> None:
        self.url = url
        self.timeout = timeout
        self._opener = opener
        self._slots = threading.BoundedSemaphore(max_workers)

    def send(self, text: str) -> bool:
        try:
            request = urllib.request.Request(
                self.url,
                data=text.encode("utf-8"),
                method="POST",
                headers={
                    "Title": "New MiRef licence request",
                    "Content-Type": "text/plain; charset=utf-8",
                },
            )
            response = self._opener(request, timeout=self.timeout)
            try:
                response.read(256)
            finally:
                close = getattr(response, "close", None)
                if callable(close):
                    close()
            return True
        except Exception:
            # Notifications are best effort: the request is already stored.
            return False

    def send_async(self, text: str) -> bool:
        """Start a worker if one is free; drop the notification otherwise.

        The bound keeps a slow notification endpoint from using the threads
        the request handlers need.
        """
        if not self._slots.acquire(blocking=False):
            return False
        try:
            thread = threading.Thread(
                target=self._send_and_release, args=(text,), name="licence-notify", daemon=True
            )
            thread.start()
        except RuntimeError:
            self._slots.release()
            return False
        return True

    def _send_and_release(self, text: str) -> None:
        try:
            self.send(text)
        finally:
            self._slots.release()


def notification_summary(record: dict) -> str:
    def line(label: str, value: str, limit: int = 300) -> str:
        value = " ".join(value.split())
        if len(value) > limit:
            value = value[: limit - 1] + "…"
        return f"{label}: {value or '—'}"

    return "\n".join(
        (
            "New MiRef commercial licence request",
            line("Name", record["name"]),
            line("Email", record["email"]),
            line("Company", record["company"]),
            line("Country", record["country"]),
            line("Team size", record["team_size"]),
            "Use:",
            " ".join(record["use"].split())[:1000] or "—",
        )
    )


class LicenceApp:
    """Request handling, independent of the HTTP plumbing."""

    def __init__(
        self,
        data_dir: str | os.PathLike[str],
        notify_url: str | None = None,
        notifier: Notifier | None = None,
        per_hour: int = 5,
        per_day: int = 20,
        global_per_day: int = 200,
    ) -> None:
        self.data_dir = Path(data_dir)
        self.notifier = notifier if notifier is not None else (Notifier(notify_url) if notify_url else None)
        self.limiter = RateLimiter(per_hour=per_hour, per_day=per_day, global_per_day=global_per_day)
        self._write_lock = threading.Lock()

    def submit(
        self,
        body: bytes,
        content_type: str,
        ip: str,
        origin: str | None = None,
    ) -> tuple[int, dict, int | None]:
        """Handle one POST body. Returns (status, json payload, retry_after)."""
        if not origin_allowed(origin):
            return 403, {"ok": False, "error": MSG_ORIGIN}, None
        kind = (content_type or "").split(";", 1)[0].strip().lower()
        if kind not in ("application/json", "application/x-www-form-urlencoded"):
            return 415, {"ok": False, "error": MSG_UNSUPPORTED}, None
        data = self._parse(body, kind)
        if data is None:
            return 400, {"ok": False, "error": MSG_UNREADABLE}, None

        # Bots that fill the hidden field get the ordinary success answer, but
        # nothing is stored or counted.
        honeypot = data.get(HONEYPOT)
        if honeypot is not None and (not isinstance(honeypot, str) or honeypot.strip()):
            return 200, {"ok": True}, None

        clean = self._clean(data)
        if isinstance(clean, str):
            return 400, {"ok": False, "error": clean}, None

        if not clean["name"]:
            return 400, {"ok": False, "error": MSG_NEED_NAME}, None
        if not clean["email"] or not EMAIL_RE.fullmatch(clean["email"]):
            return 400, {"ok": False, "error": MSG_NEED_EMAIL}, None
        if not clean["use"]:
            return 400, {"ok": False, "error": MSG_NEED_USE}, None

        allowed, retry_after = self.limiter.hit(ip)
        if not allowed:
            return 429, {"ok": False, "error": MSG_RATE}, retry_after

        record = {"time": now_iso(), "ip": ip, **clean}
        try:
            self._append(record)
        except OSError:
            # The visitor gets no request on file, so the reserved slot goes
            # back: a retry after storage recovers must not be rate limited.
            self.limiter.release(ip)
            return 500, {"ok": False, "error": MSG_STORE}, None

        if self.notifier is not None:
            try:
                self.notifier.send_async(notification_summary(record))
            except Exception:
                pass
        return 200, {"ok": True}, None

    @staticmethod
    def _parse(body: bytes, kind: str) -> dict | None:
        try:
            text = body.decode("utf-8")
            if kind == "application/json":
                data = json.loads(text)
            else:
                pairs = urllib.parse.parse_qs(text, keep_blank_values=True, max_num_fields=40)
                data = {key: values[0] for key, values in pairs.items()}
        except (UnicodeDecodeError, ValueError):
            return None
        return data if isinstance(data, dict) else None

    @staticmethod
    def _clean(data: dict) -> dict | str:
        clean: dict[str, str] = {}
        for field, limit in FIELD_LIMITS.items():
            value = data.get(field, "")
            if value is None:
                value = ""
            if not isinstance(value, str):
                return MSG_UNREADABLE
            value = value.strip()
            if len(value) > limit:
                return MSG_TOO_LONG
            clean[field] = value
        return clean

    def _append(self, record: dict) -> None:
        self.data_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        path = self.data_dir / "requests.jsonl"
        line = (json.dumps(record, ensure_ascii=False) + "\n").encode("utf-8")
        with self._write_lock:
            descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
            try:
                start = os.fstat(descriptor).st_size
                try:
                    self._write_all(descriptor, line)
                except OSError:
                    # A partial line would corrupt the next record, so put the
                    # file back to its previous length before reporting the
                    # failure.
                    try:
                        os.ftruncate(descriptor, start)
                    except OSError:
                        pass
                    raise
            finally:
                os.close(descriptor)
            try:
                os.chmod(path, 0o600)
            except OSError:
                pass

    @staticmethod
    def _write_all(descriptor: int, line: bytes) -> None:
        written = 0
        while written < len(line):
            count = os.write(descriptor, line[written:])
            if count <= 0:
                raise OSError("short write to requests.jsonl")
            written += count


def client_ip(handler: BaseHTTPRequestHandler) -> str:
    """Real client IP from Caddy's headers; the server only listens on loopback."""
    forwarded = handler.headers.get("X-Forwarded-For", "")
    candidate = forwarded.split(",", 1)[0].strip() if forwarded else ""
    if not candidate:
        candidate = handler.headers.get("X-Real-IP", "").strip()
    if not candidate:
        candidate = handler.client_address[0]
    if candidate.startswith("["):
        end = candidate.find("]")
        if end > 0:
            candidate = candidate[1:end]
    elif candidate.count(":") == 1 and "." in candidate:
        host, _, port = candidate.partition(":")
        if port.isdigit():
            candidate = host
    return candidate[:64] or "unknown"


class Handler(BaseHTTPRequestHandler):
    server_version = "miref-licence"
    sys_version = ""
    # Bounds a stalled header read or an idle keep-alive connection.
    timeout = REQUEST_TIMEOUT

    @property
    def app(self) -> LicenceApp:
        return self.server.app  # type: ignore[attr-defined]

    def do_GET(self) -> None:
        self._dispatch("GET")

    def do_POST(self) -> None:
        self._dispatch("POST")

    def do_HEAD(self) -> None:
        self._dispatch("HEAD")

    def do_PUT(self) -> None:
        self._dispatch("PUT")

    def do_PATCH(self) -> None:
        self._dispatch("PATCH")

    def do_DELETE(self) -> None:
        self._dispatch("DELETE")

    def do_OPTIONS(self) -> None:
        self._dispatch("OPTIONS")

    def _dispatch(self, method: str) -> None:
        path = urllib.parse.urlsplit(self.path).path
        if path == "/api/licence/health":
            if method == "GET":
                self._respond(200, b"ok", "text/plain; charset=utf-8")
            else:
                self._method_not_allowed("GET")
        elif path == "/api/licence":
            if method == "POST":
                self._handle_submit()
            else:
                self._method_not_allowed("POST")
        else:
            self._json(404, {"ok": False, "error": MSG_NOT_FOUND})

    def _handle_submit(self) -> None:
        raw_length = self.headers.get("Content-Length")
        try:
            length = int(raw_length) if raw_length is not None else -1
        except ValueError:
            length = -1
        if length < 0:
            self._submit_result(411, {"ok": False, "error": MSG_UNREADABLE})
            self.close_connection = True
            return
        if length > MAX_BODY:
            self._submit_result(413, {"ok": False, "error": MSG_TOO_LARGE})
            self.close_connection = True
            return
        try:
            body = self._read_body(length)
        except TimeoutError:
            self._submit_result(408, {"ok": False, "error": MSG_TIMEOUT})
            self.close_connection = True
            return
        except OSError:
            # The peer went away mid-body; there is nobody to answer.
            self.close_connection = True
            return
        if body is None:
            self._submit_result(400, {"ok": False, "error": MSG_UNREADABLE})
            self.close_connection = True
            return
        try:
            status, payload, retry_after = self.app.submit(
                body,
                self.headers.get("Content-Type", ""),
                client_ip(self),
                origin=self.headers.get("Origin"),
            )
        except Exception:
            status, payload, retry_after = 500, {"ok": False, "error": MSG_STORE}, None
        self._submit_result(status, payload, retry_after)

    def _read_body(self, length: int) -> bytes | None:
        """Read exactly `length` bytes under one deadline for the whole body.

        A socket timeout alone is reset by every successful read, so a client
        trickling one byte per timeout would hold the thread forever. The
        deadline is computed once and reused as the socket timeout for each
        read; `read1` returns whatever is available instead of blocking for
        the full request.
        """
        body_read_timeout = float(getattr(self.server, "body_read_timeout", BODY_READ_TIMEOUT))
        deadline = time.monotonic() + body_read_timeout
        chunks: list[bytes] = []
        remaining = length
        try:
            while remaining > 0:
                left = deadline - time.monotonic()
                if left <= 0:
                    raise TimeoutError("request body read deadline exceeded")
                self.connection.settimeout(left)
                chunk = self.rfile.read1(remaining)
                if not chunk:
                    return None
                chunks.append(chunk)
                remaining -= len(chunk)
            return b"".join(chunks)
        finally:
            self.connection.settimeout(self.timeout)

    def _submit_result(self, status: int, payload: dict, retry_after: int | None = None) -> None:
        """Answer a native form post with a page, and the fetch form with JSON."""
        if wants_html(self.headers.get("Accept", "")):
            self._html(status, retry_after)
        else:
            self._json(status, payload, retry_after)

    def _html(self, status: int, retry_after: int | None = None) -> None:
        headers = {"Cache-Control": "no-store", "X-Content-Type-Options": "nosniff"}
        if retry_after is not None:
            headers["Retry-After"] = str(retry_after)
        self._respond(status, html_page(status), "text/html; charset=utf-8", headers)

    def _method_not_allowed(self, allow: str) -> None:
        self._json(
            405,
            {"ok": False, "error": MSG_METHOD},
            extra_headers={"Allow": allow},
        )

    def _json(
        self,
        status: int,
        payload: dict,
        retry_after: int | None = None,
        extra_headers: dict[str, str] | None = None,
    ) -> None:
        body = json.dumps(payload).encode("utf-8")
        headers = {"Cache-Control": "no-store", "X-Content-Type-Options": "nosniff"}
        if retry_after is not None:
            headers["Retry-After"] = str(retry_after)
        if extra_headers:
            headers.update(extra_headers)
        self._respond(status, body, "application/json; charset=utf-8", headers)

    def _respond(
        self,
        status: int,
        body: bytes,
        content_type: str,
        extra_headers: dict[str, str] | None = None,
    ) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        for name, value in (extra_headers or {}).items():
            self.send_header(name, value)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def log_message(self, fmt: str, *args: object) -> None:
        sys.stderr.write("%s %s\n" % (self.address_string(), fmt % args))


OVERLOAD_RESPONSE = (
    b"HTTP/1.1 503 Service Unavailable\r\n"
    b"Retry-After: 30\r\n"
    b"Content-Length: 0\r\n"
    b"Connection: close\r\n"
    b"\r\n"
)


class LicenceServer(ThreadingHTTPServer):
    """Threaded server with a hard bound on concurrent request handlers."""

    daemon_threads = True

    def __init__(self, server_address: tuple[str, int], handler: type[Handler], app: LicenceApp) -> None:
        super().__init__(server_address, handler)
        self.app = app
        self.body_read_timeout = BODY_READ_TIMEOUT
        self.handler_slots = threading.BoundedSemaphore(MAX_CONCURRENT_HANDLERS)

    def process_request(self, request: object, client_address: tuple[str, int]) -> None:
        # Over capacity, answer without starting another thread; accepting
        # more threads is what would push the unit past TasksMax.
        if not self.handler_slots.acquire(blocking=False):
            self._reject_overloaded(request)
            return
        try:
            super().process_request(request, client_address)  # type: ignore[arg-type]
        except BaseException:
            self.handler_slots.release()
            raise

    def process_request_thread(self, request: object, client_address: tuple[str, int]) -> None:
        try:
            super().process_request_thread(request, client_address)  # type: ignore[arg-type]
        finally:
            self.handler_slots.release()

    def _reject_overloaded(self, request: object) -> None:
        try:
            request.sendall(OVERLOAD_RESPONSE)  # type: ignore[attr-defined]
        except OSError:
            pass
        finally:
            self.shutdown_request(request)  # type: ignore[arg-type]


def build_server(
    port: int,
    data_dir: str | os.PathLike[str],
    notify_url: str | None = None,
    handler: type[Handler] = Handler,
    body_read_timeout: float = BODY_READ_TIMEOUT,
    **limits: int,
) -> LicenceServer:
    server = LicenceServer(("127.0.0.1", port), handler, LicenceApp(data_dir, notify_url=notify_url, **limits))
    server.body_read_timeout = body_read_timeout
    return server


def main(argv: Iterable[str] | None = None) -> int:
    try:
        port = int(os.environ.get("PORT", "4820"))
    except ValueError:
        print("PORT must be an integer", file=sys.stderr)
        return 2
    data_dir = os.environ.get("DATA_DIR", "/var/lib/miref-licence")
    notify_url = os.environ.get("NOTIFY_URL", "").strip() or None
    server = build_server(port, data_dir, notify_url=notify_url)
    print(f"miref-licence listening on 127.0.0.1:{port}", file=sys.stderr)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
