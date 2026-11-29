#!/usr/bin/env python3
"""Tests for the MiRef licence API. Run from the repo root:

    python3 -I -m unittest discover server/licence

Application cases call `LicenceApp.submit` / `RateLimiter.hit` directly; the
HTTP cases keep to routing, headers and body framing and use `build_server`,
the same factory the service uses.
"""

from __future__ import annotations

import errno
import http.client
import json
import os
import socket
import stat
import sys
import tempfile
import threading
import unittest
import urllib.parse
from datetime import datetime
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import licence_server  # noqa: E402


def valid_fields(**overrides: str) -> dict:
    fields = {
        "name": "Ada Lovelace",
        "email": "ada@example.com",
        "company": "Analytical Engines",
        "country": "United Kingdom",
        "team_size": "2–10",
        "use": "Ship a game with references organised in MiRef.",
    }
    fields.update(overrides)
    return fields


class RecordingNotifier:
    def __init__(self, fail: bool = False) -> None:
        self.fail = fail
        self.sent: list[str] = []

    def send_async(self, text: str) -> None:
        if self.fail:
            raise RuntimeError("notify is down")
        self.sent.append(text)


class QuietHandler(licence_server.Handler):
    def log_message(self, fmt: str, *args: object) -> None:
        pass


class FakeResponse:
    def read(self, size: int = -1) -> bytes:
        return b""

    def close(self) -> None:
        pass


class AppTest(unittest.TestCase):
    """Application-level tests: no sockets, no server thread."""

    per_hour = 100
    per_day = 1000
    global_per_day = 1000
    notifier_factory = staticmethod(lambda: None)

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.notifier = self.notifier_factory()
        self.app = self.make_app()

    def make_app(self, **limits: int) -> licence_server.LicenceApp:
        options = {
            "per_hour": self.per_hour,
            "per_day": self.per_day,
            "global_per_day": self.global_per_day,
        }
        options.update(limits)
        return licence_server.LicenceApp(self.tmp.name, notifier=self.notifier, **options)

    def submit(
        self,
        fields: dict,
        ip: str = "203.0.113.7",
        origin: str | None = None,
    ) -> tuple[int, dict, int | None]:
        return self.app.submit(
            json.dumps(fields).encode("utf-8"), "application/json", ip, origin=origin
        )

    def submit_form(
        self,
        fields: dict,
        ip: str = "203.0.113.7",
        origin: str | None = None,
    ) -> tuple[int, dict, int | None]:
        return self.app.submit(
            urllib.parse.urlencode(fields).encode("utf-8"),
            "application/x-www-form-urlencoded",
            ip,
            origin=origin,
        )

    def stored_lines(self) -> list[dict]:
        path = Path(self.tmp.name) / "requests.jsonl"
        if not path.exists():
            return []
        return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


class HttpTest(unittest.TestCase):
    """HTTP tests through the production factory."""

    per_hour = 100
    per_day = 1000
    global_per_day = 1000
    body_read_timeout = licence_server.BODY_READ_TIMEOUT

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.httpd = licence_server.build_server(
            0,
            self.tmp.name,
            handler=QuietHandler,
            body_read_timeout=self.body_read_timeout,
            per_hour=self.per_hour,
            per_day=self.per_day,
            global_per_day=self.global_per_day,
        )
        self.thread = threading.Thread(
            target=self.httpd.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True
        )
        self.thread.start()
        self.addCleanup(self._stop)
        self.port = self.httpd.server_address[1]

    def _stop(self) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(2)

    def request(
        self,
        method: str,
        path: str,
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
    ) -> tuple[int, dict[str, str], bytes]:
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        try:
            connection.request(method, path, body=body, headers=headers or {})
            response = connection.getresponse()
            data = response.read()
            return response.status, {key.lower(): value for key, value in response.getheaders()}, data
        finally:
            connection.close()

    def post_json(
        self,
        fields: dict,
        ip: str = "203.0.113.7",
        origin: str | None = None,
    ) -> tuple[int, dict[str, str], dict]:
        headers = {"Content-Type": "application/json", "Accept": "application/json", "X-Forwarded-For": ip}
        if origin is not None:
            headers["Origin"] = origin
        status, response_headers, raw = self.request(
            "POST", "/api/licence", json.dumps(fields).encode("utf-8"), headers
        )
        return status, response_headers, json.loads(raw)

    def stored_lines(self) -> list[dict]:
        path = Path(self.tmp.name) / "requests.jsonl"
        if not path.exists():
            return []
        return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


