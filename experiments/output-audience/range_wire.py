"""ProtoJSON payloads for the experimental session artifact JSON-RPC binding."""
import hashlib
import json
from pathlib import Path

from google.protobuf import descriptor_pb2, descriptor_pool, json_format, message_factory

PACKAGE = "trogonai.session.sessions.artifacts.v1alpha1."
METHODS = {"ReadArtifactRange": "read_artifact_range", "GetChunkManifest": "get_chunk_manifest"}


class Contract:
    def __init__(self, descriptor):
        self.pool = descriptor_pool.DescriptorPool()
        files = descriptor_pb2.FileDescriptorSet.FromString(Path(descriptor).read_bytes())
        for schema in files.file:
            self.pool.Add(schema)

    def message(self, name, **fields):
        descriptor = self.pool.FindMessageTypeByName(PACKAGE + name)
        return message_factory.GetMessageClass(descriptor)(**fields)

    def parse(self, name, value):
        message = json_format.ParseDict(value, self.message(name), descriptor_pool=self.pool)
        if not message.IsInitialized():
            raise ValueError(f"missing fields in {name}")
        return message


def wire(message):
    if not message.IsInitialized():
        raise ValueError("incomplete protobuf message")
    return json_format.MessageToDict(message)


def encode(value):
    return json.dumps(value, separators=(",", ":")).encode()


def subject(tenant, caller, method):
    return f"{tenant}.session.v1.caller.agent.{caller}.{METHODS[method]}"


def sha(data):
    return hashlib.sha256(data).digest()


class IntegrityError(ValueError):
    pass


def verify_manifest(manifest, anchor):
    size, chunk = anchor["size"], anchor["chunk"]
    if (manifest.artifact_id != anchor["artifact"] or manifest.algorithm != "sha256"
            or manifest.size_bytes != size or manifest.chunk_size_bytes != chunk
            or len(manifest.chunk_digests) != (size + chunk - 1) // chunk
            or any(len(d) != 32 for d in manifest.chunk_digests)
            or sha(b"".join(manifest.chunk_digests)).hex() != anchor["root"]):
        raise IntegrityError("manifest disagrees with recording")


def verify_range(reply, manifest, anchor, offset, length):
    verify_manifest(manifest, anchor)
    chunk, size = anchor["chunk"], anchor["size"]
    start = offset // chunk * chunk
    stop = min(size, ((offset + length + chunk - 1) // chunk) * chunk)
    if (reply.artifact_id != anchor["artifact"] or reply.availability != 1 or reply.verifiability != 1
            or reply.size_bytes != size or reply.offset != start or len(reply.content) != stop - start):
        raise IntegrityError("unexpected range geometry or availability")
    for pos in range(start, stop, chunk):
        data = reply.content[pos - start:pos - start + chunk]
        if sha(data) != manifest.chunk_digests[pos // chunk]:
            raise IntegrityError("served bytes disagree with recorded manifest")
