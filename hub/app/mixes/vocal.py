"""Vocal-language observations and the wave's opt-in language policy."""

from __future__ import annotations

import re
from datetime import timedelta
from typing import Literal

from pydantic import BaseModel, Field, model_validator
from sqlalchemy import and_, or_, select

from app.catalog.models import CatalogTrack
from app.db import session_scope
from app.catalog.recordings import identities
from app.models import CatalogCache, Recording, Track, VocalLanguageOverride, utcnow


_LANGUAGE_ALIASES = {"eng": "en", "rus": "ru", "deu": "de", "ger": "de",
                     "fra": "fr", "fre": "fr", "spa": "es", "ukr": "uk",
                     "jpn": "ja", "zho": "zh", "chi": "zh"}
MIN_CONFIDENCE = 0.80
AUTO_BONUS = 0.35
LYRICS_PREFIX = "vocal:lyrics:2:"
LEGACY_LYRICS_PREFIX = "vocal:lyrics:1:"


def language_code(value: str) -> str:
    cleaned = value.strip().replace("_", "-").lower()
    if not re.fullmatch(r"[a-z]{2,3}(?:-[a-z0-9]{1,8})*", cleaned):
        raise ValueError("use a two- or three-letter language code")
    primary = cleaned.split("-")[0]
    if primary in {"und", "mul", "zxx", "mis"}:
        raise ValueError("use the vocal status to express missing or non-linguistic content")
    return _LANGUAGE_ALIASES.get(primary, primary)


def language_codes(values: list[str]) -> list[str]:
    return sorted({language_code(value) for value in values})


class VocalLabel(BaseModel):
    status: Literal["vocal", "instrumental", "unknown"]
    vocal_languages: list[str] = Field(default_factory=list, max_length=12)

    @model_validator(mode="after")
    def validate_status(self) -> VocalLabel:
        self.vocal_languages = language_codes(self.vocal_languages)
        if bool(self.vocal_languages) != (self.status == "vocal"):
            raise ValueError("vocal tracks require languages; instrumental and unknown tracks have none")
        return self


class VocalObservation(VocalLabel):
    language_source: str
    language_confidence: float = Field(ge=0, le=1)
    feature_version: int = 1


UNKNOWN = VocalObservation(status="unknown", language_source="none", language_confidence=0)


def lyrics_key(ref: str) -> str:
    return f"{LYRICS_PREFIX}{ref}"


def _cached_lyrics(row: CatalogCache | None) -> VocalObservation:
    if not row or row.fetched_at + timedelta(seconds=row.ttl_s) <= utcnow():
        return UNKNOWN
    value = row.payload_json.get("v")
    return VocalObservation.model_validate(value) if value else UNKNOWN


def _work_observation(recording: Recording) -> VocalObservation:
    works = recording.metadata_json.get("work_languages", [])
    languages = sorted({code for work in works for code in work.get("languages", [])})
    if not languages or len(languages) > 12:
        return UNKNOWN
    return VocalObservation(status="vocal", vocal_languages=languages,
                            language_source="musicbrainz_work", language_confidence=0.55)


class LanguagePolicy(BaseModel):
    mode: Literal["any", "auto", "strict"]
    languages: list[str] = Field(default_factory=list, max_length=12)
    allow_instrumental: bool = False
    allow_mixed: bool = False
    allow_unknown: bool = False

    @model_validator(mode="after")
    def validate_mode(self) -> LanguagePolicy:
        self.languages = language_codes(self.languages)
        if self.mode == "strict" and not self.languages and not self.allow_instrumental:
            raise ValueError("strict mode requires at least one language")
        if self.mode == "any" and self.languages:
            raise ValueError("any mode does not take language preferences")
        if self.mode == "auto" and len(self.languages) > 1:
            raise ValueError("auto mode accepts at most one language preference")
        return self

    def accepts(self, observation: VocalObservation) -> bool:
        if self.mode != "strict":
            return True
        if observation.language_confidence < MIN_CONFIDENCE or observation.status == "unknown":
            return self.allow_unknown
        if observation.status == "instrumental":
            return self.allow_instrumental
        codes = set(observation.vocal_languages)
        return (self.allow_mixed or len(codes) == 1) and codes.issubset(self.languages)


def manual_observation(label: VocalLabel) -> VocalObservation:
    return VocalObservation(**label.model_dump(), language_source="manual", language_confidence=1.0)


def local_tag_observation(values: list[str]) -> VocalObservation:
    codes = [part.strip().lower() for value in values for part in re.split(r"[,;/]", value) if part.strip()]
    if not codes:
        return UNKNOWN
    if "zxx" in codes or len(codes) > 12:
        return UNKNOWN
    try:
        return VocalObservation(status="vocal", vocal_languages=codes,
                                language_source="local_tag", language_confidence=0.85)
    except ValueError:
        return UNKNOWN


