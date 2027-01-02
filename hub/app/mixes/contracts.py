"""Types shared by mix settings, playback events and wave requests."""

from typing import Annotated, Literal

from pydantic import StringConstraints

MixMode = Literal["normal", "favorites", "discover"]


RECOMMENDATION_EVENT_KINDS = ("exposure", "select", "replay", "save")
# where in the interface a wave or a list was launched (INSIGHTS.md 6.3, 6.5): a code, unknown ones are kept as sent
ORIGIN_PATTERN = r"^[a-z][a-z0-9_]*$"
AttributionToken = Annotated[str, StringConstraints(max_length=64, pattern=r"^[A-Za-z0-9][A-Za-z0-9._:/-]*$")]
