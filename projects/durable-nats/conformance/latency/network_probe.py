from __future__ import annotations

import asyncio
import json
import time
from dataclasses import dataclass
from typing import Any, Callable

import httpx
import nats

from durable_nats_sdk.client import Client
from durable_nats_sdk.connect_network import ConnectNetwork
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.network import NatsNetwork, Network
from durable_nats_sdk.wire import DurablePromise, ResponseEnvelope


@dataclass(frozen=True)
class RequestEvent:
    role: str
    transport: str
    kind: str
    subject_id: str | None
    started_ns: int
    duration_ns: int
    ok: bool
    error: str | None = None


@dataclass(frozen=True)
class Mark:
    event_index: int
    wire: dict[str, dict[str, int]]
    proxies: dict[str, dict[str, int]]


class BoundaryRecorder:
    def __init__(self, proxies: dict[str, "DelayProxy"] | None = None) -> None:
        self.events: list[RequestEvent] = []
        self.proxies = proxies or {}
        self.wire: dict[str, dict[str, int]] = {}

    def add_wire(
        self, role: str, transport: str, direction: str, byte_count: int
    ) -> None:
        key = f"{role}:{transport}:{direction}"
        self.wire[key] = self.wire.get(key, 0) + byte_count

    def mark(self) -> Mark:
        return Mark(
            event_index=len(self.events),
            wire=dict(self.wire),
            proxies={name: proxy.snapshot() for name, proxy in self.proxies.items()},
        )

    def events_since(
        self,
        mark: Mark,
        predicate: Callable[[RequestEvent], bool] | None = None,
    ) -> list[RequestEvent]:
        events = self.events[mark.event_index :]
        if predicate is None:
            return list(events)
        return [event for event in events if predicate(event)]

    def wire_delta(
        self, mark: Mark, role: str, transport: str, direction: str
    ) -> int:
        key = f"{role}:{transport}:{direction}"
        return self.wire.get(key, 0) - mark.wire.get(key, 0)


class InstrumentedNetwork(Network):
    def __init__(
        self,
        inner: Network,
        recorder: BoundaryRecorder,
        role: str,
        transport: str,
    ) -> None:
        self._inner = inner
        self._recorder = recorder
        self._role = role
        self._transport = transport

    async def send(self, envelope: Any) -> ResponseEnvelope:
        started_ns = time.perf_counter_ns()
        error: str | None = None
        try:
            return await self._inner.send(envelope)
        except Exception as exc:
            error = type(exc).__name__
            raise
        finally:
            self._recorder.events.append(
                RequestEvent(
                    role=self._role,
                    transport=self._transport,
                    kind=str(envelope.kind),
                    subject_id=_subject_id(envelope),
                    started_ns=started_ns,
                    duration_ns=time.perf_counter_ns() - started_ns,
                    ok=error is None,
                    error=error,
                )
            )

    async def subscribe(self, subject: str, queue_group: str | None = None) -> Any:
        return await self._inner.subscribe(subject, queue_group)

    async def close(self) -> None:
        await self._inner.close()


def _subject_id(envelope: Any) -> str | None:
    data = envelope.data if isinstance(envelope.data, dict) else {}
    if envelope.kind == "promise.register_listener":
        return data.get("awaited")
    if envelope.kind == "promise.register_callback":
        return data.get("awaiter")
    if envelope.kind == "task.fence":
        action = data.get("action")
        if isinstance(action, dict):
            action_data = action.get("data")
            if isinstance(action_data, dict) and isinstance(action_data.get("id"), str):
                return action_data["id"]
    value = data.get("id")
    return value if isinstance(value, str) else None


class CountingSubscription:
    def __init__(self, inner: Any, recorder: BoundaryRecorder, role: str) -> None:
        self._inner = inner
        self._recorder = recorder
        self._role = role

    @property
    def messages(self) -> Any:
        return self._iterate_messages()

    async def _iterate_messages(self) -> Any:
        async for message in self._inner.messages:
            self._recorder.add_wire(
                self._role, "nats", "received", len(message.data)
            )
            yield message

    async def next_msg(self, timeout: float | None = None) -> Any:
        if timeout is None:
            message = await self._inner.next_msg()
        else:
            message = await self._inner.next_msg(timeout=timeout)
        self._recorder.add_wire(self._role, "nats", "received", len(message.data))
        return message

    async def unsubscribe(self) -> None:
        await self._inner.unsubscribe()


