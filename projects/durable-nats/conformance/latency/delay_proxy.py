from __future__ import annotations

import asyncio
import time
from dataclasses import dataclass


@dataclass
class ProxyCounters:
    client_to_server_bytes: int = 0
    server_to_client_bytes: int = 0
    client_to_server_chunks: int = 0
    server_to_client_chunks: int = 0
    client_to_server_batches: int = 0
    server_to_client_batches: int = 0
    connections_total: int = 0
    connections_active: int = 0


class DelayProxy:
    def __init__(
        self,
        name: str,
        listen_port: int,
        target_host: str,
        target_port: int,
        delay_ms: float = 0.0,
    ) -> None:
        self.name = name
        self.listen_port = listen_port
        self.target_host = target_host
        self.target_port = target_port
        self.delay_ms = delay_ms
        self.counters = ProxyCounters()
        self._server: asyncio.AbstractServer | None = None
        self._handlers: set[asyncio.Task[None]] = set()

    async def start(self) -> "DelayProxy":
        self._server = await asyncio.start_server(
            self._on_client, "127.0.0.1", self.listen_port
        )
        return self

    def set_delay_ms(self, delay_ms: float) -> None:
        self.delay_ms = delay_ms

    def snapshot(self) -> dict[str, int]:
        return {
            "clientToServerBytes": self.counters.client_to_server_bytes,
            "serverToClientBytes": self.counters.server_to_client_bytes,
            "clientToServerChunks": self.counters.client_to_server_chunks,
            "serverToClientChunks": self.counters.server_to_client_chunks,
            "clientToServerBatches": self.counters.client_to_server_batches,
            "serverToClientBatches": self.counters.server_to_client_batches,
            "connectionsTotal": self.counters.connections_total,
            "connectionsActive": self.counters.connections_active,
        }

    async def _on_client(
        self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter
    ) -> None:
        task = asyncio.current_task()
        if task is not None:
            self._handlers.add(task)
        self.counters.connections_total += 1
        self.counters.connections_active += 1
        upstream_writer: asyncio.StreamWriter | None = None
        try:
            upstream_reader, upstream_writer = await asyncio.open_connection(
                self.target_host, self.target_port
            )
            pipes = [
                asyncio.create_task(
                    self._pipe(
                        reader,
                        upstream_writer,
                        "client_to_server",
                    )
                ),
                asyncio.create_task(
                    self._pipe(
                        upstream_reader,
                        writer,
                        "server_to_client",
                    )
                ),
            ]
            _done, pending = await asyncio.wait(
                pipes, return_when=asyncio.FIRST_COMPLETED
            )
            for pipe in pending:
                pipe.cancel()
            await asyncio.gather(*pipes, return_exceptions=True)
        except (ConnectionError, asyncio.CancelledError, OSError):
            pass
        finally:
            self.counters.connections_active -= 1
            if upstream_writer is not None:
                upstream_writer.close()
                try:
                    await upstream_writer.wait_closed()
                except (ConnectionError, OSError):
                    pass
            writer.close()
            try:
                await writer.wait_closed()
            except (ConnectionError, OSError):
                pass
            if task is not None:
                self._handlers.discard(task)

    async def _pipe(
        self,
        reader: asyncio.StreamReader,
        writer: asyncio.StreamWriter,
        direction: str,
    ) -> None:
        pending = bytearray()
        wake = asyncio.Event()
        done = False

        def record_read(byte_count: int) -> None:
            if direction == "client_to_server":
                self.counters.client_to_server_bytes += byte_count
                self.counters.client_to_server_chunks += 1
            else:
                self.counters.server_to_client_bytes += byte_count
                self.counters.server_to_client_chunks += 1

        def record_batch() -> None:
            if direction == "client_to_server":
                self.counters.client_to_server_batches += 1
            else:
                self.counters.server_to_client_batches += 1

        async def read_side() -> None:
            nonlocal done
            try:
                while True:
                    data = await reader.read(65536)
                    if not data:
                        return
                    record_read(len(data))
                    pending.extend(data)
                    wake.set()
            finally:
                done = True
                wake.set()

        async def write_side() -> None:
            while True:
                if not pending and not done:
                    await wake.wait()
                    wake.clear()
                    continue
                if not pending and done:
                    return
                await asyncio.sleep(0)
                if not pending:
                    continue
                batch = bytes(pending)
                pending.clear()
                if self.delay_ms > 0:
                    await self._wait_delay()
                writer.write(batch)
                await writer.drain()
                record_batch()

        await asyncio.gather(read_side(), write_side())

    async def _wait_delay(self) -> None:
        delay_seconds = self.delay_ms / 1000.0
        if delay_seconds >= 0.001:
            await asyncio.sleep(delay_seconds)
            return
        deadline = time.perf_counter() + delay_seconds
        while True:
            remaining = deadline - time.perf_counter()
            if remaining <= 0:
                return
            await asyncio.sleep(0)

    async def stop(self) -> None:
        server = self._server
        self._server = None
        if server is not None:
            server.close()
        for task in list(self._handlers):
            task.cancel()
        if self._handlers:
            await asyncio.gather(*list(self._handlers), return_exceptions=True)
        self._handlers.clear()
        if server is not None:
            try:
                await server.wait_closed()
            except (ConnectionError, OSError):
                pass
