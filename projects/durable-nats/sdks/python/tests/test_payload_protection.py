"""Conformance and configuration tests for protected payloads."""

from __future__ import annotations

import base64
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import JsonCodec, ProtectedCodec
from durable_nats_sdk.errors import (
    KeyNotFound,
    ProtectionDependencyError,
    UnsupportedEnvelope,
)
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.protection import (
    KEY_ALIAS_HEADER,
    KeyEntry,
    PayloadProtection,
    canonical_decode,
    canonical_encode,
    make_signal_binding,
    seal_protected_value,
)
from durable_nats_sdk.schedules import Schedules
from durable_nats_sdk.wire import Value
from tests._timeouts import HANG_DEADLINE

VECTORS = (
    Path(__file__).resolve().parents[3]
    / "conformance"
    / "payload_protection"
    / "vectors.json"
)
SDK_SRC = Path(__file__).resolve().parents[1] / "src"


def _load_vectors() -> dict[str, Any]:
    return json.loads(VECTORS.read_text())


def _b64(value: str) -> bytes:
    return base64.urlsafe_b64decode(value + "=" * ((4 - len(value) % 4) % 4))


def _wire_nonce(value: Any) -> str:
    envelope = json.loads(_b64(value.data).decode("utf-8"))
    return str(envelope["nonce"])


def protection_config(
    origin: str = "protected-conformance",
    *,
    current: str = "pp-test-a",
) -> PayloadProtection:
    vectors = _load_vectors()
    keys: dict[str, Any] = {}
    for entry in vectors["testMaterial"]["keys"]:
        keys[entry["alias"]] = {
            "encryptionKey": entry["encryptionKey"],
            "fingerprintKey": entry["fingerprintKey"],
            "readOnly": entry["alias"] != current,
        }
    return PayloadProtection({origin: {"current": current, "keys": keys}})


def _codec(
    config: PayloadProtection, origin: str = "protected-conformance"
) -> ProtectedCodec:
    return ProtectedCodec(origin, config)


def _signal_vectors(name: str) -> list[dict[str, Any]]:
    return [row for row in _load_vectors()[name] if row["field"] == "signal"]


def _signal_context(vector: dict[str, Any]) -> dict[str, Any]:
    signal = vector["signal"]
    identity = json.dumps(
        [signal["inbox"], signal["signal"], signal["messageId"]],
        ensure_ascii=False,
        separators=(",", ":"),
    )
    return {
        "promise_id": f"signal:{identity}",
        "field": "signal",
        "signal_binding": make_signal_binding(
            signal["inbox"], signal["signal"], signal["messageId"]
        ),
    }


def _promise_vectors(name: str) -> list[dict[str, Any]]:
    return [row for row in _load_vectors()[name] if row["field"] != "signal"]


@pytest.mark.parametrize(
    "vector", _promise_vectors("positive"), ids=lambda row: row["id"]
)
def test_positive_vectors_open_seal_and_decode(vector: dict[str, Any]) -> None:
    codec = _codec(protection_config())

    opened = codec.open(
        vector["wireValue"],
        promise_id=vector["promiseId"],
        field=vector["field"],
    )

    assert (
        base64.urlsafe_b64encode(opened.plaintext).rstrip(b"=").decode()
        == vector["plaintextBase64"]
    )
    assert base64.urlsafe_b64encode(opened.aad).rstrip(b"=").decode() == vector["aad"]
    assert canonical_decode(opened.plaintext) == vector["value"]

    if vector["alias"] == codec.current_alias:
        sealed = codec.seal_bytes(
            opened.plaintext,
            promise_id=vector["promiseId"],
            field=vector["field"],
            nonce=_b64(vector["nonce"]),
            alias=vector["alias"],
            extra_headers=vector["wireValue"].get("headers"),
        )
    else:
        entry = protection_config().origins[vector["origin"]].keys[vector["alias"]]
        sealed = seal_protected_value(
            plaintext=opened.plaintext,
            origin=vector["origin"],
            promise_id=vector["promiseId"],
            field_name=vector["field"],
            alias=vector["alias"],
            encryption_key=entry.encryption_key,
            nonce=_b64(vector["nonce"]),
            extra_headers=vector["wireValue"].get("headers"),
        )
    assert sealed.value.model_dump_wire() == vector["wireValue"]
    assert sealed.aad == opened.aad
    assert (
        codec.decode(
            vector["wireValue"],
            promise_id=vector["promiseId"],
            field=vector["field"],
        )
        == vector["value"]
    )


