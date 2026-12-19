"""Score paired fidelity traces without treating proposed gates as policy.

Coverage and strict match rate keep every in-scope case in the denominator.
Missing, unstable, blocked and explicitly different cases earn no match.
A report never records acceptance against a hardcoded threshold.
"""

from __future__ import annotations

import argparse
import json
import statistics
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from compare import CaseComparison, compare_case
from contract import (
    CaseSpec,
    Inventory,
    TraceEvent,
    group_by_case,
    load_inventory,
    load_jsonl,
)

STRICT_MATCH = "match"
COVERED_VERDICTS = frozenset({"match", "mismatch", "deviation"})


@dataclass
class TrialRecord:
    trial_id: str
    comparisons: dict[str, CaseComparison]
    performance: dict[str, Any] = field(default_factory=dict)
    failed: bool = False
    failure_reason: str | None = None


@dataclass
class CaseRollup:
    spec: CaseSpec
    verdict: str
    trials: tuple[CaseComparison, ...]
    first_difference: dict[str, Any] | None

    @property
    def covered(self) -> bool:
        return self.verdict in COVERED_VERDICTS

    @property
    def strict_match(self) -> bool:
        return self.verdict == STRICT_MATCH


def _rate(numerator: int, denominator: int) -> dict[str, Any]:
    return {
        "numerator": numerator,
        "denominator": denominator,
        "rate": None if denominator == 0 else numerator / denominator,
    }


def _performance_summary(samples: Sequence[Mapping[str, Any]]) -> dict[str, Any]:
    series: dict[str, list[float]] = {}
    for sample in samples:
        for key, value in sample.items():
            if isinstance(value, bool) or not isinstance(value, (int, float)):
                continue
            series.setdefault(key, []).append(float(value))
    summary: dict[str, Any] = {}
    for key, values in series.items():
        ordered = sorted(values)
        summary[key] = {
            "n": len(ordered),
            "min": ordered[0],
            "median": statistics.median(ordered),
            "max": ordered[-1],
            "tail_reported": False,
        }
    return summary


def rollup_case(spec: CaseSpec, trial_results: Sequence[CaseComparison]) -> CaseRollup:
    if not trial_results:
        comparison = CaseComparison(
            case_id=spec.case_id, verdict="missing", notes=("no trial evidence",)
        )
        return CaseRollup(
            spec=spec,
            verdict="missing",
            trials=(comparison,),
            first_difference=None,
        )
    verdicts = [item.verdict for item in trial_results]
    unique = set(verdicts)
    verdict = "unstable" if len(unique) > 1 else verdicts[0]
    first = next(
        (item.first_difference for item in trial_results if item.first_difference), None
    )
    first_dict = None
    if first is not None:
        first_dict = {
            "seq": first.seq,
            "kind": first.event_kind,
            "path": first.path,
            "reason": first.reason,
            "expected": first.expected,
            "actual": first.actual,
        }
    if spec.deviation and verdict == "match":
        verdict = "deviation"
    return CaseRollup(
        spec=spec,
        verdict=verdict,
        trials=tuple(trial_results),
        first_difference=first_dict,
    )


def _empty_bucket() -> dict[str, Any]:
    return {
        "in_scope": 0,
        "covered": 0,
        "strict_matches": 0,
        "missing": 0,
        "mismatch": 0,
        "unstable": 0,
        "deviation": 0,
        "blocked": 0,
        "critical_in_scope": 0,
        "critical_mismatches": 0,
        "families": {},
        "cases": [],
    }


def _add_family(bucket: dict[str, Any], family: str) -> dict[str, Any]:
    families = bucket["families"]
    if family not in families:
        families[family] = {
            "in_scope": 0,
            "covered": 0,
            "strict_matches": 0,
            "missing": 0,
            "mismatch": 0,
            "unstable": 0,
            "deviation": 0,
        }
    return families[family]


