"""Turn a ``bench.py`` run directory into results that can be committed.

A run directory holds Harbor's full trial output: trajectories, logs and each
trial's config, which carries the capture proxy's address and session key.
Only a fixed set of fields leaves it, one row per trial, and every row must
pass three independent checks before anything is written:

1. Each field holds what it should and nothing else: a harness ``bench.py``
   knows, a task in this suite, a count, a timestamp.
2. No line looks like it carries an address, URL, email, local path, key or
   other random token, before or after undoing escapes and encodings.
3. No line contains a secret this run actually used: every value the run's
   JSON files hold under a key, URL, host, path or auth setting, every
   address and URL any of its text files mention, the machine's user, home
   and host names, and any private terms supplied through
   ``EXPORT_FORBIDDEN`` (comma or newline separated) or ``--forbid-file``,
   so those terms never live in the repository.

A failure names the trial, the field and the rule, never the value, and any
unexpected error is a refusal too. Nothing is written unless every row
passes, and an existing export is only replaced with ``--replace``. When
``<dest>/run.json`` exists, ``export`` checks it against the run's own
secrets too, so export again after writing it.

Usage::

    python realrepo/export.py export runs/<name> realrepo/results/<name>
    python realrepo/export.py export runs/<name> terminal-bench/results/<name> \\
        --suite terminal-bench/terminal-bench@5
    python realrepo/export.py check realrepo/results terminal-bench/results

``--suite`` names the suite the run used, as ``bench.py --suite`` does; the
default is the real-repo suite. A task must be one of that suite's tasks. For a
registry suite the tasks come from its downloaded manifest (see ``suites.py``),
and ``check`` reads the suite from each ``run.json``'s ``dataset`` block.

``check`` reruns checks 1 and 2 on committed results, plus check 3 for the
machine and the private terms supplied, and checks every key and string in
each ``run.json``. Run it before pushing.

Token counts are ``null`` when Harbor recorded none, as for a trial the
agent timeout killed: unknown, not zero.
"""

from __future__ import annotations

import argparse
import base64
import getpass
import importlib.util
import ipaddress
import json
import math
import os
import re
import socket
import subprocess
import sys
import tempfile
import unicodedata
from collections import Counter
from collections.abc import Callable, Iterable, Iterator
from functools import cache
from pathlib import Path
from typing import Any
from urllib.parse import unquote, urlsplit

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import suites


class Leak(ValueError):
    """A row or file failed a check. The message never holds the offending value."""


# --- check 1: what each field may hold --------------------------------------

HARNESSES = frozenset(
    {"trogonai-agent", "trogonai-agent-scripts", "opencode", "pi", "oracle", "nop"}
)
EXCEPTION = re.compile(
    r"(?:[A-Z][A-Za-z]{0,60})?(?:Error|Exception|Timeout|Cancelled|Interrupt)"
)
VERSION = re.compile(r"[0-9]{1,4}\.[0-9]{1,4}\.[0-9]{1,4}")
TIMESTAMP = re.compile(
    r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,6})?Z"
)
MAX_COUNT = 10**12


@cache
def tasks() -> frozenset[str]:
    """Every task this suite has, including the ones it now leaves out."""
    spec = importlib.util.spec_from_file_location("_generate", HERE / "generate.py")
    if spec is None or spec.loader is None:
        raise Leak("cannot load the suite's task list")
    generate = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(generate)
    current = {p.name for p in (HERE / "tasks").iterdir() if p.is_dir()}
    return frozenset(current | set(generate.EXCLUDED))


def _text(pattern: re.Pattern[str], limit: int) -> Callable[[Any], bool]:
    return lambda v: (
        type(v) is str and len(v) <= limit and pattern.fullmatch(v) is not None
    )


def _count(nullable: bool) -> Callable[[Any], bool]:
    return lambda v: (
        (v is None and nullable) or (type(v) is int and 0 <= v <= MAX_COUNT)
    )


def _optional(check: Callable[[Any], bool]) -> Callable[[Any], bool]:
    return lambda v: v is None or check(v)


def _reward(v: Any) -> bool:
    return v is None or (type(v) in (int, float) and math.isfinite(v) and 0 <= v <= 1)


# Output field -> what it may hold. The order is the order rows are written.
SCHEMA: dict[str, Callable[[Any], bool]] = {
    "harness": lambda v: type(v) is str and v in HARNESSES,
    # Which tasks are allowed depends on the suite; ``validate`` checks that.
    "task": lambda v: type(v) is str and suites.TASK_NAME.fullmatch(v) is not None,
    "attempt": lambda v: type(v) is int and 1 <= v <= 1000,
    "trial": lambda v: type(v) is str and len(v) <= 160,  # cross-checked below
    "reward": _reward,
    "ok": lambda v: type(v) is bool,
    "exception": _optional(_text(EXCEPTION, 80)),
    "turns": _count(nullable=True),
    "seconds": _count(nullable=False),
    "agent_version": _optional(_text(VERSION, 20)),
    "input_tokens": _count(nullable=True),
    "cache_tokens": _count(nullable=True),
    "output_tokens": _count(nullable=True),
    "started_at": _optional(_text(TIMESTAMP, 40)),
    "finished_at": _optional(_text(TIMESTAMP, 40)),
}
BENCH_FIELDS = ("harness", "task", "attempt", "trial", "reward", "ok")
BENCH_FIELDS += ("exception", "turns", "seconds")
TRIAL_SHAPE = re.compile(r"[a-z0-9-]{1,160}")


def trial_name(task: str, attempt: int) -> re.Pattern[str]:
    """``bench.py`` names a trial ``<task>-a<attempt>-<task>-<8 hex>``, where
    OpenEnv cuts the second task name to 28 characters."""
    t = re.escape(task)
    return re.compile(rf"{t}-a{attempt}-{re.escape(task[:28])}-[0-9a-f]{{8}}")