@pytest.mark.parametrize(
    "vector", _promise_vectors("negative"), ids=lambda row: row["id"]
)
async def test_negative_vectors_are_typed(vector: dict[str, Any]) -> None:
    if vector.get("operation") == "schedule.create":
        codec = _codec(protection_config())
        with pytest.raises(UnsupportedEnvelope) as caught:
            await Schedules(LocalNetwork(), codec).create(
                "schedule",
                "* * * * *",
                "promise-{{.timestamp}}",
                promise_param={"secret": "value"},
            )
        assert caught.value.reason == "schedule_binding_unsupported"
        return

    config = protection_config()
    keyring = dict(config.origins[vector["origin"]].keys)
    for alias, source in vector.get("useKeyFromAlias", {}).items():
        source_entry = keyring[source]
        keyring[alias] = KeyEntry(
            source_entry.encryption_key,
            source_entry.fingerprint_key,
            keyring[alias].read_only,
        )
    codec = ProtectedCodec(
        vector["origin"],
        PayloadProtection(
            {
                vector["origin"]: {
                    "current": config.origins[vector["origin"]].current,
                    "keys": keyring,
                }
            }
        ),
    )

    with pytest.raises(Exception) as caught:
        codec.decode(
            vector["value"],
            promise_id=vector["promiseId"],
            field=vector["field"],
        )

    assert type(caught.value).__name__ == vector["expectedError"]
    assert caught.value.reason == vector["expectedReason"]
    assert "expectedError" not in str(caught.value)


@pytest.mark.parametrize(
    "vector", _signal_vectors("positive"), ids=lambda row: row["id"]
)
def test_signal_positive_vectors_open_seal_and_decode(
    vector: dict[str, Any],
) -> None:
    codec = _codec(protection_config())
    context = _signal_context(vector)

    opened = codec.open(vector["wireValue"], **context)

    assert (
        base64.urlsafe_b64encode(opened.plaintext).rstrip(b"=").decode()
        == vector["plaintextBase64"]
    )
    assert base64.urlsafe_b64encode(opened.aad).rstrip(b"=").decode() == vector["aad"]
    assert canonical_decode(opened.plaintext) == vector["value"]

    sealed = codec.encode(vector["value"], **context)
    assert sealed.model_dump_wire() == vector["wireValue"]
    assert vector["nonceDerivation"] == "synthetic-v1"
    assert codec.decode(vector["wireValue"], **context) == vector["value"]


def test_signal_nonce_is_stable_for_one_send_and_changes_with_message_id() -> None:
    codec = _codec(protection_config())
    payload = {"token": "secret"}

    def send(message_id: str) -> Any:
        return codec.encode(
            payload,
            promise_id="signal-context",
            field="signal",
            signal_binding=make_signal_binding("inbox", "approval", message_id),
        )

    first = send("m-1")
    retry = send("m-1")
    other_message = send("m-2")

    assert _wire_nonce(first) == _wire_nonce(retry)
    assert _wire_nonce(other_message) != _wire_nonce(first)


def test_promise_nonces_remain_random_for_identical_values() -> None:
    codec = _codec(protection_config())

    first = codec.encode({"same": "value"}, promise_id="run", field="value")
    second = codec.encode({"same": "value"}, promise_id="run", field="value")

    assert _wire_nonce(first) != _wire_nonce(second)


@pytest.mark.parametrize(
    "vector", _signal_vectors("negative"), ids=lambda row: row["id"]
)
def test_signal_negative_vectors_are_typed(vector: dict[str, Any]) -> None:
    codec = _codec(protection_config())
    context = _signal_context(vector)

    with pytest.raises(Exception) as caught:
        codec.decode(vector["value"], **context)

    assert type(caught.value).__name__ == vector["expectedError"]
    assert caught.value.reason == vector["expectedReason"]


def test_signal_vector_coverage() -> None:
    vectors = _load_vectors()
    positive = {row["id"] for row in vectors["positive"]}
    negative = {row["id"] for row in vectors["negative"]}

    assert "signal-result" in positive
    assert {
        "signal-message-id-swapped",
        "signal-inbox-swapped",
        "signal-name-swapped",
        "signal-opened-as-promise-value",
        "promise-value-opened-as-signal",
    } <= negative


