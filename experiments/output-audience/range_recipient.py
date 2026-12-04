"""An independent reader. Credentials and the trusted recording arrive via SSH stdin."""
import asyncio
import json
import platform
import time

import nats

from range_control import emit_samples
from range_fixed_rate import offer_reads, pairs
from range_wire import Contract, IntegrityError, encode, sha, subject, verify_manifest, verify_range, wire


def emit(**data):
    print(json.dumps(data), flush=True)


async def measure_reads(block, concurrency, read_verified):
    samples = []
    warmed = set()
    ready = asyncio.Event()
    stop = asyncio.Event()

    async def lane(index):
        sequence = 0
        while not stop.is_set():
            read_id = f"{block}/{index}/{sequence}"
            start = time.monotonic_ns()
            await read_verified(read_id)
            samples.append((read_id, time.monotonic_ns() - start))
            sequence += 1
            warmed.add(index)
            if len(warmed) == concurrency:
                ready.set()

    start = time.monotonic_ns()
    async with asyncio.TaskGroup() as group:
        for index in range(concurrency):
            group.create_task(lane(index))
        if concurrency:
            await asyncio.wait_for(ready.wait(), 45)
        emit(event="running", block=block)
        assert await asyncio.to_thread(input) == "stop"
        stop.set()
    emit_samples(emit, samples, block=block, elapsed_ns=time.monotonic_ns() - start)


