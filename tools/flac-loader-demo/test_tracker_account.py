"""Exercise the JSON bridge without contacting a tracker or exposing a login."""
import io
import json
import subprocess
import unittest
from unittest.mock import Mock, patch
from urllib.error import HTTPError

import hub_worker
from rutracker import FlacSearch, Marauder, Recording, TrackerLoginRequired, TrackerUnavailable, login_page_status


def failure(code, detail):
    return HTTPError("http://localhost/", code, "error", {}, io.BytesIO(json.dumps({"detail": detail}).encode()))


class AccountTests(unittest.TestCase):
    def setUp(self):
        self.api = Marauder()
        self.api.token = "test"
        self.api.get = Mock(return_value=(json.dumps({"credentials": [{
            "tracker_name": "rutracker", "username": "user", "session_expired": False, "id": "active",
        }]}).encode(), "application/json"))
        self.api.http = Mock()

    def test_session_check_does_not_delete_or_change_an_account(self):
        for detail, expected in [
            ("interactive begin: tracker returned HTTP 403", "403"),
            ("interactive complete: tracker returned HTTP 429", "429"),
            ("interactive begin: tracker returned HTTP 520", "ошибку сайта"),
            ("interactive begin: login rejected", "Причина отказа неизвестна"),
            ("rutracker login failed: invalid credentials", "логин и пароль"),
            ("blocked by Cloudflare", "Cloudflare"),
            ("the stored session has expired", "истёк"),
            ("captcha_incorrect", "Код не подошёл"),
            ("the tracker could not be reached", "подключение"),
            ("interactive refresh: parse challenge: failure", "обработать капчу"),
            ("the tracker did not respond in time", "вовремя"),
            ("the Cloudflare solver did not answer", "Cloudflare"),
        ]:
            with self.subTest(detail=detail):
                self.api.http.open.side_effect = failure(422, detail)
                with self.assertRaisesRegex(ValueError, expected):
                    self.api.account("reauth", {})
                req = self.api.http.open.call_args.args[0]
                self.assertTrue(req.full_url.endswith("/active/reauth/begin"))
                self.assertEqual(req.method, "POST")
                self.assertEqual(self.api.account("status", {})["status"], "connected")

    def test_refuse_changed_or_unconfirmed_account(self):
        for data in ({}, {"credential_id": "previous"}):
            with self.assertRaisesRegex(ValueError, "Аккаунт изменился"):
                self.api.account("disconnect", data)
        self.api.http.open.assert_not_called()
        self.api.http.open.return_value = io.BytesIO()
        self.assertEqual(self.api.account("disconnect", {"credential_id": "active"})["status"], "disconnected")
        req = self.api.http.open.call_args.args[0]
        self.assertEqual(req.method, "DELETE")
        self.assertTrue(req.full_url.endswith("/credentials/active"))

    def test_check_login_page_without_posting_credentials(self):
        self.api.get.return_value = (b'{"credentials":[]}', "")
        with patch("rutracker.subprocess.check_output", side_effect=[
            b"challenge\n403 challenge", b"stub\n200 ", b"login_username login_password\n200 ",
            b"slow down\n429 ", subprocess.TimeoutExpired("curl", 8),
        ]) as request:
            self.assertEqual(self.api.account("status", {})["status"], "disconnected")
            request.assert_not_called()
            state = self.api.account("check", {})
            self.assertEqual(state["status"], "disconnected")
            self.assertEqual(state["reason"], "challenge")
            self.assertIn("Cloudflare", state["message"])
            self.assertIn("другую страницу", login_page_status()[1])
            self.assertEqual(login_page_status()[0], "connect")
            self.assertIn("429", login_page_status()[1])
            self.assertIn("не удалось", login_page_status()[1])
        self.api.http.open.assert_not_called()

    def test_report_transport_failure_separately_from_saved_login(self):
        job = Mock()
        job.api.account.side_effect = [{"status": "connected"}, {"available": True}]
        job.route.return_value.verify.side_effect = ValueError("Маршрут недоступен")
        with patch("hub_worker.torrent_library"):
            checked = hub_worker.run(job, "account", {"action": "check"})
        self.assertEqual(checked, {"status": "connected", "available": False, "message": "Маршрут недоступен",
                                   "session_verified": True, "transport_ready": False,
                                   "reason": "temporary", "retry_after": None})

    def test_site_failure_does_not_retry_other_titles_or_ask_for_password(self):
        for code in ("solver", "solver_missing", "timeout", "failed", "unknown"):
            self.api.get.reset_mock()
            self.api.get.return_value = (json.dumps({"errors": [{"code": code}]}).encode(), "")
            row = Recording("Title", "Artist", "Album", (), 190, "iTunes", "42")
            with self.assertRaisesRegex(TrackerUnavailable, "Cloudflare|вовремя|Поиск RuTracker"):
                FlacSearch(api=self.api).find_releases(row)
            self.api.get.assert_called_once()

    def test_empty_search_and_invalid_response_are_different(self):
        row = Recording("Title", "Artist", "Album", (), 190, "Fixture", "42")
        job = FlacSearch(api=self.api)
        job.cancel.wait = Mock(return_value=False)
        self.api.get.return_value = (b'{"results":[],"errors":[]}', "")
        with self.assertRaisesRegex(ValueError, "Подходящий FLAC"):
            job.find_releases(row)
        self.assertEqual(self.api.get.call_count, 3)
        for raw in (b"{}", b"invalid", b'{"errors":[{}]}', b'{"results":[null]}'):
            self.api.get.reset_mock()
            self.api.get.return_value = (raw, "")
            with self.assertRaises(TrackerUnavailable):
                job.find_releases(row)
            self.api.get.assert_called_once()

    def test_failure_after_a_match_keeps_the_candidate(self):
        row = Recording("Title", "Artist", "Album", (), 190, "Fixture", "42")
        hit = {"title": "Artist Album", "url": "https://rutracker.org/forum/viewtopic.php?t=42"}
        self.api.get.side_effect = [(json.dumps({"results": [hit]}).encode(), ""),
                                    (b'{"errors":[{"code":"failed"}]}', "")]
        job = FlacSearch(api=self.api)
        job.cancel.wait = Mock(return_value=False)
        choice = Mock(basis="release_tracklist")
        with patch.object(job, "release_info"), patch("rutracker.release_candidates", return_value=[choice]):
            self.assertEqual(job.find_releases(row, exhaustive=True), [choice])
        self.assertEqual(self.api.get.call_count, 2)

    def test_expiration_and_connection_loss_do_not_disconnect(self):
        job = FlacSearch(api=self.api)

        def check():
            return hub_worker.run(job, "account", {"action": "check"})

        credentials = self.api.get.return_value
        self.api.get.side_effect = [
            credentials, credentials, TrackerLoginRequired("Сеанс истёк.", reason="reauth"),
            credentials, credentials, TrackerUnavailable("Marauder недоступен."),
            credentials, credentials, (b'{"verified":true}', ""),
        ]
        self.assertEqual(check()["status"], "expired")
        offline = check()
        self.assertEqual(offline["status"], "connected")
        self.assertFalse(offline["available"])
        self.assertIn("недоступен", offline["message"])
        with patch("hub_worker.torrent_library"), patch.object(job, "route"):
            self.assertTrue(check()["available"])
        self.api.http.open.assert_not_called()
        calls = [call.args[0] for call in self.api.get.call_args_list]
        self.assertEqual(calls, ["credentials", "credentials", "trackers/rutracker/session"] * 3)
        self.api.get.side_effect = None
        self.api.get.return_value = (b'{"credentials":[{"tracker_name":"rutracker","session_expired":true,'
                                     b'"username":"","id":"active"}]}', "")
        self.assertIn("истёк", check()["message"])
        self.api.http.open.assert_not_called()

    def test_session_check_does_not_fall_back_to_legacy_login(self):
        api = Marauder()
        api.token = "fixture"
        with patch("rutracker.request", side_effect=failure(404, "not found")) as request:
            with self.assertRaises(TrackerUnavailable) as caught:
                api.get("trackers/rutracker/session")
            self.assertEqual(caught.exception.reason, "upgrade")
        request.assert_called_once()

    def test_retry_only_safe_get_in_budget(self):
        api = Marauder()
        api.authenticate = Mock()
        with patch("rutracker.request") as request, patch("rutracker.time.sleep") as sleep:
            for delay in ("6", "100000", "Wed, 21 Oct 2099 07:28:00 GMT"):
                err = failure(429, "")
                err.headers["Retry-After"] = delay
                request.side_effect = err
                with self.assertRaisesRegex(TrackerUnavailable, "429"):
                    api.search("query")
                request.assert_called_once()
                request.reset_mock()
            sleep.assert_not_called()
            err = failure(429, "")
            err.headers["Retry-After"] = "4"
            request.side_effect = [err, failure(429, "")]
            with self.assertRaisesRegex(TrackerUnavailable, "429"):
                api.search("query")
            sleep.assert_called_once_with(4)
            self.assertEqual(request.call_count, 2)
        self.api.http.open.side_effect = failure(429, "")
        with self.assertRaisesRegex(ValueError, "занят"):
            self.api.account("reauth", {})
        self.api.http.open.assert_called_once()

    def test_search_transport_and_metainfo_failures_keep_stage(self):
        api = Marauder()
        api.authenticate = Mock()
        for error in (TimeoutError(), ConnectionResetError(), failure(503, ""), failure(502, "")):
            with patch("rutracker.request", side_effect=error) as request:
                with self.assertRaises(TrackerUnavailable):
                    api.search("query")
                request.assert_called_once()
        with patch("rutracker.request", side_effect=failure(502, "")):
            with self.assertRaisesRegex(ValueError, "метаданные"):
                api.metainfo(Mock(topic="42"))

    def test_failed_stops_automatic_and_preview_across_editions(self):
        job = FlacSearch(api=self.api, catalog=Mock())
        job.catalog.lookup.return_value = [
            Recording("Title", "Artist", album, (), 190, "Fixture", "42") for album in ("First", "Second")
        ]
        self.api.get.return_value = (b'{"errors":[{"code":"failed"}],"results":[]}', "")
        track = {"id": 1, "title": "Title", "artist": "Artist", "album": "First", "duration_s": 190}
        for operation in ("preview", "automatic", "release_preview"):
            with self.subTest(operation=operation), patch("hub_worker.emit"):
                self.api.get.reset_mock()
                with self.assertRaisesRegex(TrackerUnavailable, "Поиск RuTracker"):
                    hub_worker.run(job, operation, {"tracks": [track]} if operation == "release_preview" else track)
                self.api.get.assert_called_once()

    def test_search_and_metainfo_share_safe_failure_codes(self):
        api = Marauder()
        api.authenticate = Mock()
        for code, message in [
            ("cloudflare", "Cloudflare"), ("rate_limited", "429"), ("timeout", "вовремя"),
            ("captcha_required", "картинки"), ("session_expired", "истёк"), ("failed", "недоступен"),
        ]:
            with self.subTest(code=code):
                body = json.dumps({"errors": [{"code": code}]}).encode()
                with patch("rutracker.request", side_effect=[(body, ""), failure(503, code)]) as request:
                    with self.assertRaisesRegex(TrackerUnavailable, message):
                        api.search("query")
                    with self.assertRaisesRegex(TrackerUnavailable, message):
                        api.metainfo(Mock(topic="42"))
                    self.assertEqual(request.call_count, 2)
        with patch("rutracker.request", side_effect=failure(503, {"unexpected": "payload"})):
            with self.assertRaisesRegex(TrackerUnavailable, "^Сервис RuTracker временно недоступен.$"):
                api.metainfo(Mock(topic="42"))