def test_signal_field_requires_a_signal_binding() -> None:
    codec = _codec(protection_config())

    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.encode({"secret": "value"}, promise_id="signal-context", field="signal")

    assert caught.value.reason == "invalid_field"


def test_promise_field_rejects_a_signal_binding() -> None:
    codec = _codec(protection_config())
    binding = make_signal_binding("inbox", "approval", "message")

    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.encode(
            {"secret": "value"},
            promise_id="run",
            field="value",
            signal_binding=binding,
        )

    assert caught.value.reason == "invalid_field"


@pytest.mark.parametrize(
    "vector", _load_vectors()["fingerprints"], ids=lambda row: row["id"]
)
def test_fingerprint_vectors(vector: dict[str, Any]) -> None:
    codec = _codec(protection_config())

    assert (
        base64.urlsafe_b64encode(canonical_encode(vector["arguments"]))
        .rstrip(b"=")
        .decode()
        == vector["canonicalArgumentEncoding"]
    )
    assert (
        codec.fingerprint(vector["arguments"], alias=vector["alias"])
        == vector["expectedFingerprint"]
    )
    assert codec.verify_fingerprint(vector["expectedFingerprint"], vector["arguments"])


@pytest.mark.parametrize(
    "vector", _load_vectors()["invalidFingerprints"], ids=lambda row: row["id"]
)
def test_invalid_fingerprint_vectors(vector: dict[str, Any]) -> None:
    codec = _codec(protection_config())

    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.verify_fingerprint(vector["value"], {})

    assert caught.value.reason == vector["expectedReason"]


def test_clear_codec_refuses_protected_values() -> None:
    config = protection_config()
    codec = _codec(config)
    protected = codec.encode({"secret": "value"}, promise_id="run", field="value")

    with pytest.raises(UnsupportedEnvelope) as caught:
        JsonCodec().decode(protected)

    assert caught.value.reason == "protection_not_configured"


def test_keyring_validation_and_redaction() -> None:
    key = b"k" * 32
    with pytest.raises(ValueError):
        PayloadProtection(
            {
                "orders": {
                    "current": "a",
                    "keys": {
                        "a": {"encryptionKey": key, "fingerprintKey": key},
                        "b": {
                            "encryptionKey": key,
                            "fingerprintKey": key,
                            "readOnly": True,
                        },
                    },
                }
            }
        )

    config = protection_config()
    rendered = repr(config)
    assert "encryptionKey" not in rendered
    assert "fingerprintKey" not in rendered
    assert "protected-conformance" in rendered


