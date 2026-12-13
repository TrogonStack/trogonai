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

from durable_nats_sdk.codec import JsonCodec, ProtectedCodec
from durable_nats_sdk.errors import (
    AuthenticationFailed,
    KeyNotFound,
    ProtectionDependencyError,
    UnsupportedEnvelope,
)
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.protection import (
    KeyEntry,
    PayloadProtection,
    canonical_decode,
    canonical_encode,
    make_signal_binding,
)
from durable_nats_sdk.schedules import Schedules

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
    return PayloadProtection(
        {origin: {"current": current, "keys": keys}}
    )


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


@pytest.mark.parametrize("vector", _promise_vectors("positive"), ids=lambda row: row["id"])
def test_positive_vectors_open_seal_and_decode(vector: dict[str, Any]) -> None:
    codec = _codec(protection_config())

    opened = codec.open(
        vector["wireValue"],
        promise_id=vector["promiseId"],
        field=vector["field"],
    )

    assert base64.urlsafe_b64encode(opened.plaintext).rstrip(b"=").decode() == vector[
        "plaintextBase64"
    ]
    assert base64.urlsafe_b64encode(opened.aad).rstrip(b"=").decode() == vector["aad"]
    assert canonical_decode(opened.plaintext) == vector["value"]

    sealed = codec.seal_bytes(
        opened.plaintext,
        promise_id=vector["promiseId"],
        field=vector["field"],
        nonce=_b64(vector["nonce"]),
        alias=vector["alias"],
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


@pytest.mark.parametrize("vector", _promise_vectors("negative"), ids=lambda row: row["id"])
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


@pytest.mark.parametrize("vector", _signal_vectors("positive"), ids=lambda row: row["id"])
def test_signal_positive_vectors_open_seal_and_decode(
    vector: dict[str, Any],
) -> None:
    codec = _codec(protection_config())
    context = _signal_context(vector)

    opened = codec.open(vector["wireValue"], **context)

    assert base64.urlsafe_b64encode(opened.plaintext).rstrip(b"=").decode() == vector[
        "plaintextBase64"
    ]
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


@pytest.mark.parametrize("vector", _signal_vectors("negative"), ids=lambda row: row["id"])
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
        codec.encode(
            {"secret": "value"}, promise_id="signal-context", field="signal"
        )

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
    assert codec.fingerprint(vector["arguments"], alias=vector["alias"]) == vector[
        "expectedFingerprint"
    ]
    assert codec.verify_fingerprint(
        vector["expectedFingerprint"], vector["arguments"]
    )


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
    protected = codec.encode(
        {"secret": "value"}, promise_id="run", field="value"
    )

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
