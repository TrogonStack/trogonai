"""Measure the response body at a single synthetic recipient on the second host."""
import asyncio
import hashlib
from http.client import HTTPConnection, IncompleteRead
import json
import platform
from uuid import UUID

import nats


def emit(**fields):
    print(json.dumps(fields), flush=True)


async def receive_id(port, subject):
    client = await nats.connect(f"nats://127.0.0.1:{port}")
    try:
        subscription = await client.subscribe(subject)
        await client.flush()
        emit(event="subscribed", host=platform.node())
        message = await subscription.next_msg(timeout=30)
        artifact_id = str(UUID(message.data.decode("ascii")))
        assert message.data == artifact_id.encode("ascii")
        return artifact_id
    finally:
        await client.close()


def main():
    # The harness provisions just this recipient's credential on a private stdin pipe.
    config = json.loads(input())
    artifact_id = asyncio.run(receive_id(config["nats_port"], config["subject"]))
    emit(event="handoff", artifact_id=artifact_id)
    assert input() == "fetch"
    connection = HTTPConnection("127.0.0.1", config["gateway_port"], timeout=25)
    try:
        headers = {"Authorization": "Bearer " + config["credential"]} if config["credential"] else {}
        connection.request("GET", f"/artifacts/{artifact_id}", headers=headers)
        response = connection.getresponse()
        body = b""
        if config["measure_prefix"]:
            body = response.read(config["measure_prefix"])
            emit(event="prefix", received=len(body))
        try:
            body += response.read()
            complete = True
        except IncompleteRead as error:
            body += error.partial
            complete = False
        emit(event="result", status=response.status, received=len(body), complete=complete,
             sha256=hashlib.sha256(body).hexdigest())
    finally:
        connection.close()


if __name__ == "__main__":
    main()