async def main():
    config = json.loads(input())
    contract = Contract(config["descriptor"])
    tenant, caller = config["tenant"], config["caller"]
    experiment = config.get("experiment")

    def connect(user, password):
        return nats.connect(f"nats://127.0.0.1:{config['port']}", user=user, password=password,
                            inbox_prefix=f"_INBOX.{tenant}.{user}", allow_reconnect=False, connect_timeout=15)

    nc = await connect(caller, config["password"])
    connection_id = nc.client_id
    session, artifact = config["session"], config["artifact"]
    anchor = config.get("anchor")

    async def rpc(method, rpc_id="read", capture=None, client=nc, principal=caller, **fields):
        params = contract.message(method + "Request", session_id=fields.pop("session_id", session),
                                  artifact_id=artifact, **fields)
        request = dict(jsonrpc="2.0", method=method, id=rpc_id, params=wire(params))
        msg = await client.request(subject(tenant, principal, method), encode(request), timeout=20,
                               headers={"Jsonrpc-Id": json.dumps(rpc_id)})
        envelope = json.loads(msg.data)
        assert envelope["jsonrpc"] == "2.0" and envelope["id"] == rpc_id
        assert msg.headers["Jsonrpc-Id"] == json.dumps(rpc_id)
        assert ("error" in envelope) != ("result" in envelope)
        if "error" in envelope:
            assert msg.headers["Jsonrpc-Error-Code"] == str(envelope["error"]["code"])
        if capture is not None:
            capture.append((msg.data, dict(msg.headers)))
        return envelope

    async def read(offset, length, rpc_id="read"):
        result = await rpc("ReadArtifactRange", rpc_id=rpc_id, offset=offset, length=length)
        return contract.parse("ReadArtifactRangeResponse", result["result"])

    async def fetch_manifest():
        result = await rpc("GetChunkManifest")
        return contract.parse("GetChunkManifestResponse", result["result"])

    def assert_hidden(reply):
        assert wire(reply)["availability"] == "ARTIFACT_AVAILABILITY_HIDDEN"
        assert reply.artifact_id == artifact and not reply.content

    async def read_verified(read_id):
        reply = await read(5, 1, read_id)
        verify_range(reply, manifest, anchor, 5, 1)
        return reply

    async def verified(offset, length):
        reply = await read(offset, length)
        verify_range(reply, manifest, anchor, offset, length)
        return dict(requested=[offset, length], served=[reply.offset, len(reply.content)],
                    wire_content_bytes=len(reply.content), verified=True, connection=nc.client_id)

    try:
        if experiment == "contention_revoked":
            reply = await read(5, 1, "final_public_probe")
            assert_hidden(reply)
            emit(event="hidden", content_bytes=len(reply.content), host=platform.node())
            return
        if caller == "visitor":
            captured = []
            actual = await rpc("ReadArtifactRange", offset=1, length=1, capture=captured)
            missing = await rpc("ReadArtifactRange", session_id=config["unknown_session"], offset=1, length=1, capture=captured)
            assert actual == missing and captured[0] == captured[1] and "result" not in actual
            detail = contract.parse("ArtifactError", actual["error"]["data"])
            assert wire(detail)["code"] == "ARTIFACT_ERROR_CODE_SESSION_NOT_FOUND"
            emit(event="complete", caller=caller, host=platform.node(), identical_body_and_headers=True, response=actual)
            return
        manifest = await fetch_manifest()
        verify_manifest(manifest, anchor)
        if experiment == "fixed_rate":
            public = await connect("reader", config["public_password"])
            try:
                emit(event="ready", host=platform.node(), connection=connection_id)
                for block, (_, rate, _) in enumerate(pairs()):
                    assert json.loads(input()) == dict(block=block, rate=rate)
                    await offer_reads(block, rate, read_verified, emit)
                    assert input() == "probe"
                    envelope = await rpc("ReadArtifactRange", rpc_id=f"{block}/public", client=public,
                                         principal="reader", offset=5, length=1)
                    hidden = contract.parse("ReadArtifactRangeResponse", envelope["result"])
                    assert_hidden(hidden)
                    finance = await read_verified(f"{block}/finance")
                    emit(event="checked", block=block, public_bytes=len(hidden.content), finance_bytes=len(finance.content))
            finally:
                await public.close()
            return
        if experiment == "two_readers":
            first = asyncio.create_task(read_verified("first"))
            assert await asyncio.to_thread(input) == "start_last"
            last = asyncio.create_task(read_verified("last"))
            await asyncio.gather(first, last)
            assert await asyncio.to_thread(input) == "after_ack"
            after = await read(5, 1, "after_ack")
            assert_hidden(after)
            assert nc.is_connected and nc.client_id == connection_id
            emit(event="checked", verified_bytes=[len(first.result().content), len(last.result().content)],
                 after_ack_bytes=len(after.content), connection=connection_id, host=platform.node())
            return
        if experiment == "contention":
            emit(event="ready", host=platform.node(), connection=connection_id)
            for block, concurrency in enumerate(config["levels"]):
                assert input() == "start"
                await measure_reads(block, concurrency, read_verified)
            assert nc.is_connected and nc.client_id == connection_id
            return
        if experiment == "worker_ordering":
            emit(event="ready", host=platform.node(), connection=connection_id)
            for read_id in config["read_ids"]:
                assert input() == read_id
                try:
                    envelope = await rpc("ReadArtifactRange", rpc_id=read_id, offset=5, length=1)
                except nats.errors.TimeoutError:
                    assert nc.is_connected and nc.client_id == connection_id
                    emit(event="request_timeout", read_id=read_id, connection=nc.client_id)
                    continue
                result = contract.parse("ReadArtifactRangeResponse", envelope["result"])
                availability = wire(result)["availability"]
                if availability == "ARTIFACT_AVAILABILITY_HIDDEN":
                    assert_hidden(result)
                else:
                    verify_range(result, manifest, anchor, 5, 1)
                assert nc.client_id == connection_id
                emit(event="received", read_id=read_id, availability=availability,
                     wire_content_bytes=len(result.content), connection=nc.client_id)
            return
        if caller == "reader":
            first = await verified(1, 1)
            observations = {}
            for phase in ("in_flight", "after"):
                denied = await read(5, 1)
                assert_hidden(denied)
                assert nc.client_id == connection_id
                observations[phase] = dict(requested=[5, 1], wire_content_bytes=len(denied.content),
                                           availability="HIDDEN", connection=nc.client_id)
            emit(event="complete", caller=caller, host=platform.node(), first=first, **observations)
        else:
            reads = [await verified(o, n) for o, n in [(5, 1), (3, 2), (9, 1)]]
            over = await rpc("ReadArtifactRange", offset=3, length=6)
            assert wire(contract.parse("ArtifactError", over["error"]["data"]))["code"] == "ARTIFACT_ERROR_CODE_RANGE_TOO_LARGE"
            emit(event="before_corruption")
            assert input() == "changed"
            changed_manifest = await fetch_manifest()
            changed_reply = await read(5, 1)
            # The faulty store returns bytes and hashes that agree with each other.
            assert sha(changed_reply.content) == changed_manifest.chunk_digests[1]
            for check in (lambda: verify_manifest(changed_manifest, anchor),
                          lambda: verify_range(changed_reply, manifest, anchor, 5, 1)):
                try:
                    check()
                except IntegrityError:
                    continue
                raise AssertionError("changed store accepted")
            emit(event="complete", caller=caller, host=platform.node(), reads=reads, expanded_cap_refused=True,
                 altered_manifest_rejected=True, altered_content_rejected=True,
                 unverified_wire_content_bytes=len(changed_reply.content))
    finally:
        await nc.close()


if __name__ == "__main__":
    asyncio.run(main())
