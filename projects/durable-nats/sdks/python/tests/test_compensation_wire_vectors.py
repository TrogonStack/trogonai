"""Drive every shared compensation wire vector against Python backends."""

from __future__ import annotations

import copy
import json
from pathlib import Path
from typing import Any

import pytest

from durable_nats_sdk.compensation import compensation_child_id
from durable_nats_sdk.local_network import LocalNetwork, ManualClock
from durable_nats_sdk.network import Network, ServerError
from durable_nats_sdk.wire import VERSION, Envelope, Head

pytestmark = pytest.mark.asyncio

VECTORS = json.loads(
    (
        Path(__file__).resolve().parents[3] / "conformance" / "wire_vectors.json"
    ).read_text()
)["compensationVectors"]

DEFAULT_RESOLUTIONS = ["mark_completed", "mark_failed", "retry"]


def _envelope(kind: str, data: dict[str, Any]) -> Envelope:
    return Envelope(kind=kind, head=Head(corrId="", version=VERSION), data=data)


def _failure(value: Any) -> dict[str, Any]:
    if not isinstance(value, dict):
        return {"value": {}}
    child_id = value.get("childId")
    raw = value.get("value")
    failure: dict[str, Any] = {}
    if isinstance(child_id, str) and child_id:
        failure["childId"] = child_id
    failure["value"] = raw if isinstance(raw, dict) else {}
    return failure


