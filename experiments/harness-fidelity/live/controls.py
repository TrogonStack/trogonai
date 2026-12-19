"""Choose paired inputs before either process starts. No access to captures."""

import base64
import hashlib
import json
import re
import shutil
from contextlib import contextmanager
from pathlib import Path

import freehand_controls
import pi_controls
from pi_shell import reference_shell

MODE = "paired-host-inputs-v2"


class Controls:
    def __init__(self, pair, case):
        if not re.fullmatch("[0-9a-f]{32}", pair):
            raise ValueError("expected 16 bytes of pair entropy in hex")
        digest = hashlib.sha256(f"{pair}/{case}".encode()).hexdigest()
        self.root = Path("/private/tmp") / ("tmp" + digest[:32])
        self.session_id = digest[32:37] + "-" + digest[37:43]
        self.freehand = case.startswith("fh.")
        self.recovery_name = (
            "t001_c1.txt" if self.freehand else f"pi-bash-{digest[43:59]}.log"
        )

    @contextmanager
    def directory(self):
        # The candidate uses a local directory, the reference a container tmpfs.
        # Never reuse or clean up a directory we didn't create.
        self.root.mkdir(mode=0o700)
        try:
            yield self.root
        finally:
            shutil.rmtree(self.root)

    def reference(self, cmd, home, cwd, private, env):
        if self.freehand:
            return freehand_controls.controlled_command(
                cmd, session_id=self.session_id, recovery_name=self.recovery_name
            )
        reference_shell(home, private, env)
        return pi_controls.controlled_command(
            cmd,
            home=home,
            cwd=cwd,
            session_id=self.session_id,
            recovery_name=self.recovery_name,
            env=env,
        )

    def candidate(self, cmd, binary):
        index = cmd.index(str(binary)) + 1
        entropy = list(base64.urlsafe_b64decode(self.session_id))
        inputs = json.dumps([entropy, self.recovery_name])
        return [*cmd[:index], "--fixture", inputs, *cmd[index:]]

    def evidence(self, home, cwd, reference, discover):
        if reference and not self.freehand:
            item = pi_controls.session_evidence(home, cwd, self.session_id)
        else:
            item = discover(
                home,
                cwd,
                "fh" if self.freehand else "pi",
                reference=reference,
                controlled=True,
            )
        if item != self.session_record():
            raise ValueError("session identity not backed by a matching record")
        return item

    def session_record(self):
        directory = self.root / "tree/home/.trogonai-agent/sessions" / self.session_id
        if self.freehand:
            return {"path": str(directory)}
        return {"path": str(directory / "events.jsonl"), "id": self.session_id}


def validate_controls(row):
    if "control_mode" not in row and "pair" not in row:
        return
    if row.get("control_mode") not in ("paired-host-inputs-v1", MODE) or not isinstance(
        row.get("pair"), str
    ):
        raise ValueError("invalid control metadata")
    controls = Controls(row["pair"], row["case_id"])
    if (
        row.get("home") != str(controls.root / "tree/home")
        or row.get("shell_session") != controls.session_record()
    ):
        raise ValueError("controlled session does not match fixture")