def _safe(trial: Any) -> str:
    """A trial name fit for an error message, or a placeholder."""
    if isinstance(trial, str) and TRIAL_SHAPE.fullmatch(trial):
        return trial
    return "<unnamed trial>"


def validate(row: Any, known: Iterable[str] | None = None) -> None:
    """Check 1: exactly the schema's fields, each holding what it should.
    ``known`` is the suite's task names; the real-repo suite when omitted."""
    if not isinstance(row, dict):
        raise Leak("a row is not an object")
    trial = _safe(row.get("trial"))
    if list(row) != list(SCHEMA):
        raise Leak(f"{trial}: fields are not exactly {list(SCHEMA)}")
    for field, check in SCHEMA.items():
        if not check(row[field]):
            raise Leak(f"{trial}: field {field!r} fails its pattern")
    if row["task"] not in (tasks() if known is None else known):
        raise Leak(f"{trial}: field 'task' is not a task of this suite")
    if not trial_name(row["task"], row["attempt"]).fullmatch(row["trial"]):
        raise Leak(f"{trial}: field 'trial' does not match its task")


# --- check 2: what no text may look like -------------------------------------

PATTERNS = {
    "IPv4 address": r"(?<![\d.])\d{1,3}(?:\.\d{1,3}){3}(?!\.?\d)",
    "hex address": r"\b0x[0-9a-f]{8}\b",
    "URL or secret reference": r"[a-z][a-z0-9+.-]{0,30}://",
    "user at host": r"[\w.+-]{1,64}@[A-Za-z][\w-]{1,62}",
    "local path": (
        r"(?<![\w.:/-])/[\w.-]{1,64}/|~[\w-]{0,32}/|\b[A-Za-z]:[\\/]|\\\\[\w.-]+\\"
        r"|(?<![\w.:/-])/(?:srv|opt|home|users|volumes|mnt|media|var|tmp|etc"
        r"|root|private|data|nix|workspace|run)\b"
    ),
    "private host name": r"\b[\w-]{1,63}\.(?:local|lan|internal|intranet|home|corp|localdomain|arpa|ts\.net)\b",
    "host name": (
        r"\b(?:[a-z0-9-]{1,63}\.){1,8}(?:com|net|org|edu|gov|mil|int|io|ai|dev"
        r"|app|cloud|co|me|xyz|tech|site|online|info|biz|us|uk|de|fr|jp|cn|ru|nl"
        r"|eu|ca|au|br|example|test|invalid|onion|lab|zone|network|systems)\b"
        r"|\b(?:[a-z0-9-]{1,63}\.){2,8}(?!(?:json|jsonl|py|toml|ya?ml|md|txt|log"
        r"|rs|ts|js|sh|csv)\b)[a-z]{2,24}\b"
    ),
    "key": (
        r"\b(?:sk|pk|rk|api|key|token|secret|pass|ghp|gho|ghu|ghs|github_pat|glpat"
        r"|xox[abpr])[-_](?=[A-Za-z0-9_-]{0,200}[0-9])[A-Za-z0-9_-]{8,}"
    ),
    "authorization header": r"\bbearer\s+\S{6,}|\bbasic\s+(?=[A-Za-z0-9+/]{0,200}[0-9=])[A-Za-z0-9+/]{6,}",
    "cloud key": r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b|\bAIza[0-9A-Za-z_-]{30,}",
    "JSON web token": r"\beyJ[\w-]{8,}\.[\w-]{8,}",
    "PEM block": r"-----BEGIN [A-Z ]{1,40}-----",
    "UUID": r"\b[0-9a-f]{8}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{12}\b",
    "port number": r"(?<![\d:]):\d{2,5}(?![\d:])",
}
RULES = {name: re.compile(p, re.IGNORECASE) for name, p in PATTERNS.items()}
WORD = re.compile(r"[\w+/=.-]{8,512}")
IPV6_CANDIDATE = re.compile(r"[0-9a-f]{0,4}(?::[0-9a-f]{0,4}){2,7}", re.IGNORECASE)
MAX_TEXT = 64 * 1024


def _entropy(text: str) -> float:
    n = len(text)
    return -sum(c / n * math.log2(c / n) for c in Counter(text).values())


def _random(word: str) -> bool:
    """Whether ``word`` looks generated rather than named."""
    pieces = re.split(r"[-._/:=+]", word)
    transitions = len(re.findall(r"[A-Za-z](?=[0-9])|[0-9](?=[A-Za-z])", word))
    return (
        transitions >= 10
        or any(
            len(p) >= 10 and re.search(r"[0-9]", p) and re.search(r"[A-Za-z]", p)
            for p in pieces
        )
        or any(len(p) >= 20 and _entropy(p) >= 4.0 for p in pieces)
    )


def normalize(text: str) -> str:
    """``text`` with percent-encoding undone, compatibility forms folded and
    invisible format characters removed."""
    for _ in range(3):
        text = unquote(text)
    text = unicodedata.normalize("NFKC", text)
    return "".join(c for c in text if unicodedata.category(c) != "Cf")


def findings(text: str) -> list[str]:
    """Check 2: the names of the rules ``text`` breaks, raw or normalized."""
    if len(text) > MAX_TEXT:
        return ["text too long to check"]
    found: list[str] = []
    for variant in dict.fromkeys((text, normalize(text))):
        found += [name for name, rule in RULES.items() if rule.search(variant)]
        if any(_random(w) for w in WORD.findall(variant)):
            found.append("random token")
        for candidate in IPV6_CANDIDATE.findall(variant):
            if not re.search(r"[0-9a-f]", candidate, re.IGNORECASE):
                continue
            try:
                ipaddress.IPv6Address(candidate)
            except ValueError:
                continue
            found.append("IPv6 address")
    return list(dict.fromkeys(found))


# --- check 3: secrets this run actually used ---------------------------------

