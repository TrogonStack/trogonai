"""Private diagnostics for an interrupted offline Harness assignment."""

import hashlib
from enum import Enum

REPORT = "harness-failure.json"
OUTPUTS = ("change.patch", "candidate.rs", "harness.json", "controls.json")


class Phase(Enum):
    STARTUP = "The offline model or its workspace failed to start."
    INFERENCE = "Harness could not finish the model request."
    TIMEOUT = "The Harness request timed out."
    RESPONSE = "Harness returned an invalid response or changed unexpected files."
    EDIT = "Harness did not report a successful edit that changed the candidate."
    PROFILE = "The pinned model or tool profile could not be confirmed."
    SCOPE = "The edit exceeded the permitted Scheduler change."
    WORKSPACE = "Scheduler regression inputs could not be prepared or changed."
    FORMAT = "Scheduler formatting failed. Check rustfmt and the proposed edit."
    REGRESSION = "Scheduler formatting or regression checks failed."
    TESTS = "Scheduler comparison or regression tests failed. Check the offline Cargo inputs and edit."
    SAVE = "The candidate or its receipts could not be saved."

    def record(self, launch):
        return {
            "schema": 1,
            "launch_digest": hashlib.sha256(launch.encode()).hexdigest(),
            "phase": self.name.lower(),
        }


def interrupted(state):
    files = [state / name for name in ("launch.json", *OUTPUTS)]
    if (state / REPORT).exists() or any(path.is_symlink() for path in files):
        return True
    return any(path.exists() for path in files) and not all(
        path.is_file() and path.stat().st_size > 0 for path in files
    )
