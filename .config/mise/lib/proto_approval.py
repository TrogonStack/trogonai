"""Verify who applied the non-alpha message approval label."""

import json
import os
from pathlib import Path
from urllib.parse import quote
from urllib.request import Request, urlopen

LABEL = "buf:approve:non-alpha"


def github(path):
    url = (
        f"{os.environ['GITHUB_API_URL']}/repos/{os.environ['GITHUB_REPOSITORY']}/{path}"
    )
    request = Request(
        url, headers={"Authorization": f"Bearer {os.environ['GH_TOKEN']}"}
    )
    with urlopen(request, timeout=30) as response:
        return json.load(response)


def approved(pr, get=github):
    if not any(label["name"] == LABEL for label in pr["labels"]):
        return False

    # A removed approval must not authorize a later application by someone else.
    actor = None
    page = 1
    while True:
        events = get(f"issues/{pr['number']}/events?per_page=100&page={page}")
        for event in events:
            if (
                event["event"] not in ("labeled", "unlabeled")
                or event["label"]["name"] != LABEL
            ):
                continue
            actor = event["actor"] if event["event"] == "labeled" else None
        if len(events) < 100:
            break
        page += 1
    if not actor:
        return False
    login = quote(actor["login"], safe="")
    access = get(f"collaborators/{login}/permission")
    return access["role_name"] in ("admin", "maintain")


if __name__ == "__main__":
    pr = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())["pull_request"]
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
        print(f"approved={str(approved(pr)).lower()}", file=output)
