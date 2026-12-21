"""Offline checks for the opt-in MOSS Live bridge."""

import asyncio
import unittest
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

from websockets.datastructures import Headers
from websockets.http11 import Response

import moss_live_bridge as bridge


def rejection(status, delay="0"):
    headers = Headers({"Retry-After": delay})
    return bridge.InvalidStatus(Response(status, "test", headers))


class RetryTests(unittest.IsolatedAsyncioTestCase):
    async def check_attempts(self, events, expected, stopped=False):
        delays = []

        async def wait(future, timeout):
            future.close()
            delays.append(timeout)
            if not stopped:
                raise TimeoutError()

        local = SimpleNamespace(close_code=None, wait_closed=asyncio.Event().wait)
        connect = AsyncMock(side_effect=events)
        with (
            patch.object(bridge, "connect", connect),
            patch.object(asyncio, "wait_for", wait),
            patch.object(bridge, "note"),
        ):
            try:
                result = await bridge.open_moss(local, {})
            except bridge.InvalidStatus as exc:
                result = exc.response.status_code
        self.assertEqual((result, delays, connect.await_count), expected)

    async def test_retry_after(self):
        await self.check_attempts([rejection(429, "3"), "ok"], ("ok", [3], 2))

    async def test_bounded_retries(self):
        await self.check_attempts([rejection(429)] * 4, (429, [2, 4, 8], 4))

    async def test_auth_failure(self):
        await self.check_attempts([rejection(401)], (401, [], 1))

    async def test_long_retry_after(self):
        await self.check_attempts([rejection(429, "60")], (429, [], 1))

    async def test_local_disconnect(self):
        await self.check_attempts([rejection(503)], (None, [2], 1), stopped=True)

    async def test_network_errors(self):
        errors = [TimeoutError(), ConnectionResetError(), "ok"]
        await self.check_attempts(errors, ("ok", [2, 4], 3))


if __name__ == "__main__":
    unittest.main()
