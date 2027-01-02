"""Built-in and account-owned wave presets."""

from enum import Enum, auto

import sqlalchemy as sa
from sqlalchemy.ext.asyncio import AsyncSession

from app.mixes.vocal_models import LanguagePolicy
from app.mixes.wave_inputs import WaveOptions, WavePresetIn, WavePresetOut, WaveTuning
from app.models import WavePreset


def _builtin(id_: str, name: str, revision=1, **options) -> WavePresetOut:
    return WavePresetOut(id=id_, name=name, options=WaveOptions(**options), revision=revision, builtin=True)


BUILTINS = {
    preset.id: preset for preset in (
        _builtin("for_me", "Для меня", revision=2, mode="normal", language_policy=LanguagePolicy(mode="auto"),
                 tuning=WaveTuning(novelty=.50, new_artists=.35)),
        _builtin("favorites", "Знакомое", revision=2, mode="favorites",
                 tuning=WaveTuning(novelty=.15, new_artists=.10)),
        _builtin("discover", "Открытия", revision=2, mode="discover",
                 tuning=WaveTuning(novelty=.80, new_artists=.65)),
        _builtin("sad", "Грустное", mood="sad"),
        _builtin("calm", "Спокойное", mood="calm"),
        _builtin("happy", "Весёлое", mood="happy"),
        _builtin("energetic", "Бодрое", mood="energetic"),
        _builtin("russian", "Русское", language_policy=LanguagePolicy(mode="strict", languages=["ru"])),
        _builtin("english", "Английское", language_policy=LanguagePolicy(mode="strict", languages=["en"])),
        _builtin("instrumental", "Без вокала",
                 language_policy=LanguagePolicy(mode="strict", languages=[], allow_instrumental=True)),
        _builtin("variety", "Реже повторы",
                 tuning=WaveTuning(artist_gap=16, repeat_days=14)),
        _builtin("session", "В духе сессии",
                 tuning=WaveTuning(audio_weight=1.5, session_weight=1.7)),
    )
}


def from_row(row: WavePreset) -> WavePresetOut:
    options = WaveOptions.model_validate(row.options)
    if options.mood == "calm_sad":
        options.mood = "sad"
    policy = options.language_policy
    if policy and policy.languages:
        options.language_policy = policy.model_copy(update={"mode": "strict", "allow_unknown": False})
    return WavePresetOut(id=row.id, name=row.name, revision=row.revision, options=options)


async def get(s: AsyncSession, user_id: int, id_: str) -> WavePresetOut | None:
    if preset := BUILTINS.get(id_):
        return preset
    row = await s.get(WavePreset, (user_id, id_))
    return from_row(row) if row is not None else None


async def list_for_user(s: AsyncSession, user_id: int) -> list[WavePresetOut]:
    rows = await s.scalars(sa.select(WavePreset).where(WavePreset.user_id == user_id)
                           .order_by(WavePreset.name, WavePreset.id))
    return [*BUILTINS.values(), *(from_row(row) for row in rows)]


def create(s: AsyncSession, user_id: int, preset_id: str, body: WavePresetIn) -> WavePresetOut:
    row = WavePreset(user_id=user_id, id=preset_id, revision=1, name=body.name,
                     options=body.options.model_dump(mode="json"))
    s.add(row)
    return from_row(row)


class WriteFailure(Enum):
    BUILTIN = auto()
    NOT_FOUND = auto()
    CHANGED = auto()


def _matches(user_id: int, preset_id: str, revision: int):
    # Compare ownership and revision in the write itself, even for a delete racing with an update.
    return (WavePreset.user_id == user_id, WavePreset.id == preset_id, WavePreset.revision == revision)


async def _write_failure(s: AsyncSession, user_id: int, preset_id: str) -> WriteFailure:
    if preset_id in BUILTINS:
        return WriteFailure.BUILTIN
    if await s.get(WavePreset, (user_id, preset_id)) is None:
        return WriteFailure.NOT_FOUND
    return WriteFailure.CHANGED


async def update(s: AsyncSession, user_id: int, preset_id: str, revision: int,
                 body: WavePresetIn) -> WavePresetOut | WriteFailure:
    stmt = (
        sa.update(WavePreset)
        .where(*_matches(user_id, preset_id, revision))
        .values(revision=WavePreset.revision + 1, name=body.name, options=body.options.model_dump(mode="json"))
        .returning(WavePreset)
    )
    row = (await s.execute(stmt)).scalar_one_or_none()
    if row is None:
        return await _write_failure(s, user_id, preset_id)
    return from_row(row)


async def delete(s: AsyncSession, user_id: int, preset_id: str, revision: int) -> WriteFailure | None:
    result = await s.execute(sa.delete(WavePreset).where(*_matches(user_id, preset_id, revision)))
    if not result.rowcount:
        return await _write_failure(s, user_id, preset_id)
    return None
