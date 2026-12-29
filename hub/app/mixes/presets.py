"""Built-in and account-owned wave presets."""

from sqlalchemy.ext.asyncio import AsyncSession

from app.api.schemas import WaveOptions, WavePresetOut, WaveTuning
from app.mixes.vocal import LanguagePolicy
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
