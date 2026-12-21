"""Enforce the non-alpha message policy for the PR merge result."""

import json
import os
import sys
from pathlib import Path
from urllib.parse import quote
from urllib.request import Request, urlopen

from proto_messages import added_messages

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


def main(base, merge):
    additions = added_messages(
        json.loads(Path(base).read_bytes()), json.loads(Path(merge).read_bytes())
    )
    if not additions:
        return
    print("New non-alpha Protobuf messages:", *additions, sep="\n  ")
    pr = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())["pull_request"]
    if not approved(pr):
        sys.exit(f"Use an alpha package or ask a maintainer or admin to apply {LABEL}.")


if __name__ == "__main__":
    main(*sys.argv[1:])
