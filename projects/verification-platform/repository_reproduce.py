"""Print a starter's focused check and a disposable counterexample without running it."""

from dataclasses import dataclass

from evidence import TOOLCHAIN


@dataclass(frozen=True)
class Starter:
    check: str
    guide: str
    setup: str
    scope: str
    file: str
    mutation: str
    failure: str


STARTERS = {
    "lean": Starter(
        check="removal",
        guide="projects/verification-platform/docs/how-to/repository-cli.md#bind-the-lean-theorem-to-its-intended-statement",
        setup=f"Install Lean with mise install {TOOLCHAIN}",
        scope="The axiom-free theorems cover a standalone model. The Rust implementation needs a source proof.",
        file="verification/Removal.lean",
        mutation=r"s/\.deleted => false/.deleted => true/",
        failure="Allowing a deleted schedule to resume makes removalPreventsResume false.",
    ),
    "tlc": Starter(
        check="journal",
        guide="tlaworkspace/README.md",
        setup="Start local Docker. The first check downloads the pinned Java image and TLC jar if needed.",
        scope="One delayed command and at most two retries against an empty journal. Other writers are excluded.",
        file="verification/tlc/Guarded.cfg",
        mutation="s/RefreshGuard = FALSE/RefreshGuard = TRUE/",
        failure="Refreshing the guard lets a retry append twice and violates AtMostOnce.",
    ),
    "hydro": Starter(
        check="scheduler-interleavings",
        guide="docs/how-to/verify-scheduler-with-hydro.md",
        setup=(
            "Run locally outside CI. Install Rust with mise -C projects/hydro-verification install rust. "
            "The first build needs access to GitHub and the Cargo registry."
        ),
        scope="Six client orderings with serialized decisions and folds. Storage and worker failures are excluded.",
        file="verification/hydro/tests/removal.rs",
        mutation="s/Transition::Production/Transition::RestoreOnRejectedResume/",
        failure="Restoring a deleted schedule on a rejected resume breaks removal_stays_terminal in five orderings.",
    ),
}


def instructions(example: str) -> dict:
    starter = STARTERS[example]
    command = ["trogon", "verify", "check", "--only", starter.check]
    run = '"$TROGON" ' + " ".join(command[1:])
    return {
        "stage": "instructions",
        "example": example,
        "guide": starter.guide,
        "setup": (
            "Start at the root of a trusted TrogonAI checkout with Git configured and mise installed. "
            "Run mise install python. " + starter.setup
        ),
        "command": command,
        "scope": starter.scope,
        "failure": starter.failure,
        "reproducer": f"""(
  set -eu
  TROGON="$PWD/projects/verification-platform/bin/trogon"
  work=$(mktemp -d "${{TMPDIR:-/tmp}}/trogon-starter.XXXXXXXX")
  cd "$work"
  pwd
  git init --quiet
  "$TROGON" verify init --project sample --example {example}
  git add -- .config/trogon/verify.json verification
  git commit --quiet -s -m "test: exercise the {example} starter"
  {run}
  file={starter.file}
  sed '{starter.mutation}' "$file" > changed
  mv changed "$file"
  git commit --quiet -s -m "test: introduce the deliberate regression" -- "$file"
  {run}
)""",
    }


def show(result: dict):
    print("Focused check", " ".join(result["command"]))
    print("Owner guide", result["guide"])
    print(result["setup"])
    print("The temporary repository should pass once, then fail after the edit.")
    print(result["failure"])
    print()
    print(result["reproducer"])
