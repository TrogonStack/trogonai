"""Continuously edit A2 while tracking the same sequence in RAM and an append-only file."""
import os
from pathlib import Path
import subprocess
import sys
import time
import traceback

import uno

JOURNAL = Path("/tmp/calc-checkpoint-writer.journal")
FAILURE = Path("/tmp/calc-checkpoint-writer.error")


def write():
    context = uno.getComponentContext()
    resolver = context.ServiceManager.createInstanceWithContext(
        "com.sun.star.bridge.UnoUrlResolver", context
    )
    remote = resolver.resolve("uno:pipe,name=calc-checkpoint-writer;urp;StarOffice.ComponentContext")
    desktop = remote.ServiceManager.createInstanceWithContext("com.sun.star.frame.Desktop", remote)
    cell = desktop.getCurrentComponent().Sheets.getByIndex(0).getCellRangeByName("A2")
    sequence = 0
    with JOURNAL.open("xb", buffering=0) as journal:
        while True:
            assert os.fstat(journal.fileno()).st_size == sequence, "filesystem and process resumed at different edits"
            assert cell.Value == sequence, "Calc and writer resumed at different edits"
            cell.Value = sequence + 1
            journal.write(b"x")
            sequence += 1
            time.sleep(0.03)


def verify_progress():
    start = JOURNAL.stat().st_size if JOURNAL.exists() else 0
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if FAILURE.exists():
            raise RuntimeError(FAILURE.read_text())
        if JOURNAL.exists() and JOURNAL.stat().st_size >= start + 3:
            return
        time.sleep(0.05)
    raise TimeoutError("writer did not complete three more consistent edits")


if sys.argv[1] == "run":
    try:
        write()
    except Exception:
        FAILURE.write_text(traceback.format_exc())
        raise
elif sys.argv[1] == "start":
    subprocess.Popen([sys.executable, __file__, "run"], stdin=subprocess.DEVNULL,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    verify_progress()
elif sys.argv[1] == "verify":
    verify_progress()
else:
    raise ValueError(sys.argv[1])
