"""Catalog identity and fallback when MusicBrainz is unavailable."""

import json
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

from rutracker import Catalog, FlacSearch, Marauder, Query, Recording, TrackerLoginRequired


class CatalogLocaleTests(unittest.TestCase):
    def lookup(self, query, artists):
        calls = []

        def response(url):
            parts = urlsplit(url)
            if parts.hostname == "musicbrainz.org":
                raise TimeoutError
            country = parse_qs(parts.query).get("country", ["default"])[0]
            calls.append(country)
            artist = artists.get(country)
            if artist is None:
                raise TimeoutError
            row = {"kind": "song", "trackTimeMillis": 192000, "collectionName": "Album",
                   "trackName": query.title, "artistName": artist, "trackId": 123}
            return json.dumps({"results": [row]}).encode()

        with patch("rutracker.catalog_bytes", side_effect=response):
            results = Catalog().lookup(query)
        return [r.artist for r in results], calls

    def test_local_credit(self):
        query = Query.parse("Кино — Группа крови")
        self.assertEqual(self.lookup(query, {"RU": "Кино", "default": "Kino"}), (["Кино"], ["RU"]))

    def test_default_fallback_preserves_identity(self):
        query = Query.parse("Кино — Группа крови")
        self.assertEqual(self.lookup(query, {"default": "Кино"}), (["Кино"], ["RU", "default"]))
        self.assertEqual(self.lookup(query, {"RU": "Другой", "default": "Kino"}), ([], ["RU", "default"]))

    def test_default_for_latin_credit(self):
        query = Query.parse("Artist — Title")
        self.assertEqual(self.lookup(query, {"default": "Artist"}), (["Artist"], ["default"]))


class TrackerSessionTests(unittest.TestCase):
    def test_no_retries_or_false_missing_track_on_auth_failure(self):
        api = Marauder()
        row = Recording("Title", "Artist", "Album", (), 190, "iTunes", "42")
        for code in ("no_credentials", "login_failed", "session_expired"):
            error = json.dumps({"errors": [{"code": code}]}).encode()
            with self.subTest(code=code), patch.object(api, "get", return_value=(error, "")) as get:
                with self.assertRaisesRegex(TrackerLoginRequired, "^(Войдите|Обновите)"):
                    FlacSearch(api=api).find_releases(row)
                get.assert_called_once()


if __name__ == "__main__":
    unittest.main()