class CountingNatsClient:
    def __init__(self, inner: Any, recorder: BoundaryRecorder, role: str) -> None:
        self._inner = inner
        self._recorder = recorder
        self._role = role

    async def publish(
        self,
        subject: str,
        payload: bytes,
        headers: dict[str, str] | None = None,
    ) -> None:
        self._recorder.add_wire(self._role, "nats", "sent", len(payload))
        await self._inner.publish(subject, payload, headers=headers)

    async def subscribe(
        self, subject: str, queue: str | None = None
    ) -> CountingSubscription:
        if queue:
            inner = await self._inner.subscribe(subject, queue=queue)
        else:
            inner = await self._inner.subscribe(subject)
        return CountingSubscription(inner, self._recorder, self._role)

    def new_inbox(self) -> str:
        return self._inner.new_inbox()

    async def drain(self) -> None:
        await self._inner.drain()

    async def close(self) -> None:
        await self._inner.close()

    def __getattr__(self, name: str) -> Any:
        return getattr(self._inner, name)


class CountingHttpClient:
    def __init__(self, inner: httpx.AsyncClient, recorder: BoundaryRecorder, role: str) -> None:
        self._inner = inner
        self._recorder = recorder
        self._role = role

    async def post(self, url: str, json: Any) -> httpx.Response:
        response = await self._inner.post(url, json=json)
        self._recorder.add_wire(
            self._role, "http", "sent", len(response.request.content)
        )
        self._recorder.add_wire(
            self._role, "http", "received", len(response.content)
        )
        return response

    async def aclose(self) -> None:
        await self._inner.aclose()


def _decode_promise(client: Client, promise: DurablePromise) -> Any:
    if promise.is_resolved:
        return client._codec.decode(promise.value)
    reason = client._codec.decode(promise.value)
    raise ValueError(f"promise {promise.id} ended in {promise.state}: {reason}")


class PushWaiter:
    def __init__(
        self,
        client: Client,
        inbox: str,
        subscription: Any,
        immediate: Any = None,
    ) -> None:
        self._client = client
        self._inbox = inbox
        self._subscription = subscription
        self._immediate = immediate
        self._settled = immediate is not None
        self._task: asyncio.Task[Any] | None = None

    @classmethod
    async def create(cls, client: Client, promise_id: str, inbox: str) -> "PushWaiter":
        subscription = await client._network.subscribe(inbox)
        address = f"nats://{inbox}"
        envelope = _make_envelope(
            "promise.register_listener",
            {"awaited": promise_id, "address": address},
        )
        response = await client._network.send(envelope)
        promise_data = response.data.get("promise")
        if promise_data is not None:
            promise = DurablePromise.model_validate(promise_data)
            if promise.is_settled:
                await subscription.unsubscribe()
                return cls(
                    client,
                    inbox,
                    subscription,
                    immediate=_decode_promise(client, promise),
                )
        return cls(client, inbox, subscription)

    async def wait(self, timeout: float) -> Any:
        if self._settled:
            return self._immediate
        if self._task is None:
            self._task = asyncio.create_task(self._wait_for_push())
        return await asyncio.wait_for(asyncio.shield(self._task), timeout=timeout)

    async def _wait_for_push(self) -> Any:
        try:
            async for message in self._subscription.messages:
                try:
                    payload = json.loads(message.data)
                except (json.JSONDecodeError, ValueError):
                    continue
                promise_data = payload.get("data", {}).get("promise")
                if promise_data is None:
                    continue
                promise = DurablePromise.model_validate(promise_data)
                self._settled = True
                return _decode_promise(client=self._client, promise=promise)
        finally:
            await self._subscription.unsubscribe()
        raise RuntimeError("listener subscription ended without a result")

    async def close(self) -> None:
        if self._task is not None and not self._task.done():
            self._task.cancel()
            try:
                await self._task
            except (asyncio.CancelledError, Exception):
                pass
        await self._subscription.unsubscribe()


async def connect_client(
    *,
    nats_url: str,
    http_url: str,
    group: str,
    pid: str,
    transport: str,
    role: str,
    recorder: BoundaryRecorder,
) -> Client:
    nc = await nats.connect(servers=[nats_url])
    nats_network = NatsNetwork(nc, group)
    nats_network._nc = CountingNatsClient(nc, recorder, role)
    network: Network
    if transport == "nats":
        network = InstrumentedNetwork(nats_network, recorder, role, "nats")
    elif transport == "connect":
        http_client = CountingHttpClient(
            httpx.AsyncClient(timeout=30.0), recorder, role
        )
        connect_network = ConnectNetwork(
            nats_network, http_url, http_client, request_timeout=30.0
        )
        network = InstrumentedNetwork(connect_network, recorder, role, "connect")
    else:
        raise ValueError(transport)
    return Client(network, group, pid)