def test_base_sdk_imports_without_cryptography() -> None:
    script = """
import sys
sys.modules["cryptography"] = None
import durable_nats_sdk
from durable_nats_sdk.codec import JsonCodec
codec = JsonCodec()
assert codec.decode(codec.encode({"ok": True})) == {"ok": True}
"""
    env = dict(os.environ)
    env["PYTHONPATH"] = str(SDK_SRC)
    done = subprocess.run(
        [sys.executable, "-c", script],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stderr


def test_missing_cryptography_names_the_extra(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setitem(sys.modules, "cryptography", None)
    monkeypatch.setitem(
        sys.modules, "cryptography.hazmat.primitives.ciphers.aead", None
    )

    with pytest.raises(ProtectionDependencyError) as caught:
        _codec(protection_config())

    assert "protection" in str(caught.value)
    assert "cryptography" in str(caught.value)


def _entry(
    encryption: int, fingerprint: int, read_only: bool = False
) -> dict[str, Any]:
    return {
        "encryptionKey": bytes([encryption]) * 32,
        "fingerprintKey": bytes([fingerprint]) * 32,
        "readOnly": read_only,
    }


def _multi_origin_config(*, failure_stacks: bool = False) -> PayloadProtection:
    return PayloadProtection(
        {
            "orders": {
                "current": "k2",
                "keys": {
                    "k1": _entry(1, 2, read_only=True),
                    "k2": _entry(3, 4),
                },
            },
            "other": {
                "current": "k2",
                "keys": {"k2": _entry(5, 6)},
            },
        },
        failure_stacks=failure_stacks,
    )


def test_canonical_integral_numbers_decode_as_python_integers() -> None:
    for value in (0, 2, -7, 2**53 - 1):
        decoded = canonical_decode(canonical_encode(value))
        assert decoded == value
        assert isinstance(decoded, int)

    integral_float = canonical_decode(canonical_encode(2.0))
    assert integral_float == 2
    assert isinstance(integral_float, int)

    fractional = canonical_decode(canonical_encode(2.5))
    assert fractional == 2.5
    assert isinstance(fractional, float)


def test_key_entry_rejects_non_byte_key_material() -> None:
    valid = bytes(range(32))

    with pytest.raises(ValueError):
        KeyEntry(32, valid)

    with pytest.raises(ValueError):
        KeyEntry(valid, 32)

    entry = KeyEntry(bytearray(valid), memoryview(bytes(range(32, 64))))
    assert entry.encryption_key == valid
    assert entry.fingerprint_key == bytes(range(32, 64))


def test_text_keys_are_length_checked_after_base64url_decoding() -> None:
    def encoded(raw: bytes) -> str:
        return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()

    encryption = encoded(bytes(range(32)))
    fingerprint = encoded(bytes(range(32, 64)))
    config = PayloadProtection.from_mapping(
        {
            "origins": {
                "orders": {
                    "current": "k1",
                    "keys": {
                        "k1": {
                            "encryptionKey": encryption,
                            "fingerprintKey": fingerprint,
                        }
                    },
                }
            }
        }
    )
    entry = config.origins["orders"].keys["k1"]
    assert entry.encryption_key == bytes(range(32))
    assert entry.fingerprint_key == bytes(range(32, 64))

    short = encoded(bytes(24))
    assert len(short) == 32
    with pytest.raises(ValueError, match="exactly 32 bytes"):
        PayloadProtection.from_mapping(
            {
                "origins": {
                    "orders": {
                        "current": "k1",
                        "keys": {
                            "k1": {
                                "encryptionKey": encryption,
                                "fingerprintKey": short,
                            }
                        },
                    }
                }
            }
        )


def test_compensation_retry_tag_max_attempts_uses_safe_integer_bound() -> None:
    codec = ProtectedCodec("protected-conformance", protection_config())

    def retry_tag(max_attempts: object) -> str:
        return json.dumps(
            {
                "maxAttempts": max_attempts,
                "baseDelayMs": 0,
                "maxDelayMs": 1,
                "multiplier": 1,
                "jitter": False,
            },
            separators=(",", ":"),
        )

    codec.validate_tags(
        {
            "workflow:compensation": "true",
            "workflow:compensation-action": "compensation-action-v1:abc",
            "workflow:compensation-idempotent": "false",
            "workflow:compensation-retry": retry_tag(2**53 - 1),
        }
    )
    codec.validate_tags({"workflow:compensation-retry": retry_tag("infinity")})

    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.validate_tags({"workflow:compensation-retry": retry_tag(2**53)})
    assert caught.value.reason == "forbidden_clear_metadata"


def test_envelope_version_is_bounded_before_integer_conversion() -> None:
    codec = ProtectedCodec("orders", _multi_origin_config())
    oversized = "1" * 5000
    envelope = (
        f'{{"v":{oversized},"alg":"A256GCM","nonce":"","ciphertext":"","tag":""}}'
    ).encode()
    value = Value(
        headers={KEY_ALIAS_HEADER: "k2"},
        data=base64.urlsafe_b64encode(envelope).rstrip(b"=").decode(),
    )

    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.decode(value, promise_id="run", field="value")

    assert caught.value.reason == "malformed_envelope"

    unsupported = b'{"v":2,"alg":"A256GCM","nonce":"","ciphertext":"","tag":""}'
    unsupported_value = Value(
        headers={KEY_ALIAS_HEADER: "k2"},
        data=base64.urlsafe_b64encode(unsupported).rstrip(b"=").decode(),
    )
    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.decode(unsupported_value, promise_id="run", field="value")
    assert caught.value.reason == "unsupported_version"


def test_codec_rejects_origin_overrides_that_differ_from_configuration() -> None:
    codec = ProtectedCodec("orders", _multi_origin_config())
    sealed = codec.encode(
        {"secret": "value"}, promise_id="run", field="value", origin="orders"
    )

    assert codec.decode(sealed, promise_id="run", field="value") == {"secret": "value"}
    assert codec.decode(sealed, promise_id="run", field="value", origin="orders") == {
        "secret": "value"
    }

    for operation in (
        lambda: codec.encode(
            {"secret": "value"}, promise_id="run", field="value", origin="other"
        ),
        lambda: codec.decode(sealed, promise_id="run", field="value", origin="other"),
        lambda: codec.open(sealed, promise_id="run", field="value", origin="other"),
        lambda: codec.seal_bytes(
            b"plaintext",
            promise_id="run",
            field="value",
            nonce=bytes(12),
            origin="other",
        ),
    ):
        with pytest.raises(UnsupportedEnvelope) as caught:
            operation()
        assert caught.value.reason == "invalid_value"


def test_structured_failure_stacks_follow_the_configuration() -> None:
    failure = {
        "name": "OuterError",
        "message": "outer",
        "stack": "outer stack",
        "cause": {
            "name": "InnerError",
            "message": "inner",
            "stack": "inner stack",
        },
    }
    without_stacks = ProtectedCodec(
        "orders", _multi_origin_config(failure_stacks=False)
    )
    decoded = without_stacks.decode(
        without_stacks.encode_failure(failure, promise_id="run", field="value"),
        promise_id="run",
        field="value",
        outcome="rejected",
    )
    assert decoded == {
        "name": "OuterError",
        "message": "outer",
        "cause": {"name": "InnerError", "message": "inner"},
    }

    with_stacks = ProtectedCodec("orders", _multi_origin_config(failure_stacks=True))
    decoded = with_stacks.decode(
        with_stacks.encode_failure(failure, promise_id="run", field="value"),
        promise_id="run",
        field="value",
        outcome="rejected",
    )
    assert decoded == failure


def test_read_only_alias_cannot_seal_new_values() -> None:
    codec = ProtectedCodec("orders", _multi_origin_config())

    with pytest.raises(KeyNotFound):
        codec.seal_bytes(
            b"plaintext",
            promise_id="run",
            field="value",
            nonce=bytes(12),
            alias="k1",
        )

    sealed = codec.seal_bytes(
        b"plaintext", promise_id="run", field="value", nonce=bytes(12)
    )
    assert sealed.value.headers is not None
    assert sealed.value.headers[KEY_ALIAS_HEADER] == "k2"


def test_param_sealing_rejects_error_metadata() -> None:
    codec = ProtectedCodec("orders", _multi_origin_config())

    with pytest.raises(UnsupportedEnvelope) as caught:
        codec.seal_bytes(
            b"plaintext",
            promise_id="run",
            field="param",
            nonce=bytes(12),
            extra_headers={"workflow:error": "application"},
        )
    assert caught.value.reason == "forbidden_clear_metadata"

    sealed = codec.seal_bytes(
        b"plaintext",
        promise_id="run",
        field="value",
        nonce=bytes(12),
        extra_headers={"workflow:error": "application"},
    )
    assert sealed.value.headers is not None
    assert sealed.value.headers["workflow:error"] == "application"


def _execute_message(task_id: str) -> bytes:
    return json.dumps(
        {
            "kind": "execute",
            "head": {"serverUrl": ""},
            "data": {"task": {"id": task_id, "version": 0}},
        }
    ).encode()


async def test_protected_workflow_integer_argument_supports_range() -> None:
    async with Client.local(
        group="orders", payload_protection=_multi_origin_config()
    ) as client:

        def workflow(ctx: Any, n: int) -> list[int]:
            return list(range(n))

        worker = client.worker()
        worker.register("workflow", workflow)
        await client.workflows.start("run-int", "workflow", [2])

        await worker._handle_message(_execute_message("run-int"))

        assert await client.promises.handle("run-int").result(timeout=HANG_DEADLINE) == [0, 1]

    async with Client.local(
        group="orders", payload_protection=_multi_origin_config()
    ) as client:

        def echo(ctx: Any, n: float) -> float:
            return n

        worker = client.worker()
        worker.register("echo", echo)
        await client.workflows.start("run-float", "echo", [2.5])

        await worker._handle_message(_execute_message("run-float"))

        result = await client.promises.handle("run-float").result(timeout=HANG_DEADLINE)
        assert result == 2.5
        assert isinstance(result, float)