def build_report(
    inventory: Inventory,
    trials: Sequence[TrialRecord],
    settings: Mapping[str, Any] | None = None,
) -> dict[str, Any]:
    rollups: list[CaseRollup] = []
    for spec in inventory.cases:
        trial_results = []
        for trial in trials:
            if trial.failed:
                trial_results.append(
                    CaseComparison(
                        case_id=spec.case_id,
                        verdict="missing",
                        notes=(trial.failure_reason or "failed trial",),
                    )
                )
                continue
            comparison = trial.comparisons.get(spec.case_id)
            if comparison is None:
                comparison = CaseComparison(
                    case_id=spec.case_id,
                    verdict="missing",
                    notes=("case absent from trial",),
                )
            trial_results.append(comparison)
        rollups.append(rollup_case(spec, trial_results))

    by_style_protocol: dict[str, dict[str, Any]] = {}
    families_overall: dict[str, dict[str, Any]] = {}
    critical_mismatches: list[dict[str, Any]] = []
    deviations: list[dict[str, Any]] = []
    case_rows: list[dict[str, Any]] = []

    for rollup in rollups:
        key = f"{rollup.spec.style}/{rollup.spec.protocol}"
        bucket = by_style_protocol.setdefault(key, _empty_bucket())
        family_bucket = _add_family(bucket, rollup.spec.family)
        overall_family = families_overall.setdefault(
            rollup.spec.family,
            {
                "in_scope": 0,
                "covered": 0,
                "strict_matches": 0,
                "missing": 0,
                "mismatch": 0,
                "unstable": 0,
                "deviation": 0,
            },
        )
        for target in (bucket, family_bucket, overall_family):
            target["in_scope"] += 1
            if rollup.covered:
                target["covered"] += 1
            if rollup.strict_match:
                target["strict_matches"] += 1
            if rollup.verdict in target:
                target[rollup.verdict] += 1
        if rollup.spec.critical:
            bucket["critical_in_scope"] += 1
            if not rollup.strict_match:
                bucket["critical_mismatches"] += 1
                critical_mismatches.append(
                    {
                        "case_id": rollup.spec.case_id,
                        "style": rollup.spec.style,
                        "protocol": rollup.spec.protocol,
                        "family": rollup.spec.family,
                        "verdict": rollup.verdict,
                        "first_difference": rollup.first_difference,
                    }
                )
        if rollup.spec.deviation or rollup.verdict == "deviation":
            deviations.append(
                {
                    "case_id": rollup.spec.case_id,
                    "style": rollup.spec.style,
                    "protocol": rollup.spec.protocol,
                    "reason": rollup.spec.deviation or "declared deviation",
                    "verdict": rollup.verdict,
                }
            )
            bucket["deviation"] = bucket.get("deviation", 0)
        row = {
            "case_id": rollup.spec.case_id,
            "style": rollup.spec.style,
            "protocol": rollup.spec.protocol,
            "family": rollup.spec.family,
            "critical": rollup.spec.critical,
            "deviation": rollup.spec.deviation,
            "verdict": rollup.verdict,
            "covered": rollup.covered,
            "strict_match": rollup.strict_match,
            "first_difference": rollup.first_difference,
            "trials": [item.to_dict() for item in rollup.trials],
        }
        case_rows.append(row)
        bucket["cases"].append(rollup.spec.case_id)

    for bucket in by_style_protocol.values():
        bucket["coverage"] = _rate(bucket["covered"], bucket["in_scope"])
        bucket["strict_match_rate"] = _rate(
            bucket["strict_matches"], bucket["in_scope"]
        )
        for family in bucket["families"].values():
            family["coverage"] = _rate(family["covered"], family["in_scope"])
            family["strict_match_rate"] = _rate(
                family["strict_matches"], family["in_scope"]
            )

    for family in families_overall.values():
        family["coverage"] = _rate(family["covered"], family["in_scope"])
        family["strict_match_rate"] = _rate(
            family["strict_matches"], family["in_scope"]
        )

    in_scope = len(rollups)
    covered = sum(1 for item in rollups if item.covered)
    matches = sum(1 for item in rollups if item.strict_match)

    protocols_without_evidence = sorted(
        {
            f"{spec.style}/{spec.protocol}"
            for spec in inventory.cases
            if by_style_protocol[f"{spec.style}/{spec.protocol}"]["covered"] == 0
        }
    )

    trial_history = []
    performance_samples = []
    for trial in trials:
        trial_history.append(
            {
                "trial_id": trial.trial_id,
                "failed": trial.failed,
                "failure_reason": trial.failure_reason,
                "performance": trial.performance,
                "verdicts": {
                    case_id: comparison.verdict
                    for case_id, comparison in trial.comparisons.items()
                },
            }
        )
        if trial.performance:
            performance_samples.append(trial.performance)

    return {
        "comparison_version": inventory.comparison_version,
        "settings": dict(settings or {}),
        "acceptance": {
            "policy": "none",
            "note": "Proposed release gates are not applied. This report records counts only.",
        },
        "in_scope": in_scope,
        "coverage": _rate(covered, in_scope),
        "strict_match_rate": _rate(matches, in_scope),
        "by_style_protocol": by_style_protocol,
        "by_family": families_overall,
        "critical_mismatches": critical_mismatches,
        "deviations": deviations,
        "protocols_without_evidence": protocols_without_evidence,
        "cases": case_rows,
        "trials": trial_history,
        "performance_variability": _performance_summary(performance_samples),
        "failure_history": [
            item
            for item in trial_history
            if item["failed"]
            or any(verdict != "match" for verdict in item["verdicts"].values())
        ],
    }


def compare_inventory_traces(
    inventory: Inventory,
    reference_events: Sequence[TraceEvent],
    candidate_events: Sequence[TraceEvent],
) -> dict[str, CaseComparison]:
    reference = group_by_case(reference_events)
    candidate = group_by_case(candidate_events)
    specs = inventory.by_id()
    results: dict[str, CaseComparison] = {}
    for spec in inventory.cases:
        results[spec.case_id] = compare_case(
            spec.case_id,
            reference.get(spec.case_id),
            candidate.get(spec.case_id),
            spec,
        )
    for case_id in {*reference, *candidate} - set(specs):
        results[case_id] = compare_case(
            case_id,
            reference.get(case_id),
            candidate.get(case_id),
            None,
        )
    return results


def load_settings(path: Path | None) -> dict[str, Any]:
    if path is None:
        return {}
    raw = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise TypeError("settings must be a JSON object")
    return raw


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Compare fidelity traces and write a count-only report."
    )
    parser.add_argument("--inventory", required=True, type=Path)
    parser.add_argument("--reference", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--settings", type=Path)
    parser.add_argument("--trial-id", default="trial-0")
    parser.add_argument("--json", type=Path, help="Write the report JSON to this path")
    args = parser.parse_args(list(argv) if argv is not None else None)

    inventory = load_inventory(args.inventory)
    comparisons = compare_inventory_traces(
        inventory,
        load_jsonl(args.reference),
        load_jsonl(args.candidate),
    )
    trial = TrialRecord(trial_id=args.trial_id, comparisons=comparisons)
    report = build_report(inventory, [trial], load_settings(args.settings))
    text = json.dumps(report, indent=2, sort_keys=True, ensure_ascii=False)
    if args.json is not None:
        args.json.write_text(text + "\n", encoding="utf-8")
    else:
        print(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
