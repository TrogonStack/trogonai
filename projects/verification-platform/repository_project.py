"""Commit-bound verification inputs and private per-worktree state."""

import fcntl
import hashlib
import json
import os
import re
import subprocess
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path
from tempfile import NamedTemporaryFile, TemporaryDirectory
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from repository_dependencies import Graph

HERE = Path(__file__).resolve().parent
TOOL = HERE.parents[1]
CONFIG = Path(".config/trogon/verify.json")
GITHUB_WORKFLOW = Path(".github/workflows/trogon-verify.yml")
PROJECT = re.compile(r"[a-z][a-z0-9-]{0,43}")
HEX = re.compile(r"[0-9a-f]{64}")
COMMIT = re.compile(r"[0-9a-f]{40}")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "Duplicate JSON field")
    return result


def read(path, limit=2 << 20):
    require(
        path.is_file() and not path.is_symlink() and path.stat().st_size <= limit,
        f"Missing or invalid {path.name}",
    )
    return path.read_bytes()


def save(path, data):
    with NamedTemporaryFile(dir=path.parent, delete=False) as output:
        output.write(data)
        output.flush()
        os.fsync(output.fileno())
    os.replace(output.name, path)


def private(folder):
    folder.mkdir(mode=0o700, exist_ok=True)
    require(
        folder.is_dir()
        and not folder.is_symlink()
        and folder.stat().st_uid == os.getuid()
        and not folder.stat().st_mode & 0o077,
        "Expected private verification storage",
    )
    return folder


@contextmanager
def lock(path):
    with path.open("a") as file:
        try:
            fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise ValueError("Another verification command is running in this checkout") from None
        yield


def git(cwd, *args):
    command = ["git", "--no-replace-objects", "-c", "core.fsmonitor=false", *args]
    result = subprocess.run(command, cwd=cwd, capture_output=True, check=False, timeout=60)
    require(result.returncode == 0, "Expected a local Git checkout with a committed revision")
    return result.stdout


def locate(path):
    root = Path(git(path, "rev-parse", "--show-toplevel").decode().rstrip("\n")).resolve()
    state = Path(git(root, "rev-parse", "--absolute-git-dir").decode().rstrip("\n")) / "trogon-verification"
    return root, state


def validate_project(project):
    require(
        isinstance(project, str)
        and PROJECT.fullmatch(project)
        and not project.startswith("rehearsal-")
        and project not in ("rehearsal", "signed-test"),
        "Choose a lowercase project slug starting with a letter, up to 44 characters",
    )


def _github_template() -> tuple[str, bytes]:
    revision = git(TOOL, "rev-parse", "HEAD").decode().strip()
    require(COMMIT.fullmatch(revision), "Expected a pinned TrogonAI commit")
    path = (HERE / "examples/repository/verify.yml").relative_to(TOOL)
    template = git(TOOL, "show", f"{revision}:{path}")
    require(template.count(b"__TROGON_REVISION__") == 1, "Expected a single TrogonAI workflow pin")
    return revision, template.replace(b"__TROGON_REVISION__", revision.encode())


def initialize(root, project, profile, example, github=False, *, requirements=False):
    validate_project(project)
    config = root / CONFIG
    require(not config.exists(), "This checkout already has a verification configuration")
    if example is True:
        example = "lean"
    examples = [example] if isinstance(example, str) else example or []
    require(not examples or profile == "checks", "The example is for the checks profile")
    require(len(set(examples)) == len(examples), "Duplicate example. Select each method once")
    require(
        not requirements or profile == "checks" and "lean" in examples,
        "Requirements starter needs the checks profile and a Lean example",
    )
    inputs = {"version": 1, "project": project, "profile": profile}
    if profile == "checks":
        inputs["checks"] = []
        next_step = (
            "Commit your inputs" if example else "Define and commit your checks"
        ) + ", then run trogon verify check"
    else:
        require(root == TOOL, "Initialize the Scheduler from its own trusted TrogonAI checkout")
        next_step = "Commit the configuration, prepare the signed Scheduler tools and submit with --trust"
    files = {}
    if github:
        require("hydro" not in examples, "Hydro is local only. Omit --github")
        require(profile == "checks", "GitHub Actions supports the checks profile")
        _, files[root / GITHUB_WORKFLOW] = _github_template()
    if examples:
        import repository_hydro
        import repository_starter

        starters = {
            "lean": repository_starter.lean,
            "tlc": repository_starter.tlc,
            "hydro": repository_hydro.starter,
        }
        for method in examples:
            require(method in starters, "Unknown verification example")
            sample, model = starters[method]()
            inputs["checks"].append(sample)
            for path, data in model.items():
                require(root / path not in files, "Conflicting verification examples")
                files[root / path] = data
    if requirements:
        spec = next(check for check in inputs["checks"] if check["method"] == "lean")
        manifest = repository_starter.requirements(spec)
        files[root / CONFIG.with_name("requirements.json")] = (json.dumps(manifest, indent=2) + "\n").encode()
        next_step = (
            "Commit your inputs, then run trogon verify requirements, "
            "trogon verify plan and trogon verify check"
        )
    files[config] = (json.dumps(inputs, indent=2) + "\n").encode()
    for path in files:
        require(
            path.resolve() == path
            and not path.exists()
            and all(not p.exists() or p.is_dir() for p in path.parents if p.is_relative_to(root)),
            "Refusing to replace an existing or linked input",
        )
    for path, data in files.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as output:
            output.write(data)
    return {
        "stage": "initialized",
        "project": project,
        "files": [str(p.relative_to(root)) for p in files],
        "next": next_step,
    }