async def observations(user_id: int, refs: set[str]) -> dict[str, VocalObservation]:
    if not refs:
        return {}
    found = {}
    async with session_scope() as s:
        keys = sorted(refs)
        for offset in range(0, len(keys), 500):
            stmt = select(VocalLanguageOverride).where(
                VocalLanguageOverride.user_id == user_id,
                VocalLanguageOverride.ref.in_(keys[offset:offset + 500]),
            )
            for row in (await s.scalars(stmt)).all():
                found[row.ref] = manual_observation(VocalLabel(status=row.status, vocal_languages=row.languages))
        local = sorted(ref[3:] for ref in refs - found.keys() if ref.startswith("nd:"))
        for offset in range(0, len(local), 500):
            stmt = select(Track.nd_song_id, Track.vocal_language_tags).where(
                Track.nd_song_id.in_(local[offset:offset + 500]), Track.vocal_language_tags.is_not(None),
            )
            for song_id, values in await s.execute(stmt):
                label = local_tag_observation(values)
                if label.status != "unknown":
                    found[f"nd:{song_id}"] = label
        missing = sorted(refs - found.keys())
        for offset in range(0, len(missing), 500):
            batch = missing[offset:offset + 500]
            verified_rows = {row.key.removeprefix(LYRICS_PREFIX): row for row in await s.scalars(
                select(CatalogCache).where(CatalogCache.key.in_([lyrics_key(ref) for ref in batch])))}
            for ref, row in verified_rows.items():
                label = _cached_lyrics(row)
                if label.status != "unknown":
                    found[ref] = label
            legacy_keys = [LEGACY_LYRICS_PREFIX + ref for ref in batch if ref not in verified_rows]
            if legacy_keys:
                for row in await s.scalars(select(CatalogCache).where(CatalogCache.key.in_(legacy_keys))):
                    label = _cached_lyrics(row)
                    if label.status != "unknown":
                        found[row.key.removeprefix(LEGACY_LYRICS_PREFIX)] = label.model_copy(
                            update={"language_confidence": min(label.language_confidence, 0.67)})
        verified = await identities(s, refs - found.keys())
        mbids = sorted(set(verified.values()))
        works = {}
        for offset in range(0, len(mbids), 500):
            records = await s.scalars(select(Recording).where(Recording.mbid.in_(mbids[offset:offset + 500])))
            works.update((recording.mbid, _work_observation(recording)) for recording in records)
        found.update((ref, works[mbid]) for ref, mbid in verified.items()
                     if mbid in works and works[mbid].status != "unknown")
    return found


async def library_candidates(user_id: int, policy: LanguagePolicy) -> list[CatalogTrack]:
    """Find playable library recordings with matching evidence, independently of the external radios."""
    from app.mixes.resolve import library_track

    override = VocalLanguageOverride
    stmt = select(Track, override, CatalogCache).outerjoin(
        override, and_(override.user_id == user_id, override.ref == "nd:" + Track.nd_song_id),
    ).outerjoin(CatalogCache, CatalogCache.key == LYRICS_PREFIX + "nd:" + Track.nd_song_id).where(
        Track.nd_song_id.is_not(None),
        or_(Track.vocal_language_tags.is_not(None), override.ref.is_not(None), CatalogCache.key.is_not(None)),
    )
    stmt = stmt.order_by(Track.acquired_at.desc(), Track.id.desc())
    tracks = []
    async with session_scope() as s:
        for row, correction, cached in await s.execute(stmt):
            label = (manual_observation(VocalLabel(status=correction.status, vocal_languages=correction.languages))
                     if correction else local_tag_observation(row.vocal_language_tags or []))
            if correction is None and label.status == "unknown":
                label = _cached_lyrics(cached)
            if label.status == "unknown" or not policy.accepts(label):
                continue
            track = library_track(row)
            # This observation belongs to the exact library file. A catalog ref can resolve to another edition.
            tracks.append(track.model_copy(update={"ref": f"nd:{row.nd_song_id}", "source": "nd", "id": row.nd_song_id}))
    return tracks


async def has_matching_catalog_evidence(user_id: int, policy: LanguagePolicy) -> bool:
    async with session_scope() as s:
        rows = await s.stream_scalars(select(VocalLanguageOverride).where(
            VocalLanguageOverride.user_id == user_id,
            VocalLanguageOverride.status != "unknown",
        ))
        async for row in rows:
            if policy.accepts(manual_observation(VocalLabel(status=row.status, vocal_languages=row.languages))):
                return True
        candidates = await s.stream_scalars(select(CatalogCache).where(
            CatalogCache.key.like(LYRICS_PREFIX + "dz:%"),
        ))
        async for row in candidates:
            label = _cached_lyrics(row)
            if label.status != "unknown" and policy.accepts(label):
                return True
    return False
