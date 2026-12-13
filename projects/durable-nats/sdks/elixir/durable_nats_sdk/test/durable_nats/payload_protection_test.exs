defmodule DurableNats.PayloadProtectionTest.CauseError do
  @moduledoc false
  defexception [:message, :cause]
end

defmodule DurableNats.PayloadProtectionTest do
  use ExUnit.Case, async: true

  alias DurableNats.{
    AuthenticationFailed,
    Client,
    Codec,
    KeyNotFound,
    PayloadProtection,
    ProtectedCodec,
    UnsupportedEnvelope
  }

  alias DurableNats.Protection.{
    Canonical,
    Envelope,
    KeyEntry,
    OriginProtection
  }

  @vectors Path.expand(
             "../../../../../conformance/payload_protection/vectors.json",
             __DIR__
           )
           |> File.read!()
           |> Jason.decode!()

  @origin @vectors["envelope"] && "protected-conformance"

  defp test_keys do
    Map.new(@vectors["testMaterial"]["keys"], fn entry ->
      {entry["alias"],
       %{
         "encryptionKey" => entry["encryptionKey"],
         "fingerprintKey" => entry["fingerprintKey"],
         "readOnly" => entry["alias"] != "pp-test-a"
       }}
    end)
  end

  defp protection(current \\ "pp-test-a", keys \\ nil) do
    PayloadProtection.new(%{
      @origin => %{
        "current" => current,
        "keys" => keys || test_keys()
      }
    })
  end

  defp codec(config \\ nil), do: ProtectedCodec.new(@origin, config || protection())

  defp decode_b64(value), do: Base.url_decode64!(value, padding: false)

  defp signal_context(vector) do
    %{"inbox" => inbox, "signal" => signal, "messageId" => message_id} =
      vector["signal"]

    identity =
      "signal:" <>
        Jason.encode!([inbox, signal, message_id])

    {
      identity,
      Envelope.make_signal_binding(inbox, signal, message_id)
    }
  end

  defp wire_json(%{headers: headers, data: data}), do: %{"headers" => headers, "data" => data}
  defp wire_json(%{"headers" => _headers, "data" => _data} = value), do: value

  defp assert_typed(expected_type, expected_reason, fun) do
    module =
      case expected_type do
        "KeyNotFound" -> KeyNotFound
        "AuthenticationFailed" -> AuthenticationFailed
        "UnsupportedEnvelope" -> UnsupportedEnvelope
      end

    error = assert_raise module, fun
    assert to_string(error.reason) == expected_reason
    error
  end

  for vector <- @vectors["positive"], vector["field"] != "signal" do
    @vector vector

    test "positive vector #{@vector["id"]} opens, decodes, and reseals exactly" do
      vector = @vector
      codec = codec()

      opened =
        ProtectedCodec.open(codec, vector["wireValue"],
          promise_id: vector["promiseId"],
          field: vector["field"]
        )

      assert Base.url_encode64(opened.plaintext, padding: false) ==
               vector["plaintextBase64"]

      assert Base.url_encode64(opened.aad, padding: false) == vector["aad"]
      assert {:ok, decoded} = Canonical.decode(opened.plaintext)
      assert decoded == vector["value"]

      sealed =
        ProtectedCodec.seal_bytes(codec, opened.plaintext,
          promise_id: vector["promiseId"],
          field: vector["field"],
          nonce: decode_b64(vector["nonce"]),
          alias: vector["alias"],
          extra_headers: vector["wireValue"]["headers"]
        )

      assert wire_json(sealed.value) == vector["wireValue"]
      assert sealed.aad == opened.aad

      assert ProtectedCodec.decode(codec, vector["wireValue"],
               promise_id: vector["promiseId"],
               field: vector["field"]
             ) == vector["value"]
    end
  end

  for vector <- @vectors["positive"], vector["field"] == "signal" do
    @vector vector

    test "signal vector #{@vector["id"]} seals through the normal signal path" do
      vector = @vector
      codec = codec()
      {identity, binding} = signal_context(vector)

      opened =
        ProtectedCodec.open(codec, vector["wireValue"],
          promise_id: identity,
          field: "signal",
          signal_binding: binding
        )

      assert Base.url_encode64(opened.plaintext, padding: false) ==
               vector["plaintextBase64"]

      assert Base.url_encode64(opened.aad, padding: false) == vector["aad"]
      assert {:ok, decoded} = Canonical.decode(opened.plaintext)
      assert decoded == vector["value"]
      assert vector["nonceDerivation"] == "synthetic-v1"

      sealed =
        ProtectedCodec.encode(codec, vector["value"],
          promise_id: identity,
          field: "signal",
          signal_binding: binding
        )

      assert wire_json(sealed) == vector["wireValue"]
      assert decode_b64(vector["nonce"]) == decode_b64(vector["envelope"]["nonce"])

      assert ProtectedCodec.decode(codec, vector["wireValue"],
               promise_id: identity,
               field: "signal",
               signal_binding: binding
             ) == vector["value"]
    end
  end

  for vector <- @vectors["negative"] do
    @vector vector

    test "negative vector #{@vector["id"]} returns its typed error" do
      vector = @vector

      if vector["operation"] == "schedule.create" do
        config = protection()

        client = %Client{
          origin: @origin,
          payload_protection: config,
          transport: fn _kind, _data -> raise "protected schedule must not write" end
        }

        assert {:error, %UnsupportedEnvelope{reason: :schedule_binding_unsupported}} =
                 Client.create_schedule(
                   client,
                   "schedule",
                   "* * * * *",
                   "promise-{{.timestamp}}",
                   60_000,
                   promise_param: %{"secret" => "value"}
                 )
      else
        config = protection_for_negative(vector)
        codec = codec(config)

        {promise_id, binding} =
          if vector["field"] == "signal" do
            signal_context(vector)
          else
            {vector["promiseId"], nil}
          end

        assert_typed(vector["expectedError"], vector["expectedReason"], fn ->
          ProtectedCodec.decode(codec, vector["value"],
            promise_id: promise_id,
            field: vector["field"],
            signal_binding: binding
          )
        end)
      end
    end
  end

  for vector <- @vectors["fingerprints"] do
    @vector vector

    test "fingerprint vector #{@vector["id"]}" do
      vector = @vector
      codec = codec()

      assert Base.url_encode64(Canonical.encode(vector["arguments"]), padding: false) ==
               vector["canonicalArgumentEncoding"]

      fingerprint =
        ProtectedCodec.fingerprint(codec, vector["arguments"], vector["alias"])

      assert fingerprint == vector["expectedFingerprint"]
      assert ProtectedCodec.verify_fingerprint(codec, fingerprint, vector["arguments"])
    end
  end

  for vector <- @vectors["invalidFingerprints"] do
    @vector vector

    test "invalid fingerprint #{@vector["id"]}" do
      assert_typed(@vector["expectedError"], @vector["expectedReason"], fn ->
        ProtectedCodec.verify_fingerprint(codec(), @vector["value"], %{})
      end)
    end
  end

  test "signal nonce is stable per logical send and changes with message id" do
    codec = codec()
    payload = %{"token" => "secret"}

    first = signal_encode(codec, "m-1", payload)
    retry = signal_encode(codec, "m-1", payload)
    other = signal_encode(codec, "m-2", payload)

    assert wire_json(first) == wire_json(retry)
    assert envelope_nonce(first) == envelope_nonce(retry)
    refute envelope_nonce(other) == envelope_nonce(first)
  end

  test "a signal retry across key rotation produces a different payload" do
    keys =
      Map.new(test_keys(), fn {alias, entry} ->
        {alias, Map.put(entry, "readOnly", alias != "pp-test.b")}
      end)

    codec_a = codec()
    codec_b = codec(protection("pp-test.b", keys))
    payload = %{"token" => "secret"}

    first = signal_encode(codec_a, "m-1", payload)
    rotated = signal_encode(codec_b, "m-1", payload)

    refute envelope_nonce(first) == envelope_nonce(rotated)
    refute wire_json(first) == wire_json(rotated)
  end

  test "promise nonces stay random for identical values" do
    codec = codec()

    first =
      ProtectedCodec.encode(codec, %{"same" => "value"},
        promise_id: "run",
        field: "value",
        outcome: "resolved"
      )

    second =
      ProtectedCodec.encode(codec, %{"same" => "value"},
        promise_id: "run",
        field: "value",
        outcome: "resolved"
      )

    refute envelope_nonce(first) == envelope_nonce(second)
  end

  test "high-level codec preserves empty and null application values" do
    codec = codec()

    for value <- [nil, "", [], %{}] do
      encoded =
        ProtectedCodec.encode(codec, value,
          promise_id: "empty-values",
          field: "value",
          outcome: "resolved"
        )

      assert ProtectedCodec.decode(codec, encoded,
               promise_id: "empty-values",
               field: "value",
               outcome: "resolved"
             ) == value
    end

    assert Canonical.encode([]) == <<0x05, 0::unsigned-big-32>>
    assert Canonical.encode(%{}) == <<0x06, 0::unsigned-big-32>>
  end

  test "signal field requires binding and promise fields reject it" do
    codec = codec()
    binding = Envelope.make_signal_binding("inbox", "approval", "message")

    assert_typed("UnsupportedEnvelope", "invalid_field", fn ->
      ProtectedCodec.encode(codec, %{"secret" => "value"},
        promise_id: "signal-context",
        field: "signal"
      )
    end)

    assert_typed("UnsupportedEnvelope", "invalid_field", fn ->
      ProtectedCodec.encode(codec, %{"secret" => "value"},
        promise_id: "run",
        field: "value",
        signal_binding: binding
      )
    end)
  end

  test "clear codec refuses a protected value" do
    protected =
      ProtectedCodec.encode(codec(), %{"secret" => "value"},
        promise_id: "run",
        field: "value",
        outcome: "resolved"
      )

    assert_typed("UnsupportedEnvelope", "protection_not_configured", fn ->
      Codec.decode(protected)
    end)
  end

  test "key material is absent from inspect output" do
    rendered = inspect(protection())
    refute rendered =~ "encryptionKey"
    refute rendered =~ "fingerprintKey"
    refute rendered =~ Base.url_encode64(:binary.copy(<<1>>, 32), padding: false)
  end

  test "invalid keyring configurations are rejected" do
    key = {:binary, :binary.copy(<<7>>, 32)}

    assert_raise ArgumentError, fn ->
      PayloadProtection.new(%{
        @origin => %{
          "current" => "a",
          "keys" => %{
            "a" => %{"encryptionKey" => key, "fingerprintKey" => key}
          }
        }
      })
    end

    assert_raise ArgumentError, fn ->
      OriginProtection.new("a", %{
        "a" => KeyEntry.new(%{"encryptionKey" => key, "fingerprintKey" => key})
      })
    end
  end

  test "key text is canonical base64url for exactly 32 decoded bytes" do
    valid_a = Base.url_encode64(:binary.copy(<<1>>, 32), padding: false)
    valid_b = Base.url_encode64(:binary.copy(<<2>>, 32), padding: false)

    entry =
      KeyEntry.new(%{
        "encryptionKey" => valid_a,
        "fingerprintKey" => valid_b,
        "readOnly" => false
      })

    assert entry.encryption_key == :binary.copy(<<1>>, 32)
    assert entry.fingerprint_key == :binary.copy(<<2>>, 32)
  end

  test "key text that decodes to 31, 33, or zero bytes is rejected" do
    valid = Base.url_encode64(:binary.copy(<<2>>, 32), padding: false)

    for size <- [0, 31, 33] do
      key = Base.url_encode64(:binary.copy(<<1>>, size), padding: false)

      assert_raise ArgumentError, fn ->
        KeyEntry.new(%{"encryptionKey" => key, "fingerprintKey" => valid})
      end

      assert_raise ArgumentError, fn ->
        KeyEntry.new(%{"encryptionKey" => valid, "fingerprintKey" => key})
      end
    end
  end

  test "key text must be canonical base64url without padding" do
    valid = Base.url_encode64(:binary.copy(<<2>>, 32), padding: false)
    canonical_zeroes = Base.url_encode64(:binary.copy(<<0>>, 32), padding: false)

    non_canonical_zeroes =
      binary_part(canonical_zeroes, 0, byte_size(canonical_zeroes) - 1) <> "B"

    for key <- [
          "not+base64url",
          "has=padding",
          "A",
          "contains space ",
          non_canonical_zeroes
        ] do
      assert_raise ArgumentError, fn ->
        KeyEntry.new(%{"encryptionKey" => key, "fingerprintKey" => valid})
      end
    end
  end

  test "a raw 32-byte binary is not accepted as string key text" do
    valid = Base.url_encode64(:binary.copy(<<2>>, 32), padding: false)

    for raw <- [:binary.copy(<<7>>, 32), String.duplicate("A", 32)] do
      assert_raise ArgumentError, fn ->
        KeyEntry.new(%{"encryptionKey" => raw, "fingerprintKey" => valid})
      end
    end
  end

  test "explicit binary key material is exactly 32 bytes" do
    encryption = :binary.copy(<<1>>, 32)
    fingerprint = :binary.copy(<<2>>, 32)

    entry =
      KeyEntry.new(%{
        "encryptionKey" => {:binary, encryption},
        "fingerprintKey" => {:binary, fingerprint},
        "readOnly" => false
      })

    assert entry.encryption_key == encryption
    assert entry.fingerprint_key == fingerprint

    for size <- [0, 31, 33] do
      assert_raise ArgumentError, fn ->
        KeyEntry.new(%{
          "encryptionKey" => {:binary, :binary.copy(<<1>>, size)},
          "fingerprintKey" => {:binary, fingerprint}
        })
      end
    end
  end

  test "failure stacks are stripped from caller supplied objects and nested causes" do
    failure = %{
      "name" => "OuterError",
      "message" => "outer",
      "stack" => "outer stack",
      "cause" => %{
        "name" => "InnerError",
        "message" => "inner",
        "stack" => "inner stack",
        "cause" => %{
          "name" => "DeepError",
          "message" => "deep",
          "stack" => "deep stack"
        }
      }
    }

    stripped = %{
      "name" => "OuterError",
      "message" => "outer",
      "cause" => %{
        "name" => "InnerError",
        "message" => "inner",
        "cause" => %{"name" => "DeepError", "message" => "deep"}
      }
    }

    assert ProtectedCodec.failure_object(failure, false, []) == stripped
    assert ProtectedCodec.failure_object(failure, true, []) == failure

    codec = codec()

    sealed =
      ProtectedCodec.encode_failure(codec, failure,
        promise_id: "run",
        field: :value,
        outcome: "rejected"
      )

    assert sealed.headers == %{
             "durable-nats:key-alias" => "pp-test-a",
             "workflow:error" => "application"
           }

    assert ProtectedCodec.decode(codec, sealed,
             promise_id: "run",
             field: :value,
             outcome: "rejected"
           ) == stripped
  end

  test "an exception cause is encoded as a nested failure object" do
    exception = %DurableNats.PayloadProtectionTest.CauseError{
      message: "outer",
      cause: %DurableNats.PayloadProtectionTest.CauseError{message: "inner"}
    }

    logical = ProtectedCodec.failure_object(exception, false, [])

    assert logical == %{
             "name" => "CauseError",
             "message" => "outer",
             "cause" => %{"name" => "CauseError", "message" => "inner"}
           }

    codec = codec()

    sealed =
      ProtectedCodec.encode_failure(codec, exception,
        promise_id: "run",
        field: :value,
        outcome: "rejected"
      )

    assert sealed.headers == %{
             "durable-nats:key-alias" => "pp-test-a",
             "workflow:error" => "application"
           }

    assert ProtectedCodec.decode(codec, sealed,
             promise_id: "run",
             field: :value,
             outcome: "rejected"
           ) == logical
  end

  defp protection_for_negative(vector) do
    keys =
      Enum.reduce(vector["useKeyFromAlias"] || %{}, test_keys(), fn {alias, source}, acc ->
        source_entry = test_keys()[source]
        target_entry = acc[alias]

        Map.put(acc, alias, %{
          "encryptionKey" => source_entry["encryptionKey"],
          "fingerprintKey" => source_entry["fingerprintKey"],
          "readOnly" => target_entry["readOnly"]
        })
      end)

    protection("pp-test-a", keys)
  end

  defp signal_encode(codec, message_id, payload) do
    binding = Envelope.make_signal_binding("inbox", "approval", message_id)

    ProtectedCodec.encode(codec, payload,
      promise_id: "signal-context",
      field: "signal",
      signal_binding: binding
    )
  end

  defp envelope_nonce(%{data: data}) do
    %{"nonce" => nonce} = data |> decode_b64() |> Jason.decode!()
    nonce
  end
end
