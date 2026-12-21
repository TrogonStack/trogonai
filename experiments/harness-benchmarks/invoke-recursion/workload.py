"""The recall workload: a shipping logbook told one day per turn, then one question.

Every task is generated from its seed, so both arms see the same days and the
same question. The question names something from early in the logbook, which
the context budget has long since compacted, so an exact answer needs whatever
the agent kept along the way.
"""

import random
import re
from dataclasses import dataclass

CITIES = ("Oslo", "Lima", "Accra", "Hanoi", "Quito", "Perth", "Riga", "Tunis")
KINDS = ("total_to", "crate_on", "heaviest")

ROW = re.compile(r"crate ([A-Z]-\d{3}) to ([A-Za-z]+), (\d+) kg")
DAY = re.compile(r"day (\d+):")
TOTAL_Q = re.compile(r"shipped to ([A-Za-z]+) across")
CRATE_Q = re.compile(r"shipped to ([A-Za-z]+) on day (\d+)")
HEAVIEST_Q = re.compile(r"which city received the greatest total weight")


@dataclass(frozen=True)
class Task:
    seed: int
    kind: str
    days: tuple
    question: str
    expected: str
    source_days: tuple   # the days the answer depends on

    def source_texts(self):
        return tuple(self.days[day - 1] for day in self.source_days)


def day_text(day, rows):
    listed = "; ".join(f"crate {crate} to {city}, {kg} kg" for crate, city, kg in rows)
    return f"Logbook, day {day}: {listed}."


def parse(text):
    """Every row in `text`, as (day, crate, city, kg). A row's day is the last day heading before it."""
    rows = []
    for line in text.split("Logbook, ")[1:]:
        found = DAY.search(line)
        if not found:
            continue
        day = int(found.group(1))
        rows.extend((day, crate, city, int(kg)) for crate, city, kg in ROW.findall(line))
    # A row may be recorded more than once (a log appended twice); count it once.
    return sorted(set(rows))


def totals(rows):
    by_city = {}
    for _, _, city, kg in rows:
        by_city[city] = by_city.get(city, 0) + kg
    return by_city


def answer_for(question, rows):
    """The exact answer to `question` over `rows`, or None when the rows do not settle it."""
    if found := TOTAL_Q.search(question):
        return str(totals(rows).get(found.group(1), 0))
    if found := CRATE_Q.search(question):
        city, day = found.group(1), int(found.group(2))
        crates = [crate for d, crate, c, _ in rows if d == day and c == city]
        return crates[0] if len(crates) == 1 else None
    if HEAVIEST_Q.search(question):
        by_city = totals(rows)
        if not by_city:
            return None
        best = max(by_city.values())
        winners = [city for city, kg in by_city.items() if kg == best]
        return winners[0] if len(winners) == 1 else None
    raise ValueError(f"not a workload question: {question!r}")


def normalize(answer):
    text = str(answer).strip().lower().rstrip(".")
    text = re.sub(r"\s*kg$", "", text).replace(",", "")
    return text


def make_task(seed, days=60):
    rng = random.Random(seed)
    crates = set()
    logbook = []
    for day in range(1, days + 1):
        rows = []
        for city in rng.sample(CITIES, rng.randint(2, 4)):
            while (crate := f"{chr(65 + rng.randrange(26))}-{rng.randint(100, 999)}") in crates:
                pass
            crates.add(crate)
            rows.append((crate, city, rng.randint(5, 95)))
        logbook.append(day_text(day, rows))
    all_rows = parse(" ".join(logbook))
    kind = KINDS[seed % len(KINDS)]
    question = None
    source_days = tuple(range(1, days + 1))
    if kind == "heaviest":
        question = ("Question: which city received the greatest total weight across the whole "
                    "logbook? Use the answer tool with the city name only.")
        if answer_for(question, all_rows) is None:
            kind = "total_to"
    if kind == "crate_on":
        # A day from the first quarter: compacted long before the question arrives.
        day, crate, city, _ = rng.choice([r for r in all_rows if r[0] <= max(1, days // 4)])
        source_days = (day,)
        question = (f"Question: which crate was shipped to {city} on day {day}? "
                    "Use the answer tool with the crate id only.")
    if kind == "total_to":
        city = rng.choice(sorted(totals(all_rows)))
        question = (f"Question: what total weight, in kg, was shipped to {city} across the whole "
                    "logbook? Use the answer tool with the number only.")
    expected = answer_for(question, all_rows)
    assert expected is not None, (seed, question)
    return Task(seed=seed, kind=kind, days=tuple(logbook), question=question, expected=expected,
                source_days=source_days)
