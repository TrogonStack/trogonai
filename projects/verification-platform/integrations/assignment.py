"""Board Connect calls for a task attached to its own issue thread."""

import json
import re
import secrets
import time
from contextlib import contextmanager
from http.client import HTTPConnection

from design import TITLE
from local import BIN, digest, encode, port, read, ready, ref, require, service, write


@contextmanager
def gateway(state, project, nats):
    token = secrets.token_hex(32)
    number = port()
    board_id = "brd-0" + digest(project.encode())[:25]

    def call(method, **fields):
        client = HTTPConnection("127.0.0.1", number, timeout=30)
        try:
            client.request("POST", f"/trogonai.board.v1.BoardService/{method}", encode(fields),
                           {"Authorization": "Bearer " + token, "Content-Type": "application/json",
                            "Connect-Protocol-Version": "1"})
            response = client.getresponse()
            require(response.status == 200, f"Board {method} failed (HTTP {response.status})")
            return json.load(response)
        finally:
            client.close()

    with service([BIN / "board-dev", "--listen", f"127.0.0.1:{number}", "--nats-url", nats],
                 state, BOARD_DEV_TOKEN=token) as process:
        ready(process, number)
        boards = call("ListBoards").get("boards", [])
        if not boards:
            call("MutateBoard", boardId=board_id, createName=project)
        else:
            require(len(boards) == 1 and boards[0]["id"] == board_id and boards[0]["name"] == project,
                    "unexpected Board in private storage")
        yield lambda method, **fields: call(method, boardId=board_id, **fields)


def brief(scope):
    return encode(scope).decode()


def title(scope):
    return TITLE if "task" not in scope else "Compare ResumeSchedule commands by schedule identity"


def assign(state, board, scope):
    key = digest(encode(scope))
    issue = board("CreateIssue", channel="agents", title=title(scope), body=brief(scope),
                  idempotencyKey="open-" + key)
    thread = issue["id"]
    link = board("EnqueueIssue", issueId=thread, idempotencyKey="queue-" + key)
    require(link["threadId"] == thread, "Board returned an unrelated task")
    current = board("GetIssue", issueId=thread)
    require(current["body"] == brief(scope) and current["title"] == title(scope), "Board brief changed")
    write(state / "issue.json", current)
    write(state / "link.json", link)


def claim(state, board):
    issue = read(state / "issue.json")
    thread = issue["id"]
    receipt = board("ChangeTask", threadId=thread, claim={"leaseMs": "900000"},
                    idempotencyKey="claim-" + thread)
    require(receipt["threadId"] == thread, "Board claim belongs to another task")
    write(state / "claim.json", receipt)
    check_lease(state, board)


def check_lease(state, board):
    claim = read(state / "claim.json")
    thread = claim["threadId"]
    current = board("GetIssue", issueId=thread)
    issue = read(state / "issue.json")
    require(all(issue[k] == current[k] for k in ("title", "body", "channel", "id")), "Board brief changed")
    task = board("GetThread", threadId=thread, includeTaskAccess=True)
    require(task["task"]["lease"] == claim["lease"] and task["taskAccess"]["canComplete"]
            and int(claim["lease"]["expiresAtMs"]) > time.time_ns() // 1_000_000, "invalid Board lease")


def complete(state, board, output):
    claim = read(state / "claim.json")
    thread, lease = claim["threadId"], claim["lease"]
    receipt = board("ChangeTask", threadId=thread, idempotencyKey="finish-" + thread,
                    completeWithReply={"epoch": lease["epoch"], "markdown": brief(output)})
    observed = board("GetThread", threadId=thread)
    write(state / "completion.json", {"receipt": receipt, "thread": observed})


def inspect(state, scope):
    issue, link, claim = (read(state / name) for name in ("issue.json", "link.json", "claim.json"))
    thread = issue["id"]
    lease = claim["lease"]
    require(re.fullmatch(r"thr-[0-7][0-9a-hjkmnp-tv-z]{25}", thread)
            and issue["body"] == brief(scope) and issue["title"] == title(scope) and issue["channel"] == "agents"
            and thread == link["threadId"] == claim["threadId"]
            and lease["holder"] == "operator" and int(lease["epoch"]) > 0
            and int(lease["expiresAtMs"]) > int(issue["createdAtMs"])
            and int(claim["revision"]) > int(link["revision"]), "invalid Board assignment")
    return {"issue_ref": ref(issue), "link_ref": ref(link), "board_task_id": thread,
            "claim_ref": ref(claim), "epoch": int(lease["epoch"]), "principal_id": lease["holder"],
            "launch_key": "resume-" + digest(encode([scope, thread, lease["epoch"]]))}


def confirm(state, assignment, output):
    completion = read(state / "completion.json")
    reply = completion["receipt"]
    thread = completion["thread"]
    matches = [message for message in thread["messages"]
               if message["content"]["markdown"] == brief(output)
               and message["author"] == assignment["principal_id"]]
    require(reply["threadId"] == thread["threadId"] == assignment["board_task_id"]
            and thread["task"]["state"] == "completed" and len(matches) == 1
            and int(reply["revision"]) > int(read(state / "claim.json")["revision"]),
            "Board completion lacks the candidate digest")
    return ref(completion)