class StorageTests(AppTest):
    notifier_factory = staticmethod(RecordingNotifier)

    def test_valid_json_is_stored_with_metadata_and_mode(self) -> None:
        status, payload, retry_after = self.submit(valid_fields())
        self.assertEqual(200, status)
        self.assertEqual({"ok": True}, payload)
        self.assertIsNone(retry_after)

        status, _, _ = self.submit(valid_fields(name="Grace Hopper"), ip="198.51.100.9")
        self.assertEqual(200, status)

        lines = self.stored_lines()
        self.assertEqual(2, len(lines))
        first = lines[0]
        self.assertEqual("Ada Lovelace", first["name"])
        self.assertEqual("ada@example.com", first["email"])
        self.assertEqual("Analytical Engines", first["company"])
        self.assertEqual("United Kingdom", first["country"])
        self.assertEqual("2–10", first["team_size"])
        self.assertEqual(valid_fields()["use"], first["use"])
        self.assertEqual("203.0.113.7", first["ip"])
        self.assertTrue(first["time"].endswith("Z"))
        self.assertIsNotNone(datetime.fromisoformat(first["time"].replace("Z", "+00:00")))
        self.assertEqual("198.51.100.9", lines[1]["ip"])

        mode = stat.S_IMODE((Path(self.tmp.name) / "requests.jsonl").stat().st_mode)
        self.assertEqual(0o600, mode)
        self.assertEqual(2, len(self.notifier.sent))
        self.assertIn("Ada Lovelace", self.notifier.sent[0])

    def test_form_encoded_body_is_accepted(self) -> None:
        status, payload, _ = self.submit_form(valid_fields(), ip="127.0.0.1")
        self.assertEqual(200, status)
        self.assertEqual({"ok": True}, payload)
        self.assertEqual(1, len(self.stored_lines()))
        self.assertEqual("127.0.0.1", self.stored_lines()[0]["ip"])


