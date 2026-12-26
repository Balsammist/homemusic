"""Catalog identity and fallback when MusicBrainz is unavailable."""

import json
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

from rutracker import Catalog, Query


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


if __name__ == "__main__":
    unittest.main()