# A key is sensitive when its letters contain one of these ...
SENSITIVE_PARTS = (
    "key", "token", "secret", "passw", "pwd", "auth", "cred", "cookie",
    "session", "url", "host", "endpoint", "header", "cert", "proxy", "path",
    "addr", "login", "jwt", "dsn", "webhook", "bearer", "server", "domain",
    "cwd", "mount", "volume", "kwargs", "username", "workdir", "homedir",
    "basedir", "socket", "env",
)  # fmt: skip
# ... or one of its words is one of these, too short to match inside words.
SENSITIVE_WORDS = frozenset(
    {"ip", "port", "dir", "uri", "user", "pass", "source", "src", "dest"}
)
TEXT_SUFFIXES = {".json", ".jsonl", ".log", ".txt", ".toml", ".yaml", ".yml"}
TEXT_SUFFIXES |= {".env", ".cfg", ".ini", ".sh", ".stderr", ".stdout", ".xml"}
MAX_FILE = 64 * 1024 * 1024
URL = re.compile(r"[a-z][a-z0-9+.-]{0,30}://[^\s\"'<>\\]{1,2048}", re.IGNORECASE)
IPV4 = re.compile(r"(?<![\d.])\d{1,3}(?:\.\d{1,3}){3}(?!\d)")
CAMEL = re.compile(r"[A-Z]?[a-z]+|[A-Z]+(?![a-z])|[0-9]+")
# Words that name no one: URL schemes, generic host labels, JSON literals.
COMMON = frozenset(
    {"http", "https", "tcp", "udp", "localhost", "local", "lan", "home", "com",
     "net", "org", "www", "true", "false", "null", "none", "results"}
)  # fmt: skip
MIN_TERM = 3
MIN_DIGITS = 4


def _words(key: str) -> list[str]:
    return [w.lower() for w in CAMEL.findall(key)]


def sensitive_key(key: str) -> bool:
    """Whether a value under ``key`` may be a secret, address or local path."""
    letters = re.sub(r"[^a-z0-9]", "", key.lower())
    return bool(letters) and (
        any(part in letters for part in SENSITIVE_PARTS)
        or not SENSITIVE_WORDS.isdisjoint(_words(key))
    )


# Under these, key names are values too, as in an environment or header map.
NAMED_PARTS = ("env", "header", "cookie", "secret", "cred")
# Under these, numbers are values too, as in a port.
NUMBERED = frozenset(
    {"port", "ports", "ip", "ips", "addr", "address", "addresses", "host", "hosts"}
    | {"listen", "pin"}
)


def _sensitive(value: Any, inside: str | None = None) -> Iterator[str]:
    """Strings held under a sensitive key at any depth, the keys of maps that
    name secrets, and numbers held under an address or port key."""
    if isinstance(value, dict):
        named = inside is not None and any(p in inside.lower() for p in NAMED_PARTS)
        for k, v in value.items():
            if named:
                yield str(k)
            key = str(k)
            held = sensitive_key(key) or not NUMBERED.isdisjoint(_words(key))
            yield from _sensitive(v, key if held else inside)
    elif isinstance(value, list):
        for v in value:
            yield from _sensitive(v, inside)
    elif inside is None:
        return
    elif type(value) is str:
        yield value
    elif type(value) in (int, float) and not NUMBERED.isdisjoint(_words(inside)):
        yield str(value)
        if type(value) is float and value.is_integer():
            yield str(int(value))


def _strings(value: Any) -> Iterator[str]:
    """Every key and string in a JSON document."""
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for k, v in value.items():
            yield str(k)
            yield from _strings(v)
    elif isinstance(value, list):
        for v in value:
            yield from _strings(v)


def expand(term: str) -> Iterator[str]:
    """A term, its decoded form, and the hosts, credentials, path segments
    and query values inside it."""
    for form in dict.fromkeys((term, normalize(term))):
        yield form
        if "://" in form:
            try:
                parts = urlsplit(form)
                host = parts.hostname
                pieces = (parts.netloc, host, parts.username, parts.password)
                yield from filter(None, (*pieces, parts.path, parts.query))
            except ValueError:
                pass
        yield from re.split(r"[\s:/@?&=#;,\\]+", form)


def _addresses(text: str) -> Iterator[str]:
    for candidate in IPV4.findall(text):
        try:
            address = ipaddress.ip_address(candidate)
        except ValueError:
            continue
        if not address.is_loopback and not address.is_unspecified:
            yield str(address)


def run_terms(run: Path) -> set[str]:
    """Every sensitive value, URL and address in the run's text files."""
    terms: set[str] = set(expand(str(run)))
    for path in sorted(run.rglob("*")):
        if path.is_symlink() or not path.is_file():
            continue
        if path.suffix.lower() not in TEXT_SUFFIXES:
            continue
        if path.stat().st_size > MAX_FILE:
            raise Leak(f"{path.name} is too large to scan for secrets")
        text = path.read_text(errors="replace")
        for url in URL.findall(text):
            terms.update(expand(url))
        terms.update(_addresses(text))
        if path.suffix.lower() == ".json":
            try:
                document = json.loads(text)
            except ValueError:
                continue  # its URLs and addresses are already in
            for value in _sensitive(document):
                terms.update(expand(value))
            if path.name == "config.json":
                # A host can hide under any key in a config: name, image, node.
                for value in _strings(document):
                    terms.update(expand(value))
    return terms


def machine_terms() -> set[str]:
    """This machine's user, home and host names, and their parts."""
    terms = {str(Path.home()), Path.home().name, getpass.getuser()}
    for name in {socket.gethostname().lower(), socket.getfqdn().lower()}:
        terms.add(name)
        for label in name.split("."):
            pieces = label.split("-")
            terms |= {label, label.replace("-", ""), *pieces}
            terms |= {"-".join(pieces[:i]) for i in range(2, len(pieces))}
    return terms


