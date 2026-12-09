"""Write a Linear-style Issue webhook body template of about N kB. The load generator
fills __WEBHOOK_ID__ and __TS__ per request and signs it.
Usage: python3 make_body.py <kb> <out_body>"""
import json, random, sys

kb, out_body = int(sys.argv[1]), sys.argv[2]
rng = random.Random(7)
words = "the issue blocks deploy when cargo test fails on main after merge of the gateway change".split()
text = lambda n: " ".join(rng.choice(words) for _ in range(n))
user = lambda i: {"id": f"u{i:08x}-1c2d-4e5f", "name": f"User {i}", "email": f"user{i}@example.com", "avatarUrl": None}
body = {
    "action": "update", "type": "Issue", "createdAt": "2026-12-06T08:00:00.000Z",
    "organizationId": "org-5f2c", "webhookId": "__WEBHOOK_ID__", "webhookTimestamp": "__TS__",
    "url": "https://linear.app/acme/issue/ENG-1234",
    "actor": user(1),
    "updatedFrom": {"updatedAt": "2026-12-06T07:59:00.000Z", "stateId": "s-1"},
    "data": {
        "id": "iss-1234", "identifier": "ENG-1234", "title": text(12), "description": "",
        "priority": 2, "estimate": 3, "number": 1234, "labelIds": [f"lbl-{i}" for i in range(6)],
        "assignee": user(2), "team": {"id": "t-1", "key": "ENG", "name": "Engineering"},
        "state": {"id": "s-2", "name": "In Progress", "type": "started", "color": "#f2c94c"},
        "labels": [{"id": f"lbl-{i}", "name": text(2), "color": "#5e6ad2"} for i in range(6)],
        "subscriberIds": [f"u{i:08x}" for i in range(12)],
        "comments": [],
    },
}
i = 0
while len(json.dumps(body)) < kb * 1024:
    i += 1
    body["data"]["comments"].append({"id": f"c-{i}", "body": text(rng.randint(10, 80)), "user": user(i % 30), "createdAt": "2026-12-06T07:00:00.000Z", "reactions": [{"emoji": "+1", "userId": f"u{j:08x}"} for j in range(rng.randint(0, 4))]})
# __TS__ becomes a bare number per request.
open(out_body, "w").write(json.dumps(body).replace('"__TS__"', "__TS__"))
