"""Disposable fixture layout for synthetic fidelity clients."""

from __future__ import annotations

import hashlib
import json
import urllib.error
import urllib.request
from pathlib import Path

from provider import RecordingProvider

SYNTHETIC_API_KEY = "sk-fidelity-recorder"
SYNTHETIC_MODEL = "synthetic-fidelity"


def _restore_inputs(root: Path, source: Path, record: dict) -> tuple[Path, Path, Path]:
    """Restore a local inventory tree without following links or case-supplied roots."""
    initial = record.get("initial_filesystem")
    if not isinstance(initial, dict) or initial.get("root") != "tree":
        raise ValueError("case requires a tree snapshot")
    if record.get("trust") not in ("trusted", "untrusted"):
        raise ValueError("unknown trust state")
    if record.get("home") != "/synthetic/home":
        raise ValueError("invalid case home")
    cwd = Path(record.get("cwd", "")).relative_to("/synthetic/workspace")
    if ".." in cwd.parts:
        raise ValueError("case cwd must stay in the workspace")
    if (
        source.is_symlink()
        or not source.is_dir()
        or root.is_relative_to(source.resolve())
    ):
        raise ValueError("invalid fixture tree")

    tree = root / "tree"
    digest = hashlib.sha256()
    for path in sorted(source.rglob("*")):
        relative = path.relative_to(source)
        if path.is_symlink() or relative.parts[0] not in ("home", "workspace"):
            raise ValueError("unexpected fixture entry")
        if path.is_dir():
            continue
        if not path.is_file():
            raise ValueError("fixture requires regular files")
        data = path.read_bytes()
        digest.update(relative.as_posix().encode() + b"\0")
        digest.update(hashlib.sha256(data).hexdigest().encode() + b"\n")
        target = tree / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    if digest.hexdigest() != initial.get("digest"):
        raise ValueError("case snapshot digest mismatch")
    home, work = tree / "home", tree / "workspace"
    if not home.is_dir() or not (work / cwd).is_dir():
        raise ValueError("case home or cwd missing")
    return home, work, work / cwd


def prepare_fixture(root: Path, *, script_path: Path | None = None) -> dict:
    if Path(root).is_symlink():
        raise ValueError("fixture root must not be a symbolic link")
    root = Path(root).resolve()
    real_home = Path.home().resolve()
    if root == real_home:
        raise ValueError("fixture root must not be the process home")
    script = load_script(script_path) if script_path else {}
    inventory_case = script_path is not None and (
        script_path.name == "run.json" or "initial_filesystem" in script
    )
    if inventory_case and root.is_relative_to(script_path.parent.resolve()):
        raise ValueError("output must be outside the source fixture")
    root.mkdir(parents=True, exist_ok=True)
    if any(root.iterdir()):
        raise ValueError("fixture root must be empty")
    if inventory_case:
        home, work, cwd = _restore_inputs(root, script_path.parent / "tree", script)
    else:
        home = root / "home"
        work = cwd = root / "work"
        home.mkdir()
        work.mkdir()
    logs = root / "logs"
    logs.mkdir()
    settings = root / "settings.json"
    settings.write_text(
        json.dumps(
            {
                "provider": "openai-responses",
                "api_base": "http://127.0.0.1:0/v1",
                "model": SYNTHETIC_MODEL,
                "api_key": SYNTHETIC_API_KEY,
            },
            indent=2,
            sort_keys=True,
        )
        + "\n",
        encoding="utf-8",
    )
    return {
        "root": str(root),
        "home": str(home),
        "work": str(work),
        "cwd": str(cwd),
        "trust": script.get("trust"),
        "script": script,
        "logs": str(logs),
        "settings": str(settings),
        "api_key": SYNTHETIC_API_KEY,
        "model": SYNTHETIC_MODEL,
    }


def synthetic_env(fixture: dict) -> dict[str, str]:
    home = str(Path(fixture["home"]).resolve())
    if Path(home) == Path.home().resolve():
        raise ValueError("runner refuses the process home")
    return {
        "HOME": home,
        "PATH": "/usr/bin:/bin",
        "SHELL": "/bin/sh",
        "OPENAI_API_KEY": SYNTHETIC_API_KEY,
        "NO_PROXY": "127.0.0.1,localhost",
    }


def load_script(path: Path) -> dict:
    return json.loads(Path(path).read_text(encoding="utf-8"))


def run_synthetic_case(root: Path, script_path: Path) -> list[dict]:
    fixture = prepare_fixture(root, script_path=script_path)
    script = fixture["script"]
    replies = script.get("replies", script.get("reply_script"))
    if not replies:
        raise ValueError("case has no synthetic reply script")
    fixture["model"] = script.get("model", {}).get("id", fixture["model"])
    env = synthetic_env(fixture)
    log_path = Path(fixture["logs"]) / "trace.jsonl"
    provider = RecordingProvider(
        case_id=str(script["case_id"]),
        script=list(replies),
        log_path=log_path,
    )
    base_url = provider.start()
    try:
        settings_path = Path(fixture["settings"])
        settings = json.loads(settings_path.read_text(encoding="utf-8"))
        settings["model"] = fixture["model"]
        settings["api_base"] = f"{base_url}/v1"
        settings_path.write_text(
            json.dumps(settings, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        first_status, first_body = _post(
            f"{base_url}/v1/responses",
            {
                "model": fixture["model"],
                "input": [
                    {
                        "type": "message",
                        "role": "user",
                        "content": "synthetic fidelity case",
                    }
                ],
                "stream": False,
            },
            env["OPENAI_API_KEY"],
        )
        output = first_body.get("output") if isinstance(first_body, dict) else None
        if (
            first_status == 200
            and isinstance(output, list)
            and output
            and output[0].get("type") == "function_call"
        ):
            call = output[0]
            _post(
                f"{base_url}/v1/responses",
                {
                    "model": fixture["model"],
                    "input": [
                        {
                            "type": "message",
                            "role": "user",
                            "content": "synthetic fidelity case",
                        },
                        call,
                        {
                            "type": "function_call_output",
                            "call_id": call["call_id"],
                            "output": "synthetic tool result",
                        },
                    ],
                    "stream": False,
                },
                env["OPENAI_API_KEY"],
            )
        return provider.events()
    finally:
        provider.stop()


def _post(url: str, body: dict, api_key: str) -> tuple[int, dict]:
    request = urllib.request.Request(
        url,
        data=json.dumps(body).encode(),
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {api_key}",
        },
    )
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(request, timeout=5) as response:
            return response.status, json.loads(response.read().decode())
    except urllib.error.HTTPError as error:
        try:
            return error.code, json.loads(error.read().decode())
        finally:
            error.close()
