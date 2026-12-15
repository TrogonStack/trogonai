"""Booking compensation: release a reserved seat when a later charge fails.

Run with:
    uv run --offline python docs/samples/booking-compensation.py
"""

from __future__ import annotations

import asyncio
from typing import Any

from durable_nats_sdk import Client, CompensationPlan, Context


class DemoProvider:
    def __init__(self) -> None:
        self.calls: list[str] = []
        self.reservations: dict[str, str] = {}
        self.releases: set[str] = set()

    def reserve(self, key: str, seat: str) -> str:
        existing = self.reservations.get(key)
        if existing is not None:
            return existing
        self.calls.append(f"reserve {key}")
        self.reservations[key] = seat
        return seat

    def charge(self, key: str, card: str) -> str:
        self.calls.append(f"charge {key}")
        if card.startswith("4000"):
            raise ValueError("card declined")
        return f"receipt:{key}"

    def release(self, key: str) -> None:
        if key in self.releases:
            return
        self.calls.append(f"release {key}")
        self.releases.add(key)


provider = DemoProvider()


def reserve_seat(ctx: Context, seat: str) -> str:
    return provider.reserve(f"{ctx.corr_id}/reserve", seat)


def charge_card(ctx: Context, card: str) -> str:
    return provider.charge(f"{ctx.corr_id}/charge", card)


def release_seat(ctx: Context) -> None:
    provider.release(f"{ctx.corr_id}/release")


def booking(ctx: Context, seat: str, card: str) -> Any:
    reserve_child = ctx.next_child_id()
    reserved_seat = yield ctx.step(reserve_seat, seat)
    charge_child = ctx.next_child_id()
    try:
        receipt = yield ctx.step(charge_card, card)
        return {"status": "booked", "seat": reserved_seat, "receipt": receipt}
    except ValueError as failure:
        plan = CompensationPlan.empty().add(
            "release",
            reserve_child,
            release_seat,
            evidence="inventory reservation released",
        )
        result = yield ctx.compensate(
            plan,
            failure=failure,
            failure_child_id=charge_child,
        )
        return {
            "status": "cancelled",
            "seat": reserved_seat,
            "compensation": result.status,
        }


async def main() -> None:
    async with Client.local(group="booking-compensation-sample") as client:
        worker = client.worker()
        worker.register("reserve_seat", reserve_seat)
        worker.register("charge_card", charge_card)
        worker.register("release_seat", release_seat)
        worker.register("booking", booking)
        worker_task = asyncio.create_task(worker.start())
        await asyncio.sleep(0.05)

        declined = await client.workflows.start(
            "booking-declined", "booking", ["14C", "4000"]
        )
        try:
            await declined.result()
        except ValueError:
            # The root keeps the original billing failure after compensation.
            pass

        record = await client.get_compensation("booking-declined")
        print(
            f"compensation: {record.record.outcome}, "
            f"{','.join(action.outcome or '' for action in record.record.actions)}"
        )
        print(f"provider calls: {', '.join(provider.calls)}")

        worker_task.cancel()
        try:
            await worker_task
        except asyncio.CancelledError:
            pass


if __name__ == "__main__":
    asyncio.run(main())