def private_terms(forbid_file: Path | None) -> set[str]:
    """Terms from ``EXPORT_FORBIDDEN`` and ``--forbid-file``, kept out of the repo."""
    raw = os.environ.get("EXPORT_FORBIDDEN", "")
    if forbid_file is not None:
        raw += "\n" + forbid_file.read_text(encoding="utf-8-sig")
    raw = raw.replace("\ufeff", "")
    return {t.strip() for t in re.split(r"[,\n]", raw) if t.strip()}


@cache
def _public() -> str:
    """Names the schema itself publishes; a term inside one is no secret."""
    return "\n".join([*HARNESSES, *tasks(), *SCHEMA]).lower()


def _suite_public(names: Iterable[str]) -> list[str]:
    """A suite's task names are public too: its manifest lists them."""
    return sorted(names)


@cache
def published() -> tuple[str, frozenset[str]]:
    """The text of this experiment's tracked files, results and tests aside,
    and its words. A run term already in it, like a directory name or the model,
    is published already and no secret."""
    listed = _git("ls-files", "-z", "--full-name", "--", str(HERE.parent))
    if listed.returncode != 0:
        return "", frozenset()
    root = _git("rev-parse", "--show-toplevel").stdout.strip()
    texts = []
    for name in filter(None, listed.stdout.split("\0")):
        path = Path(root, name)
        # Results are what is being checked, and tests hold fake secrets.
        skipped = (
            HERE / "results",
            HERE.parent / "terminal-bench" / "results",
            HERE.parent / "tests",
        )
        if any(path.is_relative_to(d) for d in skipped) or not path.is_file():
            continue
        if path.stat().st_size <= 1024 * 1024:
            texts.append(path.read_text(errors="replace").lower())
    text = "\n".join(texts)
    return text, frozenset(re.findall(r"[a-z0-9]+", text))


def fold(text: str) -> str:
    """``text`` normalized, lowercased and stripped to letters and digits, so
    ``Alpha-Corp``, ``alpha corp`` and ``a.l.p.h.a`` read alike."""
    return re.sub(r"[^a-z0-9]", "", normalize(text).lower())


@cache
def _published_folded() -> str:
    return fold(published()[0])


class Taint:
    """Check 3: finds any of a set of terms in text, raw or normalized.

    A term of six or more letters and digits matches anywhere once both sides
    drop everything else. A shorter one counts only as a whole word, and a
    number only as a whole number, so ``api`` does not match ``rapid``. An
    address also matches with any separators and as one number or hex word.
    ``terms`` come from the run and skip what this experiment already
    publishes; ``strict`` terms, the machine's names, never do. ``private``
    terms, the ones a person supplied, are never dropped for any reason: not
    for being short, common or already public. Text is also read after
    undoing base64 and hex, so an encoded term still reads as itself."""

    def __init__(
        self,
        terms: Iterable[str] = (),
        public: Iterable[str] = (),
        strict: Iterable[str] = (),
        private: Iterable[str] = (),
    ) -> None:
        known = "\n".join([_public(), *public]).lower()
        known_numbers = set(re.findall(r"[0-9]+", known))
        known_folded = fold(known)
        known_words = set(re.findall(r"[a-z0-9]+", known))
        _text, words = published() if terms else ("", frozenset())
        folded_text = _published_folded() if terms else ""
        self.folded: set[str] = set()
        self.words: set[str] = set()
        self.numbers: set[str] = set()
        self.patterns: list[re.Pattern[str]] = []
        self.encoded: set[str] = set()
        for raw in private:
            self._always(normalize(raw).strip().lower())
        given = [*((t, True) for t in terms), *((t, False) for t in strict)]
        for raw, loose in given:
            term = normalize(raw).strip().lower()
            if IPV4.fullmatch(term):
                self._address(term)
            folded = re.sub(r"[^a-z0-9]", "", term)
            if len(term) < MIN_TERM or term in COMMON or folded in COMMON:
                continue
            if term.isdigit():
                public_number = term in known_numbers or (loose and term in words)
                if len(term) >= MIN_DIGITS and not public_number:
                    self.numbers.add(term)
            elif len(folded) >= 6:
                if folded in known_folded or (loose and folded in folded_text):
                    continue
                self.folded.add(folded)
            elif term in known_words or (loose and (term in words or folded in words)):
                continue
            elif term.isalnum():
                self.words.add(term)
            elif folded:
                self.patterns.append(_separated(term))
            else:
                # With no letter or digit there are no parts to separate, and
                # a pattern of none would match every text.
                self.patterns.append(re.compile(re.escape(term)))

    def _always(self, term: str) -> None:
        """Screen ``term`` whatever it is; a term with no letters or digits
        cannot be screened, so it is refused rather than dropped."""
        folded = re.sub(r"[^a-z0-9]", "", term)
        if not folded:
            raise Leak("a private term has no letters or digits to screen for")
        if IPV4.fullmatch(term):
            self._address(term)
        if term.isdigit():
            self.numbers.add(term)
        elif len(folded) >= 6:
            self.folded.add(folded)
        elif term.isalnum():
            self.words.add(term)
        else:
            self.words.add(folded)
            self.patterns.append(_separated(term))
        # Decoding only reads runs of eight or more characters, so a short
        # term's base64 or hex would slip by; match those spellings whole.
        for spelling in {term, folded}:
            for cased in {spelling, spelling.upper(), spelling.capitalize()}:
                raw = cased.encode()
                self.words.add(raw.hex())
                for encode in (base64.b64encode, base64.urlsafe_b64encode):
                    self.encoded.add(encode(raw).decode().rstrip("="))

    def _address(self, address: str) -> None:
        octets = address.split(".")
        value = int(ipaddress.IPv4Address(address))
        self.numbers.add(str(value))
        self.folded.add(f"{value:08x}")
        spaced = r"[^0-9]{1,3}".join(octets)
        self.patterns.append(re.compile(rf"(?<![0-9]){spaced}(?![0-9])"))

    def __bool__(self) -> bool:
        return bool(
            self.folded or self.words or self.numbers or self.patterns or self.encoded
        )

    def found(self, text: str) -> bool:
        return any(self._found(v) for v in (text, *_decoded(text)))

    def _found(self, text: str) -> bool:
        if self.folded:
            folded = fold(text)
            if any(term in folded for term in self.folded):
                return True
        for variant in dict.fromkeys((text, normalize(text))):
            tokens = re.findall(r"[A-Za-z0-9+/_-]+", variant)
            if not self.encoded.isdisjoint(tokens):
                return True
            lower = variant.lower()
            words = set(re.findall(r"[a-z0-9]+", lower)) | set(_words(variant))
            if (
                not self.words.isdisjoint(words)
                or not self.numbers.isdisjoint(re.findall(r"[0-9]+", lower))
                or any(m.search(lower) for m in self.patterns)
            ):
                return True
        return False

    def inside(self, word: str) -> bool:
        """Whether a short term hides anywhere inside ``word``."""
        lower = word.lower()
        return any(term in lower for term in self.words)


