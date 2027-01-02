"""Resolve a validated start request and release the preset reader before contacting providers."""

from sqlalchemy.ext.asyncio import AsyncSession

from app.mixes import presets, wave
from app.mixes.wave_inputs import WaveOptions, WaveStartIn
from app.models import User


async def start(s: AsyncSession, user: User, body: WaveStartIn) -> wave.Batch:
    request = body.request_snapshot()
    options: WaveOptions = body
    preset = None
    if body.preset_id is not None and body.origin != "search":
        preset = await presets.get(s, user.id, body.preset_id)
        if preset is None:
            raise wave.WaveError(404, "wave_preset_not_found")
        if body.preset_revision is not None and body.preset_revision != preset.revision:
            raise wave.WaveError(409, "wave_preset_changed")
        options = preset.options
        # The preset is a detached snapshot. Return its connection before waiting for providers.
        await s.commit()
    return await wave.start(user, options.seed.model_dump(exclude_none=True) if options.seed else None, options.mode,
                            origin=body.origin, client=body.client, restart_of=body.restart_of,
                            request=request, language_policy=options.language_policy, mood=options.mood,
                            seed_as_anchor=options.seed_as_anchor, preset_id=preset.id if preset else None,
                            preset_revision=preset.revision if preset else None, tuning=options.tuning)
