"""Test-only resource counters.

The SDK's own resource-bound tests use these counters to observe process,
transport, and worker state. This module is private and is not exported.
"""

from __future__ import annotations

import asyncio
from dataclasses import dataclass
from typing import Any


@dataclass(frozen=True)
class NetworkResources:
    subscriptions: int
    live_subscriptions: int
    listener_addresses: int
    callbacks: int
    connection_listeners: int
    queued_messages: int


@dataclass(frozen=True)
class WorkerResources:
    active_tasks: int
    queued_tasks: int
    held_deliveries: int
    unsubscribe_tasks: int
    failed_attempts: int
    suspensions: int
    running_handlers: int
    subscription_live: int
    drain_finalizer_pending: int
    event_thread_alive: int


@dataclass(frozen=True)
class ProcessResources:
    pending_tasks: int
    active_timers: int
    heartbeat_loops: int


def network_resources(network: Any) -> NetworkResources:
    """Count SDK-side transport resources held by ``network``."""
    inner = getattr(network, "_inner", None)
    if inner is not None and not hasattr(network, "_subs"):
        counts = network_resources(inner)
        own_listeners = len(getattr(network, "_listeners", ()))
        return NetworkResources(
            subscriptions=counts.subscriptions,
            live_subscriptions=counts.live_subscriptions,
            listener_addresses=counts.listener_addresses,
            callbacks=counts.callbacks,
            connection_listeners=counts.connection_listeners + own_listeners,
            queued_messages=counts.queued_messages,
        )

    subs = getattr(network, "_subs", None)
    if isinstance(subs, dict):
        all_subs = [sub for group in subs.values() for sub in group]
        listeners = getattr(network, "_listeners", {})
        callbacks = getattr(network, "_callbacks", {})
        return NetworkResources(
            subscriptions=len(all_subs),
            live_subscriptions=sum(
                1 for sub in all_subs if not getattr(sub, "_closed", False)
            ),
            listener_addresses=sum(len(addresses) for addresses in listeners.values()),
            callbacks=sum(len(awaiters) for awaiters in callbacks.values()),
            connection_listeners=len(getattr(network, "_connection_listeners", ())),
            queued_messages=sum(
                sub._queue.qsize()
                for sub in all_subs
                if getattr(sub, "_queue", None) is not None
            ),
        )

    connection = getattr(network, "_connection", None)
    if connection is not None and hasattr(network, "_nc"):
        nats_subs = getattr(network._nc, "_subs", {})
        return NetworkResources(
            subscriptions=len(nats_subs),
            live_subscriptions=len(nats_subs),
            listener_addresses=0,
            callbacks=0,
            connection_listeners=len(getattr(connection, "_listeners", ())),
            queued_messages=0,
        )

    return NetworkResources(0, 0, 0, 0, 0, 0)


def worker_resources(worker: Any) -> WorkerResources:
    """Count worker-owned tasks, subscriptions, and bookkeeping."""
    event_state = getattr(worker, "_event_state", None)
    suspensions = 0
    event_thread_alive = 0
    if event_state is not None:
        suspensions = len(event_state.suspensions)
        thread = getattr(event_state.dispatcher, "_thread", None)
        event_thread_alive = int(thread is not None and thread.is_alive())
    subscription = getattr(worker, "_subscription", None)
    finalizer = getattr(worker, "_drain_finalizer", None)
    return WorkerResources(
        active_tasks=len(getattr(worker, "_active_tasks", ())),
        queued_tasks=len(getattr(worker, "_queued_tasks", ())),
        held_deliveries=len(getattr(worker, "_held_deliveries", ())),
        unsubscribe_tasks=len(getattr(worker, "_unsubscribe_tasks", ())),
        failed_attempts=len(getattr(worker, "_failed_attempts", ())),
        suspensions=suspensions,
        running_handlers=getattr(worker, "_running_handlers", 0),
        subscription_live=int(
            subscription is not None and not getattr(subscription, "_closed", False)
        ),
        drain_finalizer_pending=int(finalizer is not None and not finalizer.done()),
        event_thread_alive=event_thread_alive,
    )


def process_resources() -> ProcessResources:
    """Count pending tasks, active loop timers, and heartbeat loops."""
    current = asyncio.current_task()
    tasks = [
        task for task in asyncio.all_tasks() if task is not current and not task.done()
    ]
    heartbeat_loops = 0
    for task in tasks:
        coro = task.get_coro()
        if getattr(coro, "__qualname__", "").endswith("_heartbeat_loop"):
            heartbeat_loops += 1
    loop = asyncio.get_running_loop()
    active_timers = sum(
        1 for handle in getattr(loop, "_scheduled", ()) if not handle._cancelled
    )
    return ProcessResources(
        pending_tasks=len(tasks),
        active_timers=active_timers,
        heartbeat_loops=heartbeat_loops,
    )
