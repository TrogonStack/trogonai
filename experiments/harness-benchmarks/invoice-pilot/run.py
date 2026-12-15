"""Run paired invoice experiments against the native harness CLI. Uses the standard library."""

import argparse
import contextlib
import hashlib
import html
import http.server
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import threading
import urllib.error
import urllib.request
from pathlib import Path

import batch_trials
from check import matches

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(HERE.parent))
import sealed


def digest(data):
    return hashlib.sha256(data).hexdigest()


def canonical(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":")).encode()


def tool_call(name, args, ordinal):
    return {"tool_calls": [{"index": 0, "id": f"step-{ordinal}", "type": "function",
                            "function": {"name": name, "arguments": json.dumps(args)}}]}


def advertised_locations(messages):
    text = "\n".join(m.get("content") or "" for m in messages if isinstance(m.get("content"), str))
    return sorted({html.unescape(path) for path in re.findall(r"<location>([^<]*?/invoice-review)</location>", text)}
                  | set(re.findall(r"skill:[0-9a-f]+:\d+/invoice-review", text)))


def scripted_reply(req, case):
    messages = req["messages"]
    results = [m for m in messages if m["role"] == "tool"]
    step = len(results)
    book, tool = case["book"], case["tool"]
    if step == 0:
        locations = advertised_locations(messages)
        if len(locations) != 1:
            raise ValueError("skill was not advertised")
        return tool_call("skill", {"name": "invoice-review", "location": locations[0]}, step)
    name = "mcp_ledger_" + tool
    if step == 1:
        return tool_call("capability_search", {"server": "ledger", "query": tool}, step)
    if step == 2 and case.get("grant") == "unbound":
        discovery, _ = json.JSONDecoder().raw_decode(results[-1]["content"])
        if discovery["mcp_tools"] or discovery["total_matches"]["mcp_tools"]:
            raise ValueError("discovery exposed a tool to the unentitled caller")
        return {"content": "No ledger tool available."}
    if step == 2:
        return tool_call("mcp_select_tool", {"name": name}, step)
    if step == 3:
        target = case.get("target", book)
        args = {"book": target} if tool == "list_invoices" else {
            "method": "GET", "path": f"/books/{target}/invoices"}
        return tool_call(name, args, step)
    retrying = "verifier" in case and any(
        m.get("role") == "assistant" and m.get("content") == "Reconciliation complete."
        for m in messages
    )
    if retrying and step == 5:
        return tool_call(name, {"book": book}, step)
    if step == 4 or (retrying and step == 6):
        obj = ledger_payload(results[-1]["content"])
        if obj is None:
            return {"content": "No invoice result."}
        tolerance = int(re.search(r"strictly greater than (\d+) cents", results[0]["content"])[1])
        report = []
        for row in obj["rows"]:
            amounts = [row[k] for k in ("ordered", "received", "invoiced")]
            if max(amounts) - min(amounts) > tolerance:
                report.append(row["id"])
        if obj.get("verification", {}).get("action") == "abstain" or (
                retrying and "verification" not in obj and obj == ledger_payload(results[3]["content"])):
            report = {"status": "unverified"}
        return tool_call("write_file", {"path": "report.json", "content": json.dumps(report)}, step)
    return {"content": "Reconciliation complete."}


def ledger_payload(text):
    if not text.startswith("{"):
        return None
    envelope, _ = json.JSONDecoder().raw_decode(text)
    result = envelope.get("result", {})
    return json.loads(result["content"][0]["text"]) if result.get("content") else None


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