class CompensationVectorNetwork(Network):
    """Minimal in-memory engine used to consume the shared vectors."""

    def __init__(self) -> None:
        self.promises: dict[str, dict[str, Any]] = {}
        self.tasks: dict[str, dict[str, Any]] = {}
        self.records: dict[str, dict[str, Any]] = {}
        self.intents: dict[str, str] = {}

    def _fail(self, kind: str, status: int, data: Any) -> None:
        raise ServerError(status, kind, data)

    async def send(self, envelope: Envelope) -> Any:
        kind = envelope.kind
        data = envelope.data
        run_id = data.get("id") if isinstance(data.get("id"), str) else ""
        if kind == "promise.create":
            promise = {
                "id": run_id,
                "state": "pending",
                "param": data.get("param", {}),
                "value": {},
                "tags": data.get("tags", {}),
                "timeoutAt": int(data.get("timeoutAt", 0)),
                "createdAt": 1_700_000_000_000,
            }
            self.promises[run_id] = promise
            return _response(kind, 200, {"promise": promise})
        if kind == "task.acquire":
            task = self.tasks.get(run_id) or {
                "id": run_id,
                "state": "pending",
                "version": 0,
            }
            task["state"] = "acquired"
            task["version"] = int(task.get("version", 0)) + 1
            task["pid"] = data.get("pid")
            self.tasks[run_id] = task
            return _response(
                kind,
                200,
                {"task": dict(task), "promise": self.promises.get(run_id)},
            )
        if kind == "task.release":
            task = self.tasks.get(run_id)
            if task is not None:
                task["state"] = "pending"
                task["pid"] = None
            return _response(kind, 200, {})
        if kind == "task.fulfill":
            record = self.records.get(run_id)
            if record is not None and record.get("outcome") is None:
                self._fail(
                    kind,
                    409,
                    {
                        "code": "compensation_open",
                        "message": "open",
                        "compensation": copy.deepcopy(record),
                    },
                )
            root = self.promises.get(run_id)
            if root is not None:
                root["state"] = "rejected"
            task = self.tasks.get(run_id)
            if task is not None:
                task["state"] = "fulfilled"
            return _response(kind, 200, {"promise": root})
        if kind == "compensation.begin":
            return self._begin(data)
        if kind == "compensation.action_report":
            return self._report(data)
        if kind == "compensation.resolve":
            return self._resolve(data)
        if kind == "compensation.get":
            record = self.records.get(run_id)
            if record is None:
                self._fail(kind, 404, {"code": "not_found", "message": "missing"})
            return _response(
                kind,
                200,
                {
                    "compensation": copy.deepcopy(record),
                    "promise": self.promises.get(run_id),
                },
            )
        if kind == "cancel.request":
            return self._cancel(data)
        if kind == "run.inspect":
            return self._inspect(run_id)
        raise AssertionError(f"unexpected vector kind {kind}")

    async def subscribe(self, subject: str, queue_group: str | None = None) -> Any:
        raise NotImplementedError

    async def close(self) -> None:
        return None

    # -- helpers ---------------------------------------------------------

    def _require_lease(self, kind: str, run_id: str, data: dict[str, Any]) -> None:
        task = self.tasks.get(run_id)
        if task is None or task.get("state") != "acquired":
            self._fail(kind, 409, {"code": "not_acquired", "message": "no lease"})
        if task.get("pid") != data.get("pid") or task.get("version") != data.get(
            "version"
        ):
            self._fail(
                kind,
                409,
                {"code": "lease_holder_mismatch", "message": "stale lease"},
            )

    def _settle_root(self, record: dict[str, Any]) -> None:
        if record.get("outcome") not in ("completed", "compensation_failed"):
            return
        root = self.promises.get(record["id"])
        if root is None or root.get("state") != "pending":
            return
        root["state"] = "rejected"
        root["value"] = record["originalFailure"]["value"]
        root["settledAt"] = record.get("terminalAt")
        record["rootState"] = "rejected"
        record["settledAt"] = record.get("terminalAt")
        task = self.tasks.get(record["id"])
        if task is not None:
            task["state"] = "fulfilled"

    def _open_intervention(
        self,
        record: dict[str, Any],
        action: dict[str, Any],
        allowed: list[str],
        now: int,
    ) -> None:
        if isinstance(record.get("intervention"), dict):
            return
        record["intervention"] = {
            "actionId": action["actionId"],
            "failure": action.get("failure")
            or {"childId": action["targetChildId"], "value": {}},
            **(
                {"evidence": action["evidence"]}
                if action.get("evidence") is not None
                else {}
            ),
            "allowedResolutions": allowed or list(DEFAULT_RESOLUTIONS),
            "status": "open",
            "openedAt": now,
            "intentDigest": "",
        }
        record["interventions"] = [
            *(record.get("interventions") or []),
            record["intervention"],
        ]

    def _recompute(self, record: dict[str, Any], allowed: list[str], now: int) -> None:
        actions = record.get("actions") or []
        failed = next((a for a in actions if a.get("state") == "failed"), None)
        unknown = next((a for a in actions if a.get("state") == "unknown"), None)
        in_progress = next(
            (a for a in actions if a.get("state") == "in_progress"), None
        )
        any_report = any(a.get("state") != "not_started" for a in actions)
        all_completed = bool(actions) and all(
            a.get("state") == "completed" for a in actions
        )
        if failed is not None:
            self._open_intervention(record, failed, allowed, now)
            record["phase"] = "compensation_failed"
            record["outcome"] = "compensation_failed"
            record.setdefault("terminalAt", now)
            record["blockingActionId"] = failed["actionId"]
        elif unknown is not None:
            self._open_intervention(record, unknown, allowed, now)
            record["phase"] = "needs_intervention"
            record["outcome"] = None
            record["terminalAt"] = None
            record["blockingActionId"] = unknown["actionId"]
        elif all_completed:
            record["phase"] = "completed"
            record["outcome"] = "completed"
            record.setdefault("terminalAt", now)
            record["blockingActionId"] = None
        elif in_progress is not None:
            record["phase"] = (
                "waiting" if record.get("externalWaitId") is not None else "running"
            )
            record["outcome"] = None
            record["terminalAt"] = None
            record.setdefault("blockingActionId", in_progress["actionId"])
        else:
            record["phase"] = "running" if any_report else "declared"
            record["outcome"] = None
            record["terminalAt"] = None
        record["updatedAt"] = now
        self._settle_root(record)

    def _begin(self, data: dict[str, Any]) -> Any:
        kind = "compensation.begin"
        run_id = data.get("id")
        if data.get("recordVersion") != 1:
            self._fail(
                kind,
                400,
                {
                    "code": "unsupported_compensation_version",
                    "message": "unsupported version",
                },
            )
        raw_actions = data.get("actions")
        if not isinstance(raw_actions, list):
            self._fail(kind, 400, {"code": "invalid_argument", "message": "actions"})
        if not raw_actions:
            self._fail(
                kind,
                400,
                {
                    "code": "invalid_compensation_plan",
                    "message": "empty plan",
                },
            )
        seen: set[str] = set()
        actions: list[dict[str, Any]] = []
        for index, raw in enumerate(raw_actions):
            action_id = raw.get("actionId")
            target_child_id = raw.get("targetChildId")
            if not isinstance(action_id, str) or not isinstance(target_child_id, str):
                self._fail(kind, 400, {"code": "invalid_argument", "message": "action"})
            if len(action_id) > 256 or len(target_child_id) > 512:
                self._fail(
                    kind,
                    400,
                    {"code": "invalid_argument", "message": "bounds"},
                )
            if action_id in seen:
                self._fail(
                    kind,
                    400,
                    {
                        "code": "invalid_compensation_plan",
                        "message": "duplicate",
                    },
                )
            seen.add(action_id)
            order = (
                len(raw_actions) - index - 1
                if raw.get("order") is None
                else raw.get("order")
            )
            action = {
                "actionId": action_id,
                "targetChildId": target_child_id,
                "compensationChildId": compensation_child_id(run_id, action_id),
                "declarationIndex": index,
                "order": order if isinstance(order, int) else 0,
                "state": "not_started",
                "started": False,
                "reports": [],
            }
            if isinstance(raw.get("group"), str):
                action["group"] = raw["group"]
            actions.append(action)
        original_failure = _failure(data.get("originalFailure"))
        intent = json.dumps(
            {
                "recordVersion": 1,
                "originalFailure": original_failure,
                "actions": [
                    {
                        "actionId": a["actionId"],
                        "targetChildId": a["targetChildId"],
                        "order": a["order"],
                        "group": a.get("group", ""),
                    }
                    for a in actions
                ],
            },
            sort_keys=True,
        )
        existing = self.records.get(run_id)
        if existing is not None:
            if self.intents.get(run_id) != intent:
                self._fail(
                    kind,
                    409,
                    {
                        "code": "compensation_plan_conflict",
                        "message": "different plan",
                        "compensation": copy.deepcopy(existing),
                    },
                )
            return _response(
                kind,
                200,
                {
                    "compensation": copy.deepcopy(existing),
                    "promise": self.promises.get(run_id),
                    "created": False,
                },
            )
        if self.promises.get(run_id, {}).get("state") != "pending":
            self._fail(kind, 409, {"code": "run_not_pending", "message": "not pending"})
        self._require_lease(kind, run_id, data)
        record = {
            "version": 1,
            "id": run_id,
            "phase": "declared",
            "originalFailure": original_failure,
            "actions": actions,
            "intentDigest": intent,
            "createdAt": 1_700_000_000_000,
            "updatedAt": 1_700_000_000_000,
            "rootState": "pending",
            "interventions": [],
        }
        self.records[run_id] = record
        self.intents[run_id] = intent
        return _response(
            kind,
            200,
            {
                "compensation": copy.deepcopy(record),
                "promise": self.promises.get(run_id),
                "created": True,
            },
        )

    def _report(self, data: dict[str, Any]) -> Any:
        kind = "compensation.action_report"
        run_id = data.get("id")
        action_id = data.get("actionId")
        record = self.records.get(run_id)
        if record is None:
            self._fail(kind, 404, {"code": "not_found", "message": "missing"})
        action = next(
            (
                entry
                for entry in record.get("actions") or []
                if entry.get("actionId") == action_id
            ),
            None,
        )
        if action is None:
            self._fail(
                kind,
                404,
                {
                    "code": "compensation_action_not_found",
                    "message": "missing action",
                    "compensation": copy.deepcopy(record),
                },
            )
        outcome = data.get("outcome")
        existing = action.get("outcome")
        if existing is not None:
            if existing == outcome:
                return _response(
                    kind,
                    200,
                    {
                        "compensation": copy.deepcopy(record),
                        "promise": self.promises.get(run_id),
                    },
                )
            self._fail(
                kind,
                409,
                {
                    "code": "compensation_action_outcome_conflict",
                    "message": "different outcome",
                    "compensation": copy.deepcopy(record),
                },
            )
        if record.get("outcome") is not None or record.get("phase") == "interrupted":
            self._fail(
                kind,
                409,
                {
                    "code": "compensation_closed",
                    "message": "closed",
                    "compensation": copy.deepcopy(record),
                },
            )
        self._require_lease(kind, run_id, data)
        action["started"] = True
        action["reportedAt"] = 1_700_000_000_001
        if outcome is None:
            action["state"] = "in_progress"
            wait_id = data.get("externalWaitId")
            action["externalWaitId"] = wait_id if isinstance(wait_id, str) else None
            if isinstance(wait_id, str):
                record["externalWaitId"] = wait_id
            wait_reason = data.get("waitReason")
            if isinstance(wait_reason, str):
                record["waitReason"] = wait_reason
            record["blockingActionId"] = action_id
            record["phase"] = (
                "waiting" if record.get("externalWaitId") is not None else "running"
            )
            return _response(
                kind,
                200,
                {
                    "compensation": copy.deepcopy(record),
                    "promise": self.promises.get(run_id),
                },
            )
        failure = _failure(data.get("failure"))
        evidence = data.get("evidence")
        evidence = evidence if isinstance(evidence, str) else None
        action["state"] = outcome
        action["outcome"] = outcome
        action["failure"] = failure
        action["evidence"] = evidence
        report = {
            "outcome": outcome,
            "failure": failure,
            "pid": str(data.get("pid", "")),
            "version": int(data.get("version", 0)),
            "reportedAt": 1_700_000_000_001,
        }
        if evidence is not None:
            report["evidence"] = evidence
        action["reports"] = [*(action.get("reports") or []), report]
        record["blockingActionId"] = action_id
        allowed = data.get("allowedResolutions")
        allowed = (
            [entry for entry in allowed if isinstance(entry, str)]
            if isinstance(allowed, list)
            else []
        )
        if allowed:
            action["allowedResolutions"] = allowed
        self._recompute(record, allowed, 1_700_000_000_001)
        return _response(
            kind,
            200,
            {
                "compensation": copy.deepcopy(record),
                "promise": self.promises.get(run_id),
            },
        )

    def _resolve(self, data: dict[str, Any]) -> Any:
        kind = "compensation.resolve"
        run_id = data.get("id")
        action_id = data.get("actionId")
        resolution = data.get("resolution")
        record = self.records.get(run_id)
        if record is None:
            self._fail(kind, 404, {"code": "not_found", "message": "missing"})
        intervention = record.get("intervention")
        if not isinstance(intervention, dict):
            self._fail(
                kind,
                409,
                {
                    "code": "intervention_conflict",
                    "message": "no intervention",
                    "compensation": copy.deepcopy(record),
                },
            )
        if intervention.get("status") == "resolved":
            if intervention.get("resolution") == resolution:
                return _response(
                    kind,
                    200,
                    {
                        "compensation": copy.deepcopy(record),
                        "promise": self.promises.get(run_id),
                    },
                )
            if record.get("outcome") is not None:
                self._fail(
                    kind,
                    409,
                    {
                        "code": "compensation_closed",
                        "message": "terminal",
                        "compensation": copy.deepcopy(record),
                    },
                )
            self._fail(
                kind,
                409,
                {
                    "code": "resolution_conflict",
                    "message": "already resolved",
                    "compensation": copy.deepcopy(record),
                },
            )
        terminal_mark = (
            record.get("outcome") == "compensation_failed"
            and record.get("phase") != "interrupted"
            and resolution in ("mark_completed", "mark_failed")
        )
        if not terminal_mark and resolution not in (
            intervention.get("allowedResolutions") or []
        ):
            self._fail(
                kind,
                400,
                {
                    "code": "invalid_resolution",
                    "message": "not allowed",
                    "compensation": copy.deepcopy(record),
                },
            )
        action = next(
            (
                entry
                for entry in record.get("actions") or []
                if entry.get("actionId") == action_id
            ),
            None,
        )
        if action is None:
            self._fail(
                kind,
                404,
                {
                    "code": "compensation_action_not_found",
                    "message": "missing action",
                    "compensation": copy.deepcopy(record),
                },
            )
        action_outcome = data.get("actionOutcome")
        if action_outcome == "unknown":
            self._fail(
                kind,
                400,
                {
                    "code": "invalid_resolution",
                    "message": "unknown",
                    "compensation": copy.deepcopy(record),
                },
            )
        terminal_ack = record.get("outcome") is not None and (
            (
                action.get("state") == "failed"
                and resolution == "mark_failed"
                and action_outcome in (None, "failed")
            )
            or (action.get("state") == "unknown" and action_outcome is not None)
        )
        if record.get("outcome") is not None and not terminal_ack:
            self._fail(
                kind,
                409,
                {
                    "code": "compensation_closed",
                    "message": "terminal",
                    "compensation": copy.deepcopy(record),
                },
            )
        if (
            action_outcome is not None
            and action.get("state") != "unknown"
            and action.get("outcome") != action_outcome
        ):
            self._fail(
                kind,
                409,
                {
                    "code": "resolution_conflict",
                    "message": "settled outcome",
                    "compensation": copy.deepcopy(record),
                },
            )
        intervention["status"] = "resolved"
        intervention["resolution"] = resolution
        intervention["resolutionEvidence"] = data.get("evidence")
        intervention["resolvedAt"] = 1_700_000_000_002
        if action_outcome is not None and action.get("state") == "unknown":
            action["state"] = action_outcome
            action["outcome"] = action_outcome
            action["started"] = True
            action["reports"] = [
                *(action.get("reports") or []),
                {
                    "outcome": action_outcome,
                    "failure": action.get("failure"),
                    "pid": "",
                    "version": 0,
                    "reportedAt": 1_700_000_000_002,
                },
            ]
        if record.get("outcome") is None:
            self._recompute(record, [], 1_700_000_000_002)
        return _response(
            kind,
            200,
            {
                "compensation": copy.deepcopy(record),
                "promise": self.promises.get(run_id),
            },
        )

    def _cancel(self, data: dict[str, Any]) -> Any:
        run_id = data.get("id")
        record = self.records.get(run_id)
        root = self.promises.get(run_id)
        if record is not None and record.get("outcome") is not None:
            return _response(
                "cancel.request",
                200,
                {
                    "cancellation": {"winner": "completed_before_cancel"},
                    "promise": root,
                },
            )
        if record is not None:
            for action in record.get("actions") or []:
                if action.get("state") == "in_progress":
                    action["state"] = "unknown"
                    action["outcome"] = "unknown"
                    action["started"] = True
            record["phase"] = "interrupted"
            record["outcome"] = "interrupted"
            record["terminalAt"] = 1_700_000_000_003
        if root is not None:
            root["state"] = "rejected_canceled"
            root["settledAt"] = 1_700_000_000_003
        return _response(
            "cancel.request",
            200,
            {"cancellation": {"winner": "canceled"}, "promise": root},
        )

    def _inspect(self, run_id: str) -> Any:
        record = self.records.get(run_id)
        if record is None:
            reason = {"kind": "unknown", "action": "inspect_run"}
        elif record.get("phase") == "interrupted":
            reason = {
                "kind": "interrupted",
                "action": "reconcile_effect",
                "authority": "unknown",
            }
        elif record.get("outcome") is not None:
            if (
                record.get("phase") == "compensation_failed"
                and isinstance(record.get("intervention"), dict)
                and record["intervention"].get("status") == "open"
            ):
                reason = {
                    "kind": "needs_intervention",
                    "action": "resolve_intervention",
                }
            else:
                reason = {"kind": "terminal"}
        elif record.get("phase") == "waiting":
            reason = {
                "kind": "approval",
                "action": "settle_approval",
                "waitId": record.get("externalWaitId"),
            }
        elif record.get("phase") == "needs_intervention":
            reason = {
                "kind": "needs_intervention",
                "action": "resolve_intervention",
            }
        else:
            reason = {
                "kind": "unknown",
                "action": "inspect_run",
                "authority": "observed",
            }
        return _response(
            "run.inspect",
            200,
            {
                "compensation": copy.deepcopy(record) if record else None,
                "reason": reason,
            },
        )


