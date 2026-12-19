"""Read compiler output using the existing scheduler LLBC loader."""
import importlib.util
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("scheduler_llbc", ROOT / "projects/scheduler-proof/llbc.py")
LLBC = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = LLBC
SPEC.loader.exec_module(LLBC)

Crate = LLBC.Crate
name = LLBC.name
index = LLBC.index
RECORD = "trogon_scheduler::processor::execution::wakeup::journal::record"


def load(path):
    return Crate(Path(path))
