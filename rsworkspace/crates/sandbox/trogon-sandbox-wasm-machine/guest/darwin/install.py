"""Install the opt-in RAM checkpoint hook in an unpacked Darwin build tree."""

from pathlib import Path
import shutil
import sys

source = Path(sys.argv[1]) / "src/Kernel/xnu/bsd/kern/bsd_init.c"
original = source.read_text()
anchor = "void\nbsd_init(void)\n{"
start = "\tbsd_utaskbootstrap();"
if original.count(anchor) != 1 or original.count(start) != 1 or "trogon_clone_init" in original:
    raise SystemExit("unexpected bsd_init source or hook already installed")
patched = original.replace(anchor, '#include "ram_clone.h"\n\n' + anchor)
patched = patched.replace(start, "\ttrogon_clone_init();\n" + start)
shutil.copyfile(Path(__file__).with_name("ram_clone.h"), source.with_name("ram_clone.h"))
source.write_text(patched)
