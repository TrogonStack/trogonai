"""Read a candidate proof with the trusted release checkout's validators and tools."""

import json
import sys
from contextlib import redirect_stdout
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / "projects/verification-platform"), str(ROOT / "projects/scheduler-proof")]

import evidence
import verify


def inspect(checkout, store, receipt, commit, candidate):
    resume = str(Path("rsworkspace") / verify.DECIDE)
    packet = evidence.inspect(store, receipt)
    if (packet["producer"] != "scheduler-proof" or packet["changed"] != [resume]
            or packet["inputs"][resume] != candidate
            or "removalPreventsResume" not in packet["observation"]["inventory"]):
        raise ValueError("proof does not cover the changed source")

    # The caller checks that these are the only differences from the trusted base.
    identity = verify.inputs(verify.check())
    identity["revision"] = commit
    identity["files_sha256"][resume] = candidate
    folder = checkout / "projects/scheduler-proof/.evidence"
    if (folder.is_symlink() or any(p.is_symlink() for p in folder.iterdir())
            or evidence.artifact(folder / "result.json") != evidence.get(store, packet["artifacts"]["result.json"])):
        raise ValueError("owner receipt changed")
    with redirect_stdout(sys.stderr):
        verify.validate(identity, folder)
    return dict(packet, commit=commit, changed=[])


if __name__ == "__main__":
    print(json.dumps(inspect(Path(sys.argv[1]), Path(sys.argv[2]), *sys.argv[3:])))