class ValidationTests(AppTest):
    def test_missing_or_invalid_fields_are_rejected(self) -> None:
        cases = {
            "name": ({**valid_fields(), "name": "  "}, licence_server.MSG_NEED_NAME),
            "email missing": ({**valid_fields(), "email": ""}, licence_server.MSG_NEED_EMAIL),
            "email shape": ({**valid_fields(), "email": "not-an-email"}, licence_server.MSG_NEED_EMAIL),
            "use": ({**valid_fields(), "use": "   "}, licence_server.MSG_NEED_USE),
            "use missing": ({key: value for key, value in valid_fields().items() if key != "use"}, licence_server.MSG_NEED_USE),
        }
        for label, (fields, message) in cases.items():
            with self.subTest(label):
                status, payload, _ = self.submit(fields)
                self.assertEqual(400, status)
                self.assertEqual({"ok": False, "error": message}, payload)
        self.assertEqual([], self.stored_lines())

    def test_field_length_caps(self) -> None:
        long_email = "a" * 243 + "@example.com"
        cases = {
            "name": valid_fields(name="n" * 201),
            "company": valid_fields(company="c" * 201),
            "country": valid_fields(country="x" * 201),
            "email": valid_fields(email=long_email),
            "use": valid_fields(use="u" * 4001),
        }
        self.assertEqual(255, len(long_email))
        for label, fields in cases.items():
            with self.subTest(label):
                status, payload, _ = self.submit(fields)
                self.assertEqual(400, status)
                self.assertEqual({"ok": False, "error": licence_server.MSG_TOO_LONG}, payload)
        self.assertEqual([], self.stored_lines())

    def test_non_string_field_is_rejected(self) -> None:
        status, payload, _ = self.submit({**valid_fields(), "name": ["nested"]})
        self.assertEqual(400, status)
        self.assertEqual(licence_server.MSG_UNREADABLE, payload["error"])

    def test_bad_content_type_and_bodies_are_rejected(self) -> None:
        cases = (
            ("text", b"name=x", "text/plain", 415),
            ("malformed json", b'{"name":', "application/json", 400),
            ("json array", b"[]", "application/json", 400),
        )
        for label, body, content_type, expected in cases:
            with self.subTest(label):
                status, payload, _ = self.app.submit(body, content_type, "203.0.113.7")
                self.assertEqual(expected, status)
                self.assertFalse(payload["ok"])

    def test_honeypot_pretends_success_and_stores_nothing(self) -> None:
        status, payload, _ = self.submit({**valid_fields(), "website": "https://spam.example"})
        self.assertEqual(200, status)
        self.assertEqual({"ok": True}, payload)
        self.assertEqual([], self.stored_lines())

        status, payload, _ = self.submit({**valid_fields(), "website": 1})
        self.assertEqual(200, status)
        self.assertEqual({"ok": True}, payload)
        self.assertEqual([], self.stored_lines())
        self.assertEqual(0, self.app.limiter._global_hits)


class OriginTests(AppTest):
    def test_foreign_and_null_origins_are_rejected_before_counting(self) -> None:
        cases = (
            "https://evil.example",
            "null",
            "NULL",
            "http://miref.e18.us",
            "https://miref.e18.us.evil.example",
            "https://miref.e18.us:8443",
            "https://miref.e18.us/licence",
        )
        for origin in cases:
            with self.subTest(origin):
                status, payload, _ = self.submit(valid_fields(), origin=origin)
                self.assertEqual(403, status)
                self.assertEqual(licence_server.MSG_ORIGIN, payload["error"])
        self.assertEqual([], self.stored_lines())
        self.assertEqual(0, self.app.limiter._global_hits)
        self.assertEqual({}, self.app.limiter._hour_hits)

    def test_missing_and_same_origin_are_allowed(self) -> None:
        for index, origin in enumerate((None, "", "https://miref.e18.us", "https://miref.e18.us:443")):
            with self.subTest(origin=origin):
                status, _, _ = self.submit(valid_fields(), ip=f"198.51.100.{index + 1}", origin=origin)
                self.assertEqual(200, status)
        self.assertEqual(4, len(self.stored_lines()))


class HourlyLimitTests(AppTest):
    per_hour = 2

    def test_per_ip_hourly_limit(self) -> None:
        self.assertEqual(200, self.submit(valid_fields())[0])
        self.assertEqual(200, self.submit(valid_fields())[0])
        status, payload, retry_after = self.submit(valid_fields())
        self.assertEqual(429, status)
        self.assertEqual(licence_server.MSG_RATE, payload["error"])
        self.assertIsNotNone(retry_after)
        self.assertGreater(retry_after or 0, 0)
        self.assertEqual(2, len(self.stored_lines()))

        self.assertEqual(200, self.submit(valid_fields(), ip="198.51.100.5")[0])


class DailyLimitTests(AppTest):
    per_day = 1

    def test_per_ip_daily_limit(self) -> None:
        self.assertEqual(200, self.submit(valid_fields())[0])
        status, payload, retry_after = self.submit(valid_fields())
        self.assertEqual(429, status)
        self.assertEqual(licence_server.MSG_RATE, payload["error"])
        self.assertGreater(retry_after or 0, 0)

        self.assertEqual(200, self.submit(valid_fields(), ip="198.51.100.5")[0])