def _separated(term: str) -> re.Pattern[str]:
    """``term`` as a whole word whose separators may change: ``a-b`` also
    matches ``a b``, ``a_b`` and ``ab``, but not inside ``xa-by``."""
    parts = [re.escape(part) for part in re.findall(r"[a-z0-9]+", term)]
    joined = r"[^a-z0-9]{0,3}".join(parts)
    return re.compile(rf"(?<![a-z0-9]){joined}(?![a-z0-9])")


ENCODED = re.compile(r"[A-Za-z0-9+/_-]{8,}={0,2}")


def _readable(raw: bytes) -> str | None:
    """``raw`` as text when nearly all of it is printable, else ``None``."""
    text = raw.decode("utf-8", errors="replace")
    printable = sum(c.isprintable() and c != "\ufffd" for c in text)
    return text if text and printable >= 0.9 * len(text) else None


def _decoded(text: str) -> Iterator[str]:
    """What base64 or hex runs in ``text`` spell, when they spell text."""
    for token in dict.fromkeys(ENCODED.findall(normalize(text))):
        bare = token.rstrip("=")
        candidates = []
        if re.fullmatch(r"[0-9a-fA-F]+", bare) and len(bare) % 2 == 0:
            candidates.append(bytes.fromhex(bare))
        padded = bare + "=" * (-len(bare) % 4)
        for alphabet in (b"+/", b"-_"):
            try:
                candidates.append(base64.b64decode(padded, altchars=alphabet))
            except ValueError:
                pass
        for raw in candidates:
            if (readable := _readable(raw)) is not None:
                yield readable


# --- reading a run ------------------------------------------------------------


def _reject_constant(name: str) -> Any:
    raise Leak("non-finite number in input")