@dataclass(frozen=True)
class Project:
    root: Path
    state: Path
    commit: str
    tree: str
    config: str
    name: str
    profile: str
    checks: list
    graph: "Graph"

    @property
    def project(self):
        return self.name if self.profile == "scheduler" else f"{self.name}-{self.commit}"

    @property
    def session(self):
        return self.state / self.commit

    @classmethod
    def load(cls, root, state, *, allow_empty_checks=False):
        head = git(root, "rev-parse", "HEAD").decode().strip()
        require(COMMIT.fullmatch(head), "Expected a SHA-1 Git commit")
        path = root / CONFIG
        require(path.is_file() and path.resolve() == path, "Run trogon verify init in this repository first")
        raw = read(path, 128 << 10)
        require(git(root, "show", f"{head}:{CONFIG}") == raw, "Commit the verification configuration first")
        repo = cls.from_config(root, state, head, raw, allow_empty_checks=allow_empty_checks)
        from repository_requirements import enforce_bindings

        enforce_bindings(repo)
        return repo

    @classmethod
    def from_config(cls, root, state, head, raw, *, allow_empty_checks=False):
        require(len(raw) <= 128 << 10, "Invalid verification configuration size")
        inputs = json.loads(raw, object_pairs_hook=unique)
        require(
            isinstance(inputs, dict) and type(inputs.get("version")) is int and inputs["version"] == 1,
            "Expected verification configuration version 1",
        )
        profile = inputs.get("profile")
        require(profile in ("checks", "scheduler"), "Expected checks or scheduler profile")
        expected = {"version", "project", "profile"}
        if profile == "checks":
            expected.add("checks")
            if "dependencies" in inputs:
                expected.add("dependencies")
        require(inputs.keys() == expected, "Invalid verification configuration fields")
        validate_project(inputs["project"])
        if profile == "scheduler":
            require(root == TOOL, "Run the Scheduler profile from its own trusted TrogonAI checkout")
        else:
            import repository_checks

            require(
                isinstance(inputs["checks"], list)
                and (0 if allow_empty_checks else 1) <= len(inputs["checks"]) <= 32,
                "Define 1 to 32 checks in the repository configuration",
            )
            if inputs["checks"]:
                repository_checks.validate(inputs["checks"])
        from repository_dependencies import Graph

        checks = inputs.get("checks", [])
        graph = Graph(checks, inputs.get("dependencies", {}))
        tree = git(root, "rev-parse", head + "^{tree}").decode().strip()
        return cls(root, state, head, tree, digest(raw), inputs["project"], profile, checks, graph)

    def clean(self):
        require(
            git(self.root, "rev-parse", "HEAD").decode().strip() == self.commit
            and not git(self.root, "status", "--porcelain=v1", "--untracked-files=normal"),
            "Commit or set aside changes before verifying the exact Git revision",
        )

        if self.profile == "scheduler":
            entries = git(self.root, "ls-files", "-v", "-z").split(b"\0")
            require(
                all(entry.startswith(b"H ") for entry in entries if entry),
                "Use a complete Scheduler checkout without hidden tracked changes",
            )

    def snapshot(self, dest):
        # Read the original blobs without checkout filters, local edits or archive substitutions.
        entries = git(self.root, "ls-tree", "-rz", self.commit)
        with subprocess.Popen(
            ["git", "--no-replace-objects", "cat-file", "--batch"],
            cwd=self.root,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        ) as proc:
            try:
                for entry in entries.split(b"\0")[:-1]:
                    header, raw = entry.split(b"\t", 1)
                    mode, kind, oid = header.split()
                    if mode not in (b"100644", b"100755"):
                        continue
                    path = Path(os.fsdecode(raw))
                    require(
                        kind == b"blob"
                        and not path.is_absolute()
                        and ".." not in path.parts
                        and ".git" not in (part.lower() for part in path.parts),
                        "Unsupported tracked path",
                    )
                    proc.stdin.write(oid + b"\n")
                    proc.stdin.flush()
                    actual, blob, length = proc.stdout.readline().split()
                    require((actual, blob) == (oid, kind), "Unexpected Git object")
                    target = dest / path
                    target.parent.mkdir(parents=True, exist_ok=True)
                    with target.open("xb") as output:
                        remaining = int(length)
                        while remaining:
                            chunk = proc.stdout.read(min(remaining, 1 << 20))
                            require(chunk, "Truncated Git object")
                            output.write(chunk)
                            remaining -= len(chunk)
                    require(proc.stdout.read(1) == b"\n", "Incomplete Git snapshot")
                    if mode == b"100755":
                        target.chmod(0o700)
            except BaseException:
                proc.kill()
                raise
            proc.stdin.close()
            require(proc.wait(timeout=15) == 0, "Git snapshot failed")

    def collect(self, directory):
        import repository_checks
        from repository_requirements import enforce_bindings

        self.clean()
        enforce_bindings(self)
        with TemporaryDirectory(dir=self.state) as temp:
            root = Path(temp)
            self.snapshot(root)
            ordered = [self.graph.checks[name] for name in self.graph.order]
            rows = repository_checks.run(root, ordered, private(directory / "evidence"))
            by_id = {row["id"]: row for row in rows}
            rows = [by_id[spec["id"]] for spec in self.checks]
        self.clean()
        report = {
            "schema": 1,
            "commit": self.commit,
            "tree": self.tree,
            "config": self.config,
            "checks": rows,
        }
        save(directory / "report.json", encode(report))
        return report

    def report(self):
        return self.evidence(self.session / "submission")[0]

    def evidence(self, folder):
        import repository_checks

        packets = {}
        raw = read(folder / "report.json")
        report = json.loads(raw, object_pairs_hook=unique)
        require(
            raw == encode(report)
            and isinstance(report, dict)
            and report.keys() == {"schema", "commit", "tree", "config", "checks"}
            and type(report["schema"]) is int
            and report["schema"] == 1
            and isinstance(report["checks"], list)
            and all(isinstance(row, dict) for row in report["checks"])
            and report["commit"] == self.commit
            and report["tree"] == self.tree
            and report["config"] == self.config
            and [row["id"] for row in report["checks"]] == [row["id"] for row in self.checks],
            "Report belongs to another revision",
        )
        for spec, row in zip(self.checks, report["checks"], strict=True):
            key = row["digest"]
            require(isinstance(key, str) and HEX.fullmatch(key), "Invalid evidence reference")
            evidence = read(folder / "evidence" / key)
            require(digest(evidence) == key, "Retained proof evidence changed")
            packet = json.loads(evidence, object_pairs_hook=unique)
            require(evidence == encode(packet), "Noncanonical proof evidence")
            repository_checks.validate_packet(spec, packet, row)
            packets[spec["id"]] = packet
        return report, packets


