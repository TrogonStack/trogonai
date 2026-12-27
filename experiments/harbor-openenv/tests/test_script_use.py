from __future__ import annotations

import json
import sys
from pathlib import Path

REALREPO = Path(__file__).resolve().parents[1] / "realrepo"
sys.path.insert(0, str(REALREPO))

import script_use


def call(tool: str) -> str:
    return json.dumps({"event": {"tool_call": {"tool_name": tool}}})


def result(preview: str, status: str = "success", tool: str = "run_script") -> str:
    body = {"tool_name": tool, "status": status, "preview": preview}
    return json.dumps({"event": {"tool_result": body}})


def test_a_run_says_how_its_scripts_ended(tmp_path: Path) -> None:
    rows = [
        {"harness": "trogonai-agent-scripts", "trial": "kept"},
        {"harness": "trogonai-agent-scripts", "trial": "lost"},
    ]
    (tmp_path / "results.jsonl").write_text("\n".join(map(json.dumps, rows)))
    session = tmp_path / "trogonai-agent-scripts/kept/agent/sessions/s"
    session.mkdir(parents=True)
    capped = "the script made more than 20 tool calls and was stopped\n\n"
    (session / "events.jsonl").write_text(
        "\n".join(
            [
                call("run_script"),
                result("3\n\n[run_script made 2 calls: read_file ok, shell ok]"),
                call("run_script"),
                result(capped + "[run_script made 20 calls: shell ok]", "failure"),
                call("run_script"),
                result("a result whose end was cut"),
                call("shell"),
                result("the script made more than 20 tool calls", tool="shell"),
                '{"event": {"tool_ca',
            ]
        )
    )

    use = script_use.load(tmp_path)["trogonai-agent-scripts"]

    assert (use.trials, use.unread) == (2, 1)
    assert use.tools == {"run_script": 3, "shell": 1}
    assert (use.scripts, use.failed, use.capped) == (3, 1, 1)
    assert use.calls == [2, 20], "a cut result has no count, which is not a zero"
    assert "1 stopped at the call limit (33.3%)" in script_use.report({"a": use})