def _unique(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    keys = [k for k, _ in pairs]
    if len(set(keys)) != len(keys):
        raise Leak("duplicate key in JSON input")
    return dict(pairs)


def _load(text: str) -> Any:
    try:
        return json.loads(
            text, parse_constant=_reject_constant, object_pairs_hook=_unique
        )
    except json.JSONDecodeError as error:
        raise Leak(f"malformed JSON at line {error.lineno}") from None


def _child(root: Path, *parts: str) -> Path:
    """``root / parts``, refusing anything that escapes ``root``."""
    path = root.joinpath(*parts).resolve()
    if not path.is_relative_to(root.resolve()):
        raise Leak("a trial path escapes the run directory")
    return path


def _bench_rows(run: Path) -> list[tuple[int, dict[str, Any]]]:
    rows = []
    lines = (run / "results.jsonl").read_text().splitlines()
    for number, line in enumerate(lines, 1):
        if not line.strip():
            continue
        row = _load(line)
        if not isinstance(row, dict) or not set(BENCH_FIELDS) <= set(row):
            raise Leak(f"results.jsonl line {number} is not a bench.py row")
        rows.append((number, row))
    if not rows:
        raise Leak("results.jsonl has no rows")
    return rows


def usage(result: dict[str, Any]) -> dict[str, Any]:
    """Token counts from a Harbor ``result.json``, ``None`` where it has none."""
    agent = result.get("agent_result") or {}
    return {
        "input_tokens": agent.get("n_input_tokens"),
        "cache_tokens": agent.get("n_cache_tokens"),
        "output_tokens": agent.get("n_output_tokens"),
    }


def row(bench: dict[str, Any], result: dict[str, Any]) -> dict[str, Any]:
    info = result.get("agent_info") or {}
    out = {field: bench[field] for field in BENCH_FIELDS}
    out["agent_version"] = info.get("version")
    out.update(usage(result))
    out["started_at"] = result.get("started_at")
    out["finished_at"] = result.get("finished_at")
    return {field: out[field] for field in SCHEMA}


def _agrees(bench: dict[str, Any], result: dict[str, Any], where: str) -> None:
    """The trial's own result must describe the bench row that points at it,
    reward included, so a null reward cannot hide a solved trial."""
    if result.get("trial_name") != bench["trial"]:
        raise Leak(f"{where}: result.json names a different trial")
    rewards = (result.get("verifier_result") or {}).get("rewards") or {}
    if rewards.get("reward") != bench["reward"]:
        raise Leak(f"{where}: result.json reward differs from results.jsonl")


def _distinct(rows: list[dict[str, Any]]) -> None:
    """One row per trial, and per harness, task and attempt."""
    trials = [r["trial"] for r in rows]
    keys = [(r["harness"], r["task"], r["attempt"]) for r in rows]
    if len(set(trials)) != len(trials):
        raise Leak("results.jsonl names one trial twice")
    if len(set(keys)) != len(keys):
        raise Leak("results.jsonl has two rows for one harness, task and attempt")


def export(
    run: Path, suite: suites.Suite | None = None
) -> tuple[list[dict[str, Any]], set[str]]:
    """Rows for a run, and the sensitive terms its files hold. ``suite`` is the
    suite the run used; the real-repo suite when omitted."""
    run = run.resolve()
    known = None if suite is None else suite.names
    rows = []
    for number, bench in _bench_rows(run):
        # Errors name the line, not the trial: a name is printed only once
        # it has passed its full pattern, after this loop.
        where = f"results.jsonl line {number}"
        harness, trial, task = bench["harness"], bench["trial"], bench["task"]
        attempt = bench["attempt"]
        if (
            harness not in HARNESSES
            or type(task) is not str
            or type(attempt) is not int
            or type(trial) is not str
            or not trial_name(task, attempt).fullmatch(trial)
        ):
            raise Leak(f"{where}: unknown harness or a trial name off its pattern")
        directory = run / harness / trial
        if directory.is_symlink() or not directory.is_dir():
            raise Leak(f"{where}: trial directory is missing or a symlink")
        _child(run, harness, trial)
        documents = {}
        for name in ("result.json", "config.json"):
            if (directory / name).is_symlink():
                raise Leak(f"{where}: {name} is a symlink, so its secrets are unknown")
            path = _child(directory, name)
            if not path.is_file():
                raise Leak(f"{where}: has no {name}, so its secrets are unknown")
            documents[name] = _load(path.read_text())
            if not isinstance(documents[name], dict):
                raise Leak(f"{where}: {name} is not an object")
        _agrees(bench, documents["result.json"], where)
        out = row(bench, documents["result.json"])
        validate(out, known)
        rows.append(out)
    _distinct(rows)
    return rows, run_terms(run)


def _row_public(rows: list[dict[str, Any]], names: Iterable[str] = ()) -> list[str]:
    """Row values whose pattern leaves no room for a secret: trial names and
    timestamps, and the suite's task names. Paths and logs in the run mention
    them, so they are no taint."""
    fields = ("trial", "started_at", "finished_at")
    public = [r[f] for r in rows if isinstance(r, dict) for f in fields if f in r]
    return [*public, *_suite_public(names)]


def encode(
    rows: list[dict[str, Any]],
    terms: Iterable[str] = (),
    strict: Iterable[str] = (),
    private: Iterable[str] = (),
    suite: suites.Suite | None = None,
) -> str:
    """One JSON line per row, after all three checks; raises on any failure."""
    known = None if suite is None else suite.names
    for r in rows:
        validate(r, known)
    taint = Taint(terms, _row_public(rows, known or ()), strict, private)
    lines = []
    for r in rows:
        line = json.dumps(r, ensure_ascii=True, allow_nan=False)
        # validate() proved the task is one of the suite's and the trial is
        # built from it, so a task name that spells like a random token
        # ("recreation2") is screened as a placeholder; private terms are
        # still screened on the original line below.
        stand_in = {
            **r,
            "task": "task",
            "trial": f"trial-a{r['attempt']}-trial-{r['trial'][-8:]}",
        }
        if broken := findings(json.dumps(stand_in, ensure_ascii=True)):
            raise Leak(f"{_safe(r['trial'])}: breaks {', '.join(broken)}")
        if taint.found(line) or taint.inside(r["exception"] or ""):
            raise Leak(f"{_safe(r['trial'])}: holds a value this run must not leak")
        lines.append(line + "\n")
    return "".join(lines)


def write(dest: Path, text: str, replace: bool) -> Path:
    """Write ``results.jsonl`` in ``dest`` atomically."""
    dest.mkdir(parents=True, exist_ok=True)
    target = dest / "results.jsonl"
    if target.is_symlink():
        raise Leak(f"{target.name} is a symlink")
    if target.exists() and not replace and target.read_text() != text:
        raise Leak(f"{target.name} already exists with other rows; pass --replace")
    fd, tmp = tempfile.mkstemp(dir=dest, prefix=".results-", suffix=".tmp")
    try:
        with os.fdopen(fd, "w") as f:
            f.write(text)
            f.flush()
            os.fsync(f.fileno())
        os.chmod(tmp, 0o644)
        if replace:
            os.replace(tmp, target)
        else:
            try:
                os.link(tmp, target)  # fails if another writer got there first
            except FileExistsError:
                if target.is_symlink() or target.read_text() != text:
                    raise Leak(
                        f"{target.name} already exists with other rows; pass --replace"
                    ) from None
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)
    return target


# --- run.json -----------------------------------------------------------------

RUN_FIELDS = {"question", "status", "commit", "model", "harnesses", "bench"}
MAX_SETTINGS = 16 * 1024
COMMIT = re.compile(r"[0-9a-f]{40}")


def _git(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-C", str(HERE), *args], capture_output=True, text=True, check=False
    )


def _known_commit(commit: str) -> bool | None:
    """``True`` when git has ``commit``, ``False`` when a full clone lacks it,
    ``None`` when a shallow clone cannot tell."""
    if _git("cat-file", "-e", f"{commit}^{{commit}}").returncode == 0:
        return True
    shallow = _git("rev-parse", "--is-shallow-repository")
    if shallow.returncode == 0 and shallow.stdout.strip() == "true":
        return None
    return False


def _hidden_text(commit: str) -> str | None:
    """The text a 40-hex "commit" spells, when it spells any. A real hash's
    20 bytes are random, so at most about half of them are printable; text
    smuggled in as hex is nearly all printable."""
    decoded = bytes.fromhex(commit).decode("latin-1")
    printable = sum(c.isascii() and c.isprintable() for c in decoded)
    return decoded if printable >= 16 else None


def _hex_spells_text(digest: str) -> bool:
    """Whether the 32 bytes of a ``sha256:`` digest read as text. A real
    digest's bytes are random, so about a third are printable."""
    decoded = bytes.fromhex(digest.removeprefix("sha256:")).decode("latin-1")
    return sum(c.isascii() and c.isprintable() for c in decoded) >= 24