class GlobalLimitTests(AppTest):
    global_per_day = 1

    def test_global_daily_limit(self) -> None:
        self.assertEqual(200, self.submit(valid_fields(), ip="198.51.100.5")[0])
        status, payload, _ = self.submit(valid_fields(), ip="198.51.100.6")
        self.assertEqual(429, status)
        self.assertEqual(licence_server.MSG_RATE, payload["error"])
        self.assertEqual({"198.51.100.5"}, set(self.app.limiter._hour_hits))


class QuotaReleaseTests(AppTest):
    def test_failed_append_releases_the_reservation_for_a_retry(self) -> None:
        self.app = self.make_app(per_hour=1, per_day=1, global_per_day=1)
        real_append = self.app._append
        failures = []

        def flaky(record: dict) -> None:
            if not failures:
                failures.append(record)
                raise OSError(errno.ENOSPC, "no space left")
            real_append(record)

        self.app._append = flaky  # type: ignore[method-assign]
        status, payload, _ = self.submit(valid_fields())
        self.assertEqual(500, status)
        self.assertEqual(licence_server.MSG_STORE, payload["error"])
        self.assertEqual([], self.stored_lines())

        status, payload, _ = self.submit(valid_fields())
        self.assertEqual(200, status)
        self.assertEqual({"ok": True}, payload)
        self.assertEqual(1, len(self.stored_lines()))
        self.assertEqual(1, self.app.limiter._global_hits)
        self.assertEqual(1, sum(self.app.limiter._day_hits.values()))
        self.assertEqual(1, sum(len(hits) for hits in self.app.limiter._hour_hits.values()))