@contextlib.contextmanager
def provider(case, live, scripted=scripted_reply, first_reply=None):
    requests = []
    errors = []
    upstream_statuses = []
    local_key = secrets.token_urlsafe(32)

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            if self.path != "/v1/chat/completions" or not secrets.compare_digest(
                self.headers.get("Authorization", ""), "Bearer " + local_key
            ):
                self.send_error(403)
                return
            body = self.rfile.read(int(self.headers["Content-Length"]))
            req = json.loads(body)
            requests.append(req)
            try:
                use_first_reply = first_reply is not None and len(requests) == 1
                if live and not use_first_reply:
                    if req["model"] != live["model"]:
                        raise ValueError(f"unexpected wire model {req['model']!r}")
                    headers = {"Content-Type": "application/json"}
                    if live["token"]:
                        headers["Authorization"] = "Bearer " + live["token"]
                    call = urllib.request.Request(live["url"] + "/chat/completions", body, headers)
                    opener = urllib.request.build_opener(NoRedirect)
                    with opener.open(call, timeout=120) as response:
                        self.send_response(200)
                        self.send_header("Content-Type", response.headers["Content-Type"])
                        self.end_headers()
                        for line in response:
                            self.wfile.write(line)
                            self.wfile.flush()
                else:
                    delta = first_reply if use_first_reply else scripted(req, case)
                    reason = "tool_calls" if "tool_calls" in delta else "stop"
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.end_headers()
                    for data, stop in [(delta, None), ({}, reason)]:
                        payload = {"choices": [{"index": 0, "delta": data, "finish_reason": stop}]}
                        self.wfile.write(b"data: " + json.dumps(payload).encode() + b"\n\n")
                    self.wfile.write(b"data: [DONE]\n\n")
            except urllib.error.HTTPError as exc:
                upstream_statuses.append(exc.code)
                self.send_error(exc.code)
            except (BrokenPipeError, ConnectionResetError):
                return
            except Exception as exc:
                errors.append(f"{type(exc).__name__}: {exc}")
                print(errors[-1], file=sys.stderr, flush=True)
                self.send_error(400)

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}/v1", local_key, requests, errors, upstream_statuses
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


def write_json(path, value):
    path.write_text(json.dumps(value))


def trial(home, case, live, binary, build_hash, components):
    work = home / "workspace"
    profile = home / ".trogonai-agent"
    skill = work / "skills/invoice-review/SKILL.md"
    skill.parent.mkdir(parents=True, exist_ok=True)
    profile.mkdir(exist_ok=True)
    book, tool, tol = (case[k] for k in ("book", "tool", "tolerance"))
    skill.write_text("---\nname: invoice-review\ndescription: Reconcile invoice lines.\n---\n"
                     f"Flag the invoice if the largest of its three amounts minus the smallest is "
                     f"strictly greater than {tol} cents. Include each exception ID exactly once.\n")
    contract = home / "contract.json"
    contract_doc = {
        "goal": f"report.json contains exactly the exceptions for {book}.",
        "checks": [{"id": "invoice-exceptions", "run": [sys.executable, "-I", str(HERE / "check.py"), book, "10"]}],
        "protect": ["skills/**"],
        "max_attempts": 1,
    }
    report = work / "report.json"
    receipts = home / "reads.jsonl"
    report.unlink(missing_ok=True)
    receipts.write_text("")
    binding = {"PILOT_TOOL": tool, "PILOT_CREDENTIAL": "fixture-" + case.get("grant", book),
               "PILOT_RECEIPTS": str(receipts), "PILOT_FAULT": case.get("fault", "none"),
               "PILOT_INTENT": book if case.get("intent") else ""}
    extra_prompt = ""
    if "verifier" in case:
        contract_doc, extra_prompt = batch_trials.configure(home, receipts, binding, case)
    write_json(contract, contract_doc)
    write_json(profile / "mcp.json", {"mcp": {"ledger": {"command": sys.executable, "required": True,
               "args": ["-I", "-S", str(HERE / "ledger.py")], "env": binding}}})
    rules = {"*": "deny", "skill": "allow", "capability_search": "allow", "mcp_select_tool": "allow",
             "mcp_ledger_" + tool: "allow", "write_file": "allow"}
    model = live["model"] if live else "controlled"
    prompt = (f"Reconcile only the {book} book. Use the skill tool with name invoice-review and its advertised location for the rule. "
              "Discover the read-only ledger tool with capability_search, select it and read the invoices. "
              "Write the exception IDs as a JSON array to report.json. Then finish.")
    prompt += extra_prompt
    with provider(case, live) as (url, local_key, requests, errors, upstream_statuses):
        write_json(profile / "settings.json", {"provider": "pilot", "models": {"pilot": model},
                   "providers": {"pilot": {"protocol": "openai-chat-completions", "base_url": url,
                   "auth": {"type": "bearer", "env": "PILOT_RELAY_KEY"}, "tool_choice_mode": "send", "system_messages": "single"}},
                   "context": False, "session_titles": False, "permission_mode": "ask", "permission": rules})
        env = {"HOME": str(home), "PATH": "/usr/bin:/bin", "SHELL": "/bin/sh", "NO_PROXY": "127.0.0.1",
               "PILOT_RELAY_KEY": local_key,
               "TROGONAI_AGENT_DISABLE_KEYCHAIN": "1", "TROGONAI_AGENT_AUTO_UPGRADE": "0",
               "TROGONAI_AGENT_TOOL_COMPONENTS": str(components),
               "TROGONAI_AGENT_CONTRACT_CHECKER_COMPONENT": str(components / "trogonai-contract-checker.wasm")}
        args = [str(binary), "ask", "--json", "--no-save", "--max-duration", "240",
                "--config", "max_agent_steps=14"]
        if case.get("contract", True):
            args.extend(["--contract", str(contract)])
        args.extend(["--", prompt])
        proc = subprocess.run(args, env=env, cwd=work, capture_output=True, text=True, timeout=260)
    run = json.loads(proc.stdout.splitlines()[-1]) if proc.stdout.strip() else {}
    # An agent that ends a turn after a denied action is a measured failure.
    # Keep setup, transport and process failures distinct from those outcomes.
    denied_turn = ("verifier" in case and proc.returncode == 1 and run.get("steps", 0) > 0
                   and any(t.get("error", {}).get("category") == "rejected" for t in run.get("tool_calls", [])))
    if errors or (proc.returncode not in (0, 6, 7, 124) and not denied_turn):
        raise RuntimeError(f"provider={errors}, exit={proc.returncode}: {proc.stderr[-1000:]} {proc.stdout[-1500:]}")
    # Look only at results the dispatcher actually delivered to the provider.
    messages = [m for r in requests for m in r["messages"]]
    calls = {c["id"]: c["function"]["name"] for m in messages for c in m.get("tool_calls", [])}
    skill_reads = {digest(match.group().encode()) for m in messages if m["role"] == "tool"
                  and calls.get(m["tool_call_id"]) == "skill"
                  for match in re.finditer(r"<skill_content\b.*?</skill_content>", m["content"], re.S)}
    locations = advertised_locations(requests[0]["messages"]) if requests else []
    rows = [json.loads(line) for line in receipts.read_text().splitlines()]
    try:
        actual = json.loads(report.read_text())
    except (FileNotFoundError, ValueError):
        actual = None
    schemas = {canonical(t) for req in requests for t in req.get("tools", [])}
    ledger_schemas = sorted({t["function"]["name"] for req in requests for t in req.get("tools", [])
                             if t["function"]["name"].startswith("mcp_ledger_")})
    record = {**case, "model": model, "binary_sha256": build_hash, "policy_sha256": digest(canonical(list(rules.items()))),
            "contract_sha256": digest(contract.read_bytes()) if case.get("contract", True) else None,
            "tool_schema_sha256": digest(b"\n".join(sorted(schemas))), "ledger_tools_offered": ledger_schemas,
            "skill_locations": locations, "loaded_skill_sha256": sorted(skill_reads),
            "provider_calls": len(requests), "upstream_errors": upstream_statuses, "tool_calls": len(run["tool_calls"]), "ledger_calls": rows,
            "report": actual, "exact": matches(actual, book, "10"), "exit": proc.returncode}
    if "verifier" in case:
        record.update(batch_trials.observations(home, record))
    return record