def dataset_ref(settings: Any) -> str | None:
    """The registry reference a ``run.json`` names in its ``dataset`` block."""
    block = settings.get("dataset") if isinstance(settings, dict) else None
    if block is None:
        return None
    ref = block.get("ref") if isinstance(block, dict) else None
    if type(ref) is not str or not suites.is_registry(ref):
        raise Leak("run.json dataset has no registry reference")
    return ref


def dataset_block(suite: suites.Suite) -> dict[str, Any]:
    """The ``dataset`` block a run of a registry suite records: its manifest
    without the suite name, which the reference already carries."""
    return {k: v for k, v in suite.manifest().items() if k != "suite"}


def _check_run_suite(run: Path, suite: suites.Suite | None) -> None:
    """The run must have used the suite it is exported against. ``bench.py``
    records that suite's manifest in ``<run>/suite.json``."""
    path = run / "suite.json"
    if path.is_symlink():
        raise Leak("suite.json is a symlink")
    if not path.is_file():
        if suite is not None:
            raise Leak("the run has no suite.json to show which suite it used")
        return
    recorded = _load(path.read_text())
    if not isinstance(recorded, dict):
        raise Leak("suite.json is not an object")
    name = suites.LOCAL if suite is None else suite.name
    if recorded.get("suite") != name:
        raise Leak("the run used another suite than --suite names")
    if suite is not None:
        used = {k: recorded.get(k) for k in ("ref", "content_hash", "tasks")}
        if used != dataset_block(suite):
            raise Leak("the run used another version of the suite than is cached")


def _add_dataset(path: Path, suite: suites.Suite | None) -> str | None:
    """Write the suite's ``dataset`` block into a ``run.json`` that lacks one,
    so it is never copied by hand. Returns the text to restore if the checks
    then refuse the file, or ``None`` when nothing was written."""
    if suite is None or suite.ref is None or path.is_symlink() or not path.is_file():
        return None
    before = path.read_text()
    settings = _load(before)
    if not isinstance(settings, dict) or "dataset" in settings:
        return None
    settings["dataset"] = dataset_block(suite)
    path.write_text(json.dumps(settings, indent=2) + "\n")
    return before


def _check_dataset(
    settings: dict[str, Any], suite: suites.Suite | None, name: str
) -> set[str]:
    """``dataset`` must equal the downloaded suite's manifest, so a run records
    exactly the tasks it could have run. Returns the digests it may hold."""
    block = settings.get("dataset")
    if block is None:
        if suite is not None and suite.ref is not None:
            raise Leak(f"{name}: run.json lacks the dataset block of {suite.name}")
        return set()
    if suite is None or suite.ref is None:
        raise Leak(f"{name}: run.json names a dataset but no suite was resolved")
    if block != dataset_block(suite):
        raise Leak(f"{name}: run.json dataset differs from the {suite.name} manifest")
    digests = {t.digest for t in suite.tasks}
    if suite.content_hash is not None:
        digests.add(suite.content_hash)
    for digest in digests:
        if not suites.DIGEST.fullmatch(digest) or _hex_spells_text(digest):
            raise Leak(f"{name}: run.json holds a digest that is not a hash")
    return digests


def check_settings(
    path: Path,
    name: str,
    terms: Iterable[str] = (),
    public: Iterable[str] = (),
    strict: Iterable[str] = (),
    private: Iterable[str] = (),
    suite: suites.Suite | None = None,
) -> dict[str, Any]:
    """Check a hand-written ``run.json``: its shape, its commit, every key and
    every string. A registry suite's ``dataset`` block must match ``suite``."""
    if path.is_symlink():
        raise Leak(f"{name}: run.json is a symlink")
    text = path.read_text()
    if len(text) > MAX_SETTINGS:
        raise Leak(f"{name}: run.json is longer than {MAX_SETTINGS} bytes")
    settings = _load(text)
    if not isinstance(settings, dict):
        raise Leak(f"{name}: run.json is not an object")
    if missing := RUN_FIELDS - set(settings):
        raise Leak(f"{name}: run.json lacks {sorted(missing)}")
    if not isinstance(settings["harnesses"], dict):
        raise Leak(f"{name}: run.json harnesses is not an object")
    commit = settings["commit"]
    if type(commit) is not str or not COMMIT.fullmatch(commit):
        raise Leak(f"{name}: run.json commit is not a full commit hash")
    if _hidden_text(commit) is not None:
        raise Leak(f"{name}: run.json commit spells text, not a hash")
    known = _known_commit(commit)
    if known is False:
        raise Leak(f"{name}: run.json commit is not in this repository")
    # A verified commit is the one long hex string run.json may hold. One a
    # shallow clone cannot verify stays screened, raw and as the bytes it spells.
    digests = _check_dataset(settings, suite, name)
    # A verified dataset block also holds its task names, which a registry may
    # spell like random tokens ("layout-config-recreation2"); each must equal a
    # name in the manifest the block was just checked against.
    exempt = digests | (suite.names if digests and suite else set())
    all_strings = [s for s in _strings(settings) if s != commit and s not in exempt]
    # The verified ref is screened by its parts: the dataset name by the string
    # rules, the revision or digest by shape. Its "@sha256" would read as
    # user@host. Private terms still see the whole ref.
    ref = suite.ref if digests and suite else None
    strings = [s for s in all_strings if s != ref]
    if ref is not None:
        match = suites.REGISTRY.fullmatch(ref)
        if match is None or not suites.PINNED.fullmatch(match["ref"]):
            raise Leak(f"{name}: run.json holds a ref that is not pinned")
        if suites.DIGEST.fullmatch(match["ref"]) and _hex_spells_text(match["ref"]):
            raise Leak(f"{name}: run.json holds a digest that is not a hash")
        strings.append(match["name"])
    if not all(s.isascii() for s in all_strings):
        raise Leak(f"{name}: run.json holds characters outside plain ASCII")
    public = [*public, *_suite_public(suite.names if suite else ())]
    taint = Taint(terms, public, strict, private)
    if known is None:
        print(f"warning: {name}: commit unverified in a shallow clone", file=sys.stderr)
        spelled = bytes.fromhex(commit).decode("latin-1")
        spelled = "".join(
            c if c.isascii() and c.isprintable() else " " for c in spelled
        )
        if taint.found(commit) or taint.found(spelled):
            raise Leak(f"{name}: run.json holds a private term")
    numbers = [str(n) for n in _numbers(settings)]
    for s in strings:
        if broken := findings(s):
            raise Leak(f"{name}: run.json breaks {', '.join(broken)}")
    # Joined too, so a term split across two fields is still found.
    for s in [*all_strings, *numbers, " ".join(all_strings)]:
        if taint.found(s):
            raise Leak(f"{name}: run.json holds a private term")
    return settings