def _response(kind: str, status: int, data: Any) -> Any:
    from durable_nats_sdk.wire import ResponseEnvelope, ResponseHead

    return ResponseEnvelope(
        kind=kind,
        head=ResponseHead(corrId="vector", status=status, version=VERSION),
        data=data,
    )


async def _drive(network: Network, vector: dict[str, Any]) -> None:
    for step in vector["steps"]:
        expected = step["expect"]
        expected_status = expected["status"]
        try:
            response = await network.send(_envelope(step["kind"], step["data"]))
        except ServerError as error:
            assert expected_status >= 400, (
                f"{vector['id']} {step['kind']}: unexpected {error.status} {error.data}"
            )
            assert error.status == expected_status
            if "code" in expected:
                assert error.data["code"] == expected["code"]
            if "compensation" in expected:
                assert error.data["compensation"] is not None
            continue
        assert response.head.status == expected_status, (
            f"{vector['id']} {step['kind']}: expected {expected_status}, "
            f"got {response.head.status}"
        )
        data = response.data
        record = data.get("compensation")
        promise = data.get("promise")
        if "created" in expected:
            assert data["created"] == expected["created"]
        if "phase" in expected:
            assert record["phase"] == expected["phase"]
        if "actionCount" in expected:
            assert len(record["actions"]) == expected["actionCount"]
        if "actionState" in expected:
            assert record["actions"][0]["state"] == expected["actionState"]
        if "secondActionState" in expected:
            assert record["actions"][1]["state"] == expected["secondActionState"]
        if "actionOutcome" in expected:
            assert record["actions"][0]["outcome"] == expected["actionOutcome"]
        if "actionGroup" in expected:
            assert record["actions"][0]["group"] == expected["actionGroup"]
        if "reservedPrefix" in expected:
            assert record["actions"][0]["compensationChildId"].startswith(
                expected["reservedPrefix"]
            )
        if "outcome" in expected:
            assert record["outcome"] == expected["outcome"]
        if expected.get("outcomeAbsent") is True:
            assert record.get("outcome") is None
        if "rootState" in expected:
            assert record["rootState"] == expected["rootState"]
        if "rootPromiseState" in expected:
            assert promise["state"] == expected["rootPromiseState"]
        if "reportCount" in expected:
            assert len(record["actions"][0]["reports"]) == expected["reportCount"]
        if "interventionStatus" in expected:
            assert record["intervention"]["status"] == expected["interventionStatus"]
        if "interventionCount" in expected:
            assert len(record["interventions"]) == expected["interventionCount"]
        if "interventionAction" in expected:
            assert record["intervention"]["actionId"] == expected["interventionAction"]
        if "allowedResolutions" in expected:
            assert (
                record["intervention"]["allowedResolutions"]
                == expected["allowedResolutions"]
            )
        if "resolution" in expected:
            assert record["intervention"]["resolution"] == expected["resolution"]
        if "blockingActionId" in expected:
            assert record["blockingActionId"] == expected["blockingActionId"]
        if "externalWaitId" in expected:
            assert record["externalWaitId"] == expected["externalWaitId"]
        if "actionExternalWaitId" in expected:
            assert (
                record["actions"][0]["externalWaitId"]
                == expected["actionExternalWaitId"]
            )
        if "reasonKind" in expected:
            assert data["reason"]["kind"] == expected["reasonKind"]
        if "reasonWaitId" in expected:
            assert data["reason"]["waitId"] == expected["reasonWaitId"]
        if "winner" in expected:
            assert data["cancellation"]["winner"] == expected["winner"]


@pytest.mark.parametrize("vector", VECTORS, ids=[v["id"] for v in VECTORS])
async def test_compensation_vector_against_model(vector: dict[str, Any]) -> None:
    await _drive(CompensationVectorNetwork(), vector)


def _uses_cancellation(vector: dict[str, Any]) -> bool:
    return any(step["kind"] == "cancel.request" for step in vector["steps"])


# LocalNetwork intentionally does not implement run cancellation (the
# cancellation docs mark it unsupported locally), so the two cancellation
# vectors run against the model only. Every other vector must pass on both.
@pytest.mark.parametrize(
    "vector",
    [v for v in VECTORS if not _uses_cancellation(v)],
    ids=[v["id"] for v in VECTORS if not _uses_cancellation(v)],
)
async def test_compensation_vector_against_local_network(
    vector: dict[str, Any],
) -> None:
    await _drive(LocalNetwork(clock=ManualClock(1_700_000_000_000)), vector)