def github_workflow(repo: Project, *, check=False) -> dict:
    require(repo.profile == "checks", "GitHub Actions supports the checks profile")
    require(repo.checks, "Define at least one check before enabling GitHub Actions")
    require(all(spec["method"] != "hydro" for spec in repo.checks), "Hydro is local only")
    repo.clean()
    revision, expected = _github_template()
    path = repo.root / GITHUB_WORKFLOW
    for parent in (GITHUB_WORKFLOW.parent.parent, GITHUB_WORKFLOW.parent):
        folder = repo.root / parent
        entry = git(repo.root, "ls-tree", "-z", repo.commit, "--", str(parent))
        require(
            not folder.is_symlink()
            and (not folder.exists() or folder.is_dir())
            and (not entry or entry.startswith(b"040000 tree ")),
            "Use original GitHub workflow directories without links or submodules",
        )
    require(not path.is_symlink(), "Refusing to follow a linked workflow")
    entry = git(repo.root, "ls-tree", "-z", repo.commit, "--", str(GITHUB_WORKFLOW))
    if entry:
        require(
            entry.startswith(b"100644 blob ")
            and path.is_file()
            and path.stat().st_nlink == 1
            and read(path) == expected
            and git(repo.root, "show", f"{repo.commit}:{GITHUB_WORKFLOW}") == expected,
            "Workflow differs from the pinned template. Review the committed workflow and tool revision",
        )
        repo.clean()
        files = []
        advice = "The committed workflow matches this TrogonAI revision"
    else:
        require(not check, f"Missing committed {GITHUB_WORKFLOW}")
        require(not path.exists(), "Refusing to replace an existing workflow")
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as output:
            output.write(expected)
        files = [str(GITHUB_WORKFLOW)]
        advice = "Review and commit the workflow, then run trogon verify github --check"
    return {
        "stage": "github",
        "project": repo.name,
        "commit": repo.commit,
        "revision": revision,
        "files": files,
        "next": advice,
    }
