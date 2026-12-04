import re
from functools import total_ordering

_CORE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z.-]+))?$")


def _ident(part):
    if part == "":
        raise ValueError("empty identifier")
    if not re.fullmatch(r"[0-9A-Za-z-]+", part):
        raise ValueError(part)
    if part.isdigit():
        if len(part) > 1 and part[0] == "0":
            raise ValueError("leading zero")
        return int(part)
    return part


@total_ordering
class Version:
    def __init__(self, major, minor, patch, prerelease=()):
        self.major, self.minor, self.patch, self.prerelease = major, minor, patch, tuple(prerelease)

    def _key(self):
        pre = tuple((0, p, "") if isinstance(p, int) else (1, 0, p) for p in self.prerelease)
        return (self.major, self.minor, self.patch, 0 if self.prerelease else 1, pre)

    def __eq__(self, other):
        return isinstance(other, Version) and self._key() == other._key()

    def __lt__(self, other):
        return self._key() < other._key()

    def __hash__(self):
        return hash(self._key())

    def __str__(self):
        base = f"{self.major}.{self.minor}.{self.patch}"
        return base + ("-" + ".".join(map(str, self.prerelease)) if self.prerelease else "")


def parse(text):
    if not isinstance(text, str):
        raise ValueError(text)
    s = text.strip()
    if s.startswith("v"):
        s = s[1:]
    m = _CORE.match(s)
    if not m:
        raise ValueError(text)
    pre = tuple(_ident(p) for p in m.group(4).split(".")) if m.group(4) is not None else ()
    return Version(int(m.group(1)), int(m.group(2)), int(m.group(3)), pre)


def compare(a, b):
    x, y = parse(a), parse(b)
    return (x > y) - (x < y)


def sort_versions(texts):
    return sorted(texts, key=parse)


def bump(text, part):
    v = parse(text)
    if part == "major":
        return str(Version(v.major + 1, 0, 0))
    if part == "minor":
        return str(Version(v.major, v.minor + 1, 0))
    if part == "patch":
        if v.prerelease:
            return str(Version(v.major, v.minor, v.patch))
        return str(Version(v.major, v.minor, v.patch + 1))
    if part == "prerelease":
        if not v.prerelease:
            return str(Version(v.major, v.minor, v.patch + 1, (0,)))
        pre = list(v.prerelease)
        if isinstance(pre[-1], int):
            pre[-1] += 1
        else:
            pre.append(0)
        return str(Version(v.major, v.minor, v.patch, pre))
    raise ValueError(part)


def _comparator(c):
    if c == "*":
        return [lambda v: True]
    m = re.fullmatch(r"(\^|~|>=|<=|>|<|=)?(.+)", c)
    op, rest = m.group(1) or "=", m.group(2)
    base = parse(rest)
    if op == "^":
        if base.major > 0:
            upper = Version(base.major + 1, 0, 0)
        elif base.minor > 0:
            upper = Version(0, base.minor + 1, 0)
        else:
            upper = Version(0, 0, base.patch + 1)
        return [lambda v: v >= base, lambda v: v < upper]
    if op == "~":
        upper = Version(base.major, base.minor + 1, 0)
        return [lambda v: v >= base, lambda v: v < upper]
    return [
        {
            "=": lambda v: v == base,
            ">": lambda v: v > base,
            ">=": lambda v: v >= base,
            "<": lambda v: v < base,
            "<=": lambda v: v <= base,
        }[op]
    ]


def _compile(range_text):
    sets = []
    for chunk in range_text.split("||"):
        parts = chunk.split()
        if not parts:
            raise ValueError(range_text)
        checks = []
        for p in parts:
            checks.extend(_comparator(p))
        sets.append(checks)
    return sets


def satisfies(version_text, range_text):
    v = parse(version_text)
    return any(all(check(v) for check in checks) for checks in _compile(range_text))


def max_satisfying(texts, range_text):
    sets = _compile(range_text)
    ok = [t for t in texts if any(all(c(parse(t)) for c in s) for s in sets)]
    return max(ok, key=parse) if ok else None
