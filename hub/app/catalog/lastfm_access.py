"""Independent refusal windows for Last.fm pages and API. Keep cached successes readable."""

import asyncio
import logging
import time
from email.utils import parsedate_to_datetime
from weakref import WeakValueDictionary

import httpx

from app.catalog.cache import cache_get, cache_set

log = logging.getLogger(__name__)


class LastFmAccess:
    def __init__(self, channel: str):
        self.key = f"lastfm:pause:{channel}"
        self.lock = asyncio.Lock()
        self.until = 0.0
        self._requests: WeakValueDictionary[str, asyncio.Lock] = WeakValueDictionary()

    def request_lock(self, key: str) -> asyncio.Lock:
        """Serialize cache check through write for one key, independently of the channel rate limit."""
        return self._requests.setdefault(key, asyncio.Lock())

    async def paused(self) -> bool:
        if time.monotonic() < self.until:
            return True
        remaining = (await cache_get(self.key) or 0) - time.time()
        if remaining > 0:
            self.until = time.monotonic() + remaining
            return True
        return False

    async def refuse(self, response: httpx.Response) -> None:
        seconds = 86400 if response.status_code == 403 else 900
        retry = response.headers.get("Retry-After", "").strip()
        if retry:
            try:
                delay = int(retry) if retry.isdecimal() else int(parsedate_to_datetime(retry).timestamp() - time.time()) + 1
                seconds = max(seconds, min(delay, 2147483647))
            except (ValueError, TypeError, OverflowError, OSError):
                pass
        self.until = time.monotonic() + seconds
        log.warning("%s HTTP %d, pause %ds", self.key, response.status_code, seconds)
        await cache_set(self.key, time.time() + seconds, seconds)