class ShortWriteTests(AppTest):
    def test_partial_write_is_finished(self) -> None:
        real_write = os.write
        calls: list[int] = []

        def short(fd: int, data: bytes) -> int:
            if not calls:
                calls.append(fd)
                return real_write(fd, data[: len(data) // 2])
            return real_write(fd, data)

        with mock.patch.object(licence_server.os, "write", short):
            status, _, _ = self.submit(valid_fields())
        self.assertEqual(200, status)
        lines = self.stored_lines()
        self.assertEqual(1, len(lines))
        self.assertEqual("Ada Lovelace", lines[0]["name"])

    def test_failed_write_truncates_back_to_the_previous_record(self) -> None:
        self.assertEqual(200, self.submit(valid_fields(name="Ada Lovelace"))[0])
        real_write = os.write
        calls: list[int] = []

        def failing(fd: int, data: bytes) -> int:
            if not calls:
                calls.append(fd)
                real_write(fd, data[:5])
                raise OSError(errno.ENOSPC, "no space left")
            return real_write(fd, data)

        with mock.patch.object(licence_server.os, "write", failing):
            status, payload, _ = self.submit(valid_fields(name="Grace Hopper"))
        self.assertEqual(500, status)
        self.assertEqual(licence_server.MSG_STORE, payload["error"])

        lines = self.stored_lines()
        self.assertEqual(1, len(lines))
        self.assertEqual("Ada Lovelace", lines[0]["name"])

        status, _, _ = self.submit(valid_fields(name="Grace Hopper"))
        self.assertEqual(200, status)
        self.assertEqual(2, len(self.stored_lines()))


class NotifyFailureTests(AppTest):
    notifier_factory = staticmethod(lambda: RecordingNotifier(fail=True))

    def test_notify_failure_does_not_reject_the_request(self) -> None:
        status, payload, _ = self.submit(valid_fields())
        self.assertEqual(200, status)
        self.assertEqual({"ok": True}, payload)
        self.assertEqual(1, len(self.stored_lines()))


class HttpRoutingTests(HttpTest):
    def test_health(self) -> None:
        status, headers, raw = self.request("GET", "/api/licence/health")
        self.assertEqual(200, status)
        self.assertEqual(b"ok", raw)
        self.assertTrue(headers["content-type"].startswith("text/plain"))

    def test_methods_and_unknown_paths(self) -> None:
        cases = (
            ("GET", "/api/licence", 405, "POST"),
            ("POST", "/api/licence/health", 405, "GET"),
            ("PUT", "/api/licence", 405, "POST"),
            ("GET", "/nope", 404, None),
            ("POST", "/nope", 404, None),
        )
        for method, path, expected, allow in cases:
            with self.subTest(method=method, path=path):
                status, headers, _ = self.request(method, path, b"" if method == "POST" else None)
                self.assertEqual(expected, status)
                if allow:
                    self.assertEqual(allow, headers["allow"])

    def test_json_response_headers(self) -> None:
        status, headers, _ = self.post_json(valid_fields())
        self.assertEqual(200, status)
        self.assertEqual("application/json; charset=utf-8", headers["content-type"])
        self.assertEqual("no-store", headers["cache-control"])
        self.assertEqual("nosniff", headers["x-content-type-options"])


class HttpClientIpTests(HttpTest):
    def test_forwarded_for_and_x_real_ip(self) -> None:
        self.assertEqual(200, self.post_json(valid_fields())[0])
        self.assertEqual(200, self.post_json(valid_fields(name="Grace"), ip="198.51.100.9")[0])
        status, _, _ = self.request(
            "POST",
            "/api/licence",
            json.dumps(valid_fields(name="Alan")).encode(),
            {"Content-Type": "application/json", "X-Real-IP": "192.0.2.44"},
        )
        self.assertEqual(200, status)
        lines = self.stored_lines()
        self.assertEqual("203.0.113.7", lines[0]["ip"])
        self.assertEqual("198.51.100.9", lines[1]["ip"])
        self.assertEqual("192.0.2.44", lines[2]["ip"])


class HttpRateLimitTests(HttpTest):
    per_hour = 1

    def test_rate_limit_sets_retry_after_header(self) -> None:
        self.assertEqual(200, self.post_json(valid_fields())[0])
        status, headers, payload = self.post_json(valid_fields())
        self.assertEqual(429, status)
        self.assertEqual(licence_server.MSG_RATE, payload["error"])
        self.assertGreater(int(headers["retry-after"]), 0)


class HttpBodyCapTests(HttpTest):
    def test_oversized_body_is_rejected_before_reading(self) -> None:
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        try:
            connection.putrequest("POST", "/api/licence")
            connection.putheader("Content-Type", "application/json")
            connection.putheader("Content-Length", str(licence_server.MAX_BODY + 1))
            connection.endheaders()
            response = connection.getresponse()
            raw = response.read()
        finally:
            connection.close()
        self.assertEqual(413, response.status)
        self.assertEqual({"ok": False, "error": licence_server.MSG_TOO_LARGE}, json.loads(raw))
        self.assertEqual([], self.stored_lines())


class HttpSlowBodyTests(HttpTest):
    body_read_timeout = 0.2

    def test_stalled_body_gets_a_408_and_closes(self) -> None:
        sock = socket.create_connection(("127.0.0.1", self.port), timeout=5)
        try:
            sock.sendall(
                b"POST /api/licence HTTP/1.1\r\n"
                b"Host: 127.0.0.1\r\n"
                b"Content-Type: application/json\r\n"
                b"Content-Length: 100\r\n"
                b"\r\n"
                b'{"name": "Ada"'
            )
            chunks = []
            while True:
                chunk = sock.recv(4096)
                if not chunk:
                    break
                chunks.append(chunk)
        finally:
            sock.close()
        raw = b"".join(chunks)
        self.assertIn(b" 408 ", raw.split(b"\r\n", 1)[0])
        self.assertIn(licence_server.MSG_TIMEOUT.encode("utf-8"), raw)
        self.assertEqual([], self.stored_lines())


class HttpNativeFormTests(HttpTest):
    def test_success_returns_a_static_html_page(self) -> None:
        status, headers, raw = self.request(
            "POST",
            "/api/licence",
            urllib.parse.urlencode(valid_fields()).encode("utf-8"),
            {
                "Content-Type": "application/x-www-form-urlencoded",
                "Accept": "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                "Origin": licence_server.ALLOWED_ORIGIN,
            },
        )
        self.assertEqual(200, status)
        self.assertEqual("text/html; charset=utf-8", headers["content-type"])
        self.assertEqual("no-store", headers["cache-control"])
        self.assertTrue(raw.lstrip().startswith(b"<!doctype html>"))
        self.assertIn(b"Request received", raw)
        self.assertEqual(1, len(self.stored_lines()))

    def test_invalid_native_post_returns_a_correction_page_without_the_input(self) -> None:
        hostile = '<script>alert("x")</script>'
        body = urllib.parse.urlencode({**valid_fields(), "name": hostile, "email": ""})
        status, headers, raw = self.request(
            "POST",
            "/api/licence",
            body.encode("utf-8"),
            {
                "Content-Type": "application/x-www-form-urlencoded",
                "Accept": "text/html",
                "Origin": licence_server.ALLOWED_ORIGIN,
            },
        )
        self.assertEqual(400, status)
        self.assertTrue(headers["content-type"].startswith("text/html"))
        self.assertIn(b"Request not sent", raw)
        self.assertNotIn(b"<script>", raw)
        self.assertNotIn(b"alert", raw)

    def test_foreign_origin_native_post_gets_the_origin_page(self) -> None:
        status, headers, raw = self.request(
            "POST",
            "/api/licence",
            urllib.parse.urlencode(valid_fields()).encode("utf-8"),
            {
                "Content-Type": "application/x-www-form-urlencoded",
                "Accept": "text/html",
                "Origin": "null",
            },
        )
        self.assertEqual(403, status)
        self.assertTrue(headers["content-type"].startswith("text/html"))
        self.assertIn(licence_server.MSG_ORIGIN.encode("utf-8"), raw)
        self.assertEqual([], self.stored_lines())

    def test_fetch_with_json_accept_still_gets_json(self) -> None:
        status, headers, payload = self.post_json(valid_fields(), origin=licence_server.ALLOWED_ORIGIN)
        self.assertEqual(200, status)
        self.assertEqual({"ok": True}, payload)
        self.assertTrue(headers["content-type"].startswith("application/json"))


class LimiterTests(unittest.TestCase):
    def test_rejections_do_not_store_unseen_ips(self) -> None:
        limiter = licence_server.RateLimiter(per_hour=1, per_day=10, global_per_day=1)
        self.assertTrue(limiter.hit("198.51.100.1")[0])
        for ip in ("198.51.100.2", "198.51.100.3", "198.51.100.4"):
            self.assertFalse(limiter.hit(ip)[0])
        self.assertEqual({"198.51.100.1"}, set(limiter._hour_hits))

    def test_release_returns_the_reserved_slot_and_never_goes_negative(self) -> None:
        limiter = licence_server.RateLimiter(per_hour=1, per_day=1, global_per_day=1)
        self.assertTrue(limiter.hit("198.51.100.1")[0])
        limiter.release("198.51.100.1")
        self.assertEqual(0, limiter._global_hits)
        self.assertEqual({}, limiter._hour_hits)
        self.assertTrue(limiter.hit("198.51.100.1")[0])
        self.assertEqual(1, limiter._global_hits)
        limiter.release("198.51.100.1")
        limiter.release("198.51.100.1")
        self.assertEqual(0, limiter._global_hits)


class ServerConcurrencyTests(unittest.TestCase):
    def test_exhausted_handler_slots_get_a_503_without_a_new_thread(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        server = licence_server.build_server(0, self.tmp.name, handler=QuietHandler)
        self.addCleanup(server.server_close)

        held = 0
        while server.handler_slots.acquire(blocking=False):
            held += 1
        self.assertEqual(licence_server.MAX_CONCURRENT_HANDLERS, held)

        shutdowns: list[object] = []
        server.shutdown_request = shutdowns.append  # type: ignore[method-assign]

        class FakeRequest:
            def __init__(self) -> None:
                self.sent = b""

            def sendall(self, data: bytes) -> None:
                self.sent += data

        request = FakeRequest()
        server.process_request(request, ("203.0.113.7", 1234))
        self.assertIn(b"503 Service Unavailable", request.sent)
        self.assertIn(b"Retry-After: 30", request.sent)
        self.assertEqual([request], shutdowns)


class NotifierTests(unittest.TestCase):
    def test_transport_failure_is_swallowed(self) -> None:
        def explode(*args: object, **kwargs: object) -> object:
            raise OSError("connection refused")

        self.assertFalse(licence_server.Notifier("http://127.0.0.1:9/topic", opener=explode).send("hello"))

    def test_plain_text_post_with_title_header(self) -> None:
        calls: list[tuple[object, float]] = []

        def opener(request: object, timeout: float) -> FakeResponse:
            calls.append((request, timeout))
            return FakeResponse()

        notifier = licence_server.Notifier("http://127.0.0.1:9/miref-licence", opener=opener)
        self.assertTrue(notifier.send("Name: Ada\nUse: games"))
        self.assertEqual(1, len(calls))
        request, timeout = calls[0]
        self.assertEqual("http://127.0.0.1:9/miref-licence", request.full_url)
        self.assertEqual("POST", request.get_method())
        self.assertEqual("New MiRef licence request", request.get_header("Title"))
        self.assertEqual("Name: Ada\nUse: games".encode("utf-8"), request.data)
        self.assertEqual(5.0, timeout)

    def test_notify_workers_are_bounded(self) -> None:
        started = threading.Event()
        release = threading.Event()
        finished = threading.Event()

        def opener(request: object, timeout: float) -> FakeResponse:
            started.set()
            release.wait(5)
            finished.set()
            return FakeResponse()

        notifier = licence_server.Notifier("http://127.0.0.1:9/topic", opener=opener, max_workers=1)
        self.assertTrue(notifier.send_async("one"))
        self.assertTrue(started.wait(2))
        self.assertFalse(notifier.send_async("two"))
        release.set()
        self.assertTrue(finished.wait(2))


class CaddySnippetTests(unittest.TestCase):
    """The proxy bounds the licence routes without a server-wide timeout block."""

    @staticmethod
    def handle(snippet: str, name: str) -> str:
        start = snippet.index(f"handle @{name} {{")
        depth = 0
        for index in range(start, len(snippet)):
            if snippet[index] == "{":
                depth += 1
            elif snippet[index] == "}":
                depth -= 1
                if depth == 0:
                    return snippet[start:index + 1]
        raise AssertionError(f"unclosed handle @{name}")

    def test_licence_handles_carry_their_own_upstream_timeouts(self) -> None:
        directory = Path(__file__).resolve().parent
        snippet = (directory / "Caddyfile.snippet").read_text(encoding="utf-8")
        readme = (directory / "README.md").read_text(encoding="utf-8")
        self.assertNotIn("read_body", snippet)
        self.assertNotIn("read_body", readme)
        for name in ("licenceSubmit", "licenceHealth"):
            handle = self.handle(snippet, name)
            self.assertIn("reverse_proxy 127.0.0.1:4820", handle)
            for setting in (
                "dial_timeout 3s",
                "response_header_timeout 15s",
                "read_timeout 15s",
                "write_timeout 15s",
            ):
                self.assertIn(setting, handle)
        submit = self.handle(snippet, "licenceSubmit")
        self.assertIn("max_size 16KB", submit)


if __name__ == "__main__":
    unittest.main()
