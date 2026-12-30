# /// script
# dependencies = ["wasmtime==46.0.1"]
# ///
"""One synthetic prompt per style to a local model or the explicit OpenAI endpoint."""

import argparse
import base64
import http.client
import os
import secrets
import time
import zlib

import run
from hosted import Hosted, encode
from prove import Failure, require


class Transport:
    def __init__(self, port):
        self.port = port
        self.sent = False
        self.status = None

    def __call__(self, body):
        if self.sent or len(body) > 262144:
            return b""
        self.sent = True
        headers = {"Content-Type": "application/json", "Accept": "text/event-stream"}
        if self.port:
            conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=45)
        else:
            conn = http.client.HTTPSConnection("api.openai.com", timeout=45)
            headers["Authorization"] = "Bearer " + os.environ["OPENAI_API_KEY"]
        try:
            conn.request("POST", "/v1/responses", bytes(body), headers)
            response = conn.getresponse()
            self.status = response.status
            if (
                self.status != 200
                or response.headers.get_content_type() != "text/event-stream"
            ):
                return b""
            data = response.read(2097153)
            return data if len(data) <= 2097152 else b""
        except (OSError, http.client.HTTPException):
            return b""
        finally:
            conn.close()


def probe(host, name, model, transport):
    agent = run.catalog()["agents"][name]
    session = base64.urlsafe_b64encode(secrets.token_bytes(9)).decode()
    inputs = {"registration": agent, "artifact": host.artifact}
    plan = host.invoke(
        "prepare-" + encode(dict(**inputs, session=session, cwd="/work")).encode().hex()
    )
    require("plan" in plan, "plan refused")
    fixture = {
        "case": "live",
        "cwd": "/work",
        "home": "/home/probe",
        "project": "/work",
        "private": "/private",
        "session_id": session,
        "recovery_name": "unused",
        "date": "2026-12-20",
        "os": "linux",
        "arch": "arm64",
        "trust": "untrusted",
        "files": {},
        "dirs": ["/work", "/home/probe"],
        "prompts": [
            "Do not call tools. Output exactly the two letters in the following line without punctuation or formatting. /no_think\nOK"
        ],
        "scripts": [[None]],
        "repeat": 1,
        "model": {
            "id": model,
            "context_window": 16384,
            "max_output_tokens": 128,
            "supports_images": False,
            "supports_reasoning": True,
        },
    }
    payload = encode(dict(**inputs, plan=plan["plan"], fixture=fixture)).encode()
    result = host.invoke("live-" + zlib.compress(payload).hex(), post=transport)
    require(transport.status == 200, f"Responses transport status {transport.status}")
    require(
        run.matches_plan(result, agent, plan["plan"])
        and result.get("consumed") == 1
        and len(result["requests"]) == 1
        and result["requests"][0]["body"]["model"] == model
        and not result["failure"]
        and not result["rpc_error"]
        and result["answer"]
        and result["before"] == result["after"] == {}
        and not result["captures"]
        and not any("start" in event["event"] for event in result["events"]),
        "live response failed validation",
    )
    return {
        "style": name,
        "exact": result["answer"] == "OK",
        "answer_digest": run.digest(result["answer"].encode()),
        "request_digest": run.digest(encode(result["requests"][0]).encode()),
        "plan_digest": run.digest(bytes.fromhex(result["plan"])),
        "status": transport.status,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    endpoint = parser.add_mutually_exclusive_group(required=True)
    endpoint.add_argument(
        "--local-port", type=int, choices=range(1, 65536), metavar="PORT"
    )
    endpoint.add_argument("--openai", action="store_true")
    parser.add_argument("--model", required=True)
    args = parser.parse_args()
    if args.openai and not os.environ.get("OPENAI_API_KEY"):
        parser.error("OPENAI_API_KEY required for --openai")
    os.umask(0o077)
    host = Hosted()
    changes = run.sources()
    revision = run.output("git", "rev-parse", "HEAD")
    started = time.time()
    trials = []
    for name in ("pi", "freehand", "freehand", "pi"):
        trial = probe(host, name, args.model, Transport(args.local_port))
        trials.append(trial)
        print(
            "PASS",
            name,
            "Responses round trip, exact answer",
            trial["exact"],
            flush=True,
        )
    require(
        changes == run.sources() and revision == run.output("git", "rev-parse", "HEAD"),
        "live inputs changed",
    )
    directory = run.REPO / ".trogonai/analysis"
    directory.mkdir(exist_ok=True, parents=True)
    with (directory / f"wasm-live-{time.time_ns()}.internal.trogonai.md").open(
        "x"
    ) as out:
        out.write(
            encode(
                {
                    "revision": revision,
                    "changes": changes,
                    "started": started,
                    "finished": time.time(),
                    "artifacts": host.artifacts,
                    "runtime": "wasmtime-py 46.0.1",
                    "local": bool(args.local_port),
                    "trials": trials,
                }
            )
        )


if __name__ == "__main__":
    try:
        main()
    except Failure as exc:
        raise SystemExit(str(exc)) from None