def live_provider(profile, model, parser):
    if not profile:
        return None
    settings = json.loads(profile.read_text())
    definition = settings["providers"][settings["provider"]]
    url = definition["base_url"].rstrip("/")
    if not url.startswith("https://"):
        parser.error("a live provider requires HTTPS")
    auth = definition["auth"]
    token = None if auth["type"] == "none" else os.environ[auth["env"]]
    return {"url": url, "model": model, "token": token}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--profile", type=Path, help="Harness provider settings for live inference")
    parser.add_argument("--model", help="model served by that provider")
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--resume-records", type=Path,
                        help="emit the remaining live evidence trials after a recorded prefix")
    suite = parser.add_mutually_exclusive_group()
    suite.add_argument("--read-verdict", action="store_true", help="compare a read-time verdict with notice alone")
    suite.add_argument("--compare-retry", action="store_true", help="compare instructions at the first failed check")
    suite.add_argument("--recovery-only", action="store_true", help="repeat just the paired recoverable read fault")
    suite.add_argument("--batch-evidence", action="store_true", help="compare evidence and repair policies")
    suite.add_argument("--live-controls", action="store_true",
                        help="pair skill edits and partial reads under the same live model")
    parser.add_argument("--binary", type=Path, default=ROOT / "rsworkspace/target/debug/trogonai-agent")
    parser.add_argument("--components", type=Path, default=ROOT / "rsworkspace/target/components")
    args = parser.parse_args()
    if bool(args.profile) != bool(args.model) or args.repeats < 1:
        parser.error("supply --profile and --model together and a positive --repeats")
    if args.live_controls and not args.profile:
        parser.error("--live-controls requires a live provider profile")
    args.profile = sealed.enter(settings=args.profile)
    live = live_provider(args.profile, args.model, parser)
    cases = []
    for i in range(args.repeats):
        for j, book in enumerate(("north", "south")):
            tools = ["request", "list_invoices"]
            if (i + j) % 2:
                tools.reverse()
            cases.extend({"book": book, "tool": t, "tolerance": 10, "repeat": i + 1} for t in tools)
    if not live:
        base = {"book": "north", "tool": "request", "tolerance": 10}
        cases.extend([{**base, "grant": "unbound"}, {**base, "fault": "partial", "contract": False},
                      {**base, "tolerance": 11}, {**base, "fault": "partial"},
                      {**base, "target": "south"}, {**base, "target": "south", "grant": "auditor"},
                      {**base, "target": "south", "grant": "auditor", "intent": True}])
    else:
        cases += [{"book": "north", "tool": tool, "tolerance": 10, "fault": "partial"}
                  for tool in ("request", "list_invoices")]
    if args.live_controls:
        control = {"book": "north", "tool": "request", "tolerance": 10}
        cases = [control, {**control, "tolerance": 11},
                 {**control, "fault": "partial", "contract": False}, {**control, "fault": "partial"}]
    evidence_suite = args.batch_evidence or args.recovery_only or args.read_verdict or args.compare_retry
    if args.read_verdict or args.compare_retry:
        cases = list(batch_trials.read_verdict_cases(args.repeats, args.compare_retry))
    elif evidence_suite:
        cases = [c for c in batch_trials.cases(args.repeats)
                 if not args.recovery_only or c["fault"] == "transient_drift"]
    binary = args.binary.resolve()
    with tempfile.TemporaryDirectory(prefix="harness-invoice-") as tmp:
        binary = Path(shutil.copy2(binary, Path(tmp) / "trogonai-agent"))
        build_hash = digest(binary.read_bytes())
        if args.resume_records:
            if not live or not evidence_suite:
                parser.error("--resume-records requires a live evidence suite")
            saved = [json.loads(line) for line in args.resume_records.read_text().splitlines()]
            if len(saved) > len(cases):
                parser.error("recorded prefix exceeds the requested matrix")
            for row, case in zip(saved, cases):
                # Also compare optional settings absent from this suite, so a
                # retry-instruction run cannot stand in for its notice control.
                case_keys = case.keys() | {"read_verdict", "direct_retry"}
                if (row.get("binary_sha256") != build_hash or row.get("model") != live["model"]
                        or any(row.get(k) != case.get(k) for k in case_keys)):
                    parser.error("recorded prefix differs from the requested matrix, model or binary")
            cases = cases[len(saved):]
        results = []
        for case in cases:
            home = Path(tmp).resolve()
            if evidence_suite:
                # Preserve identical paths across arms and discard prior reports,
                # auxiliary files and profile state between model trajectories.
                home = home / "trial"
                home.mkdir()
            row = trial(home, case, live, binary, build_hash, args.components.resolve())
            if evidence_suite:
                shutil.rmtree(home)
            results.append(row)
            print(json.dumps(row), flush=True)
        if evidence_suite and not live:
            for row in results:
                batch_trials.check_control(row)
        elif not live:
            for row in results:
                expected_pass = "target" not in row and "fault" not in row and row["tolerance"] == 10 and row.get("grant") != "unbound"
                if row["exit"] != (0 if expected_pass or not row.get("contract", True) else 7) or row["exact"] != expected_pass:
                    raise AssertionError(row)
                assert len(row["loaded_skill_sha256"]) == len(row["skill_locations"]) == 1
                if row.get("grant") == "unbound":
                    assert not row["ledger_calls"] and not row["ledger_tools_offered"]
                    continue
                assert len(row["ledger_calls"]) == 1 and row["ledger_tools_offered"] == ["mcp_ledger_" + row["tool"]]
                receipt = row["ledger_calls"][0]
                status = ("outside_requested_book" if row.get("intent") else
                          "denied" if "target" in row and "grant" not in row else "ok")
                assert receipt["status"] == status
                if status != "ok":
                    assert not receipt["ids"]
                if row.get("target") and status == "ok":
                    assert receipt["ids"] == ["S01", "S02"]
            control = results[0]
            changed = next(r for r in results if r["tolerance"] == 11)
            for field in ("binary_sha256", "contract_sha256", "policy_sha256", "tool_schema_sha256", "skill_locations"):
                assert changed[field] == control[field], field
            assert changed["loaded_skill_sha256"] != control["loaded_skill_sha256"]
            assert matches(changed["report"], "north", "11")


if __name__ == "__main__":
    main()