def _covers(settings: dict[str, Any], rows: list[dict[str, Any]], name: str) -> None:
    if not {r["harness"] for r in rows} <= set(settings["harnesses"]):
        raise Leak(f"{name}: run.json does not describe every harness")


def _numbers(value: Any) -> Iterator[int | float]:
    if isinstance(value, dict):
        for v in value.values():
            yield from _numbers(v)
    elif isinstance(value, list):
        for v in value:
            yield from _numbers(v)
    elif type(value) in (int, float):
        yield value


def _suite_of(run: Path) -> suites.Suite | None:
    """The registry suite a run's ``run.json`` names, downloading it if the
    cache lacks it; ``None`` for the real-repo suite."""
    path = run / "run.json"
    if path.is_symlink() or not path.is_file():
        return None
    try:
        ref = dataset_ref(_load(path.read_text()))
        return None if ref is None else suites.registry(ref)
    except suites.SuiteError as error:
        raise Leak(f"{run.name}: {error}") from None


def check(
    results: Path, strict: Iterable[str] = (), private: Iterable[str] = ()
) -> int:
    """Check every ``results/<run>/`` directory; returns how many rows passed.
    Each run is checked against its own suite: the one its ``run.json``
    ``dataset`` block names, else the real-repo suite."""
    strict, private = set(strict), set(private)
    entries = sorted(results.iterdir())
    if any(p.is_symlink() or not p.is_dir() for p in entries):
        raise Leak("results holds an entry that is not a run directory")
    if not entries:
        raise Leak("no result directories to check")
    total = 0
    for run in entries:
        allowed = {"results.jsonl", "run.json"}
        if extra := sorted(p.name for p in run.iterdir() if p.name not in allowed):
            raise Leak(f"{run.name}: {len(extra)} unexpected files")
        for name in sorted(allowed):
            if (run / name).is_symlink() or not (run / name).is_file():
                raise Leak(f"{run.name}: missing {name}")
        text = (run / "results.jsonl").read_text()
        rows = [_load(line) for line in text.splitlines()]
        suite = _suite_of(run)
        if (
            not rows
            or encode(rows, strict=strict, private=private, suite=suite) != text
        ):
            raise Leak(f"{run.name}: results.jsonl is not a clean export")
        _distinct(rows)
        settings = check_settings(
            run / "run.json", run.name, strict=strict, private=private, suite=suite
        )
        _covers(settings, rows, run.name)
        total += len(rows)
    return total


def _export(args: argparse.Namespace, private: set[str]) -> int:
    suite = None
    if args.suite != suites.LOCAL:
        suite = suites.resolve(args.suite)
        if suite.ref is None:
            raise Leak("--suite is not a registry reference or the real-repo suite")
    _check_run_suite(args.run, suite)
    rows, terms = export(args.run, suite)
    strict = machine_terms()
    text = encode(rows, terms, strict, private, suite)
    settings = args.dest / "run.json"
    if settings.exists() or settings.is_symlink():
        before = _add_dataset(settings, suite)
        try:
            public = _row_public(rows)
            checked = check_settings(
                settings, args.dest.name, terms, public, strict, private, suite
            )
            _covers(checked, rows, args.dest.name)
        except Leak:
            if before is not None:
                settings.write_text(before)
            raise
    target = write(args.dest, text, args.replace)
    back = [_load(line) for line in target.read_text().splitlines()]
    if encode(back, terms, strict, private, suite) != text:
        target.unlink()
        raise Leak(f"{target.name} does not pass its checks once written")
    print(f"wrote {len(rows)} rows to {target.name}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    out = sub.add_parser("export", help="export a bench.py run directory")
    out.add_argument("run", type=Path, help="a bench.py --out directory")
    out.add_argument("dest", type=Path, help="where to write results.jsonl")
    out.add_argument("--replace", action="store_true")
    out.add_argument(
        "--suite",
        default=suites.LOCAL,
        help="the suite the run used: realrepo (default) or org/name@ref",
    )
    chk = sub.add_parser("check", help="check committed result directories")
    chk.add_argument("results", type=Path, nargs="+", help="a results/ directory")
    for p in (out, chk):
        p.add_argument("--forbid-file", type=Path, help="private terms, one per line")
    args = parser.parse_args(argv)
    try:
        private = private_terms(args.forbid_file)
        if not private:
            print("warning: no private terms given", file=sys.stderr)
        if args.command == "export":
            return _export(args, private)
        total = sum(check(r, machine_terms(), private) for r in args.results)
        print(f"{total} rows clean")
    except (Leak, suites.SuiteError) as error:
        print(f"refused: {error}", file=sys.stderr)
        return 1
    except Exception as error:  # noqa: BLE001 - any surprise is a refusal
        print(f"refused: internal error ({type(error).__name__})", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
