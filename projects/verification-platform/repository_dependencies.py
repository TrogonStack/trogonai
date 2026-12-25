"""Plan repository checks. Declared edges carry no publication authority."""

from dataclasses import asdict, dataclass, field

from repository_project import require


@dataclass(frozen=True)
class Binding:
    required: tuple[str, ...] = ()
    alternatives: tuple[str, ...] = ()
    background: tuple[str, ...] = field(default=(), compare=False)
    implication: str | None = None

    @property
    def premises(self):
        return self.required + self.alternatives

    @property
    def inputs(self):
        return self.premises + ((self.implication,) if self.implication else ())


def _binding(name, raw, names):
    require(
        isinstance(raw, dict) and raw.keys() <= Binding.__annotations__.keys(),
        f"{name}: invalid dependency fields",
    )
    groups = {}
    used = set()
    for key in ("required", "alternatives", "background", "implication"):
        group = raw.get(key, [])
        if key == "implication" and key in raw:
            group = [group]
        require(isinstance(group, list), f"{name}: expected a list for {key}")
        for member in group:
            require(isinstance(member, str) and member in names, f"{name}: unknown {key} check")
            require(member not in used, f"{name}: repeated dependency on {member}")
            used.add(member)
        if key != "implication":
            groups[key] = tuple(sorted(group))
    binding = Binding(**groups, implication=raw.get("implication"))
    require(used and (binding.premises or not binding.implication), f"{name}: missing dependency premises")
    return binding


class Graph:
    def __init__(self, checks, raw):
        self.checks = {spec["id"]: spec for spec in checks}
        require(
            isinstance(raw, dict) and raw.keys() <= self.checks.keys(),
            "Dependencies must name configured consumers",
        )
        self.edges = {name: _binding(name, entry, self.checks) for name, entry in raw.items()}
        self.consumers = {name: [] for name in self.checks}
        for name, edge in self.edges.items():
            for provider in edge.inputs:
                self.consumers[provider].append(name)
        self.order = self.select()

    def select(self, only=None):
        require(only is None or only in self.checks, "Select an existing repository check ID")
        visiting = []
        ordered = {}

        def visit(name):
            if name in ordered:
                return
            if name in visiting:
                path = visiting[visiting.index(name) :] + [name]
                raise ValueError("Dependency cycle: " + " -> ".join(path))
            visiting.append(name)
            for dependency in self.edges.get(name, Binding()).inputs:
                visit(dependency)
            visiting.pop()
            ordered[name] = self.checks[name]

        for name in self.checks if only is None else (only,):
            visit(name)
        return list(ordered)

    def describe(self, only=None):
        order = self.select(only)
        return {
            "order": order,
            "bindings": {name: asdict(self.edges[name]) for name in order if name in self.edges},
            "consumers": {name: sorted(self.consumers[name]) for name in order},
            "open_implications": [
                name
                for name in order
                if (edge := self.edges.get(name)) and edge.premises and not edge.implication
            ],
        }

    def propagate(self, before, changes):
        """Consider complete alternative routes independently. Citations cannot close an edge."""
        reasons = {name: list(changes[name]) for name in self.order}
        for name in self.order:
            edge = self.edges.get(name, Binding())
            old = before.edges.get(name, Binding())
            if edge != old:
                reasons[name].append("dependency definition changed")
            for provider in edge.required:
                if reasons[provider]:
                    reasons[name].append(f"required check affected: {provider}")
            if edge.implication and reasons[edge.implication]:
                reasons[name].append(f"implication check affected: {edge.implication}")
            if edge.premises and not edge.implication:
                reasons[name].append("missing implication check")
            if edge.alternatives and all(reasons[provider] for provider in edge.alternatives):
                reasons[name].extend(f"alternative affected: {provider}" for provider in edge.alternatives)
        return reasons
