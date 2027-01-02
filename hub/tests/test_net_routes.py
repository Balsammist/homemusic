"""Proxy selection and catalog fallback with loopback endpoints only."""

import asyncio
from types import SimpleNamespace

import httpx
import pytest

from app import net


async def test_proxy_host_selection_and_direct_client(monkeypatch):
    requests = []

    async def respond(reader, writer):
        try:
            request = await reader.readuntil(b"\r\n\r\n")
            requests.append(request.split(b" ", 2)[1])
            writer.write(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            await writer.drain()
        finally:
            writer.close()
            await writer.wait_closed()

    for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"):
        monkeypatch.delenv(name, raising=False)
        monkeypatch.delenv(name.lower(), raising=False)
    async with await asyncio.start_server(respond, "127.0.0.1", 0) as server:
        base = f"http://127.0.0.1:{server.sockets[0].getsockname()[1]}"
        monkeypatch.setattr(net, "get_settings", lambda: SimpleNamespace(
            outbound_proxy=base, proxy_hosts={"127.0.0.1"}))
        async with net.make_client(timeout=6) as client:
            assert client.timeout.connect == 15
            assert client.timeout.read == 6
            await client.get(base + "/proxied")
        async with net.make_client(proxy_hosts=set()) as client:
            await client.get(base + "/unlisted")
        async with net.make_direct_fallback() as client:
            await client.get(base + "/direct")
    assert requests == [(base + "/proxied").encode(), b"/unlisted", b"/direct"]


@pytest.mark.parametrize(("method", "code", "fallback"), [
    ("GET", 200, False), ("GET", 404, False), ("GET", 503, True), ("HEAD", 407, True),
    ("POST", 503, False), ("GET", None, True),
])
async def test_catalog_fallback_once_for_reads_only(method, code, fallback):
    calls = []

    async def primary(request):
        calls.append("primary")
        if code is None:
            await asyncio.sleep(5)
            pytest.fail("proxy deadline exceeded")
        return httpx.Response(code)

    def backup(request):
        calls.append("direct")
        return httpx.Response(204)

    async with (httpx.AsyncClient(transport=httpx.MockTransport(primary)) as client,
                httpx.AsyncClient(transport=httpx.MockTransport(backup)) as direct):
        response = await net.request_with_backoff(client, method, "https://catalog.invalid/search",
                                                  direct_fallback=direct, proxy_timeout_s=.05, retries=0)
    assert calls == (["primary", "direct"] if fallback else ["primary"])
    assert response.status_code == (204 if fallback else code)
