"""Validated wave requests and preset snapshots shared by HTTP and the mix engine."""

from __future__ import annotations

from typing import Annotated, Any, Literal

from pydantic import BaseModel, Field, StringConstraints, model_validator

from app.mixes.contracts import ORIGIN_PATTERN, AttributionToken, MixMode
from app.mixes.vocal_models import LanguagePolicy


class WaveSeedIn(BaseModel):
    """What a wave starts from: a catalog track, a known search file, a library song or an artist."""

    ref: str | None = Field(default=None, max_length=64)  # "dz:…", "nd:<song>" or "file:<provider>:<id>"
    nd_song_id: str | None = Field(default=None, max_length=64)
    artist_ref: str | None = Field(default=None, max_length=64)  # "dz:…"
    nd_artist_id: str | None = Field(default=None, max_length=64)  # a Navidrome artist (the app's «Радиостанции»)

    by_artist: bool = False  # resolve the artist of the supplied track

    @model_validator(mode="after")
    def _names_one(self) -> WaveSeedIn:
        if not (self.ref or self.nd_song_id or self.artist_ref or self.nd_artist_id):
            raise ValueError("ref, nd_song_id, artist_ref or nd_artist_id is required")
        return self


WaveMood = Literal["calm", "energetic", "happy", "sad", "calm_sad"]


class WaveTuning(BaseModel):
    novelty: float | None = Field(default=None, ge=0, le=1)
    new_artists: float | None = Field(default=None, ge=0, le=1)
    audio_weight: float = Field(default=1, ge=0, le=2)
    session_weight: float = Field(default=1, ge=0, le=2)
    artist_gap: int = Field(default=8, strict=True, ge=2, le=16)
    repeat_days: int | None = Field(default=None, strict=True, ge=0, le=30)
    genres: list[Annotated[str, StringConstraints(strip_whitespace=True, min_length=1, max_length=50)]] = Field(
        default_factory=list, max_length=8
    )
    strict_genre: bool = False

    @model_validator(mode="after")
    def _genre_filter(self) -> WaveTuning:
        if self.strict_genre and not self.genres:
            raise ValueError("strict_genre requires genre names")
        return self


class WaveOptions(BaseModel):
    seed: WaveSeedIn | None = None  # none: the user's own wave, from the taste profile
    mode: MixMode | None = None  # the familiar share, as a mix's; none — the user's mix mode
    language_policy: LanguagePolicy | None = None
    mood: WaveMood | None = None
    seed_as_anchor: bool = False
    tuning: WaveTuning | None = None

    @model_validator(mode="after")
    def _validate_anchor(self) -> WaveOptions:
        seed = self.seed
        if self.seed_as_anchor and (seed is None or seed.by_artist or not (seed.ref or seed.nd_song_id)):
            raise ValueError("seed_as_anchor requires a track seed")
        return self


WavePresetId = Annotated[str, StringConstraints(pattern=r"^[a-z0-9_]{1,32}$")]
WavePresetRevision = Annotated[int, Field(strict=True, ge=1, le=2147483647)]


class WavePresetIn(BaseModel):
    name: Annotated[str, StringConstraints(strip_whitespace=True, min_length=1, max_length=80)]
    options: WaveOptions


class WavePresetOut(WavePresetIn):
    id: WavePresetId
    revision: WavePresetRevision
    builtin: bool = False


class WaveStartIn(WaveOptions):
    origin: str | None = Field(default=None, max_length=32, pattern=ORIGIN_PATTERN)
    client: str | None = Field(default=None, min_length=1, max_length=32)
    restart_of: str | None = Field(default=None, max_length=32)
    preset_id: WavePresetId | None = None
    preset_revision: WavePresetRevision | None = None

    @model_validator(mode="after")
    def _validate_preset(self) -> WaveStartIn:
        if self.preset_revision is not None and self.preset_id is None:
            raise ValueError("preset_revision requires preset_id")
        if self.preset_id is not None and self.model_fields_set & set(WaveOptions.model_fields):
            raise ValueError("use preset_id or explicit wave options")
        return self

    def request_snapshot(self) -> dict[str, Any]:
        """Preserve the distinction between an omitted anchor flag and an explicit false."""
        request = self.model_dump(mode="json", exclude_none=True)
        if "seed_as_anchor" not in self.model_fields_set:
            request.pop("seed_as_anchor")
        return request


class WaveNextIn(BaseModel):
    append: bool = False  # Native buffers keep queued positions; web replacement remains the default.
    buffer_revision: int | None = Field(default=None, strict=True, ge=1)
    request_id: AttributionToken | None = None
    # the events since the previous call (`PlayEventIn` each, validated one by one); stored with context wave:<id>
    played: list[Any] = Field(default_factory=list, max_length=500)
    # refs (as `tracks[].ref`) of the wave's tracks the client still has ahead, not started: the answer replaces them
    queued: list[str] = Field(default_factory=list, max_length=50)
