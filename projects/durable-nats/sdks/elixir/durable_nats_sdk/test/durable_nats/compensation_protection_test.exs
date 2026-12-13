defmodule DurableNats.CompensationProtectionTest do
  use ExUnit.Case, async: false

  alias DurableNats.{
    AuthenticationFailed,
    Client,
    Codec,
    Compensation,
    Context,
    KeyNotFound,
    Local,
    PayloadProtection,
    UnsupportedEnvelope
  }

  alias DurableNats.Protection.{Canonical, Envelope, KeyEntry}

  @origin "compensation-protection-test"
  @evidence_max_bytes 2048

  defp key(byte), do: :binary.copy(<<byte>>, 32)
  defp key_material(byte), do: {:binary, key(byte)}

  defp protection do
    PayloadProtection.new(%{
      @origin => %{
        "current" => "k1",
        "keys" => %{
          "k1" =>
            KeyEntry.new(%{
              encryptionKey: key_material(1),
              fingerprintKey: key_material(2),
              readOnly: false
            })
        }
      }
    })
  end

  defp foreign_protection do
    PayloadProtection.new(%{
      @origin => %{
        "current" => "k2",
        "keys" => %{
          "k2" =>
            KeyEntry.new(%{
              encryptionKey: key_material(3),
              fingerprintKey: key_material(4),
              readOnly: false
            })
        }
      }
    })
  end

  defp origin_protection, do: PayloadProtection.for_origin(protection(), @origin)

  defp tag_opts, do: [origin: @origin, keyring: origin_protection()]

  defp codec_opts(extra) do
    Codec.context_opts(%{origin: @origin, payload_protection: protection()}, extra)
  end

  defp retry_json(overrides \\ %{}) do
    %{
      "maxAttempts" => 3,
      "baseDelayMs" => 1_000,
      "maxDelayMs" => 30_000,
      "multiplier" => 2,
      "jitter" => false
    }
    |> Map.merge(overrides)
    |> Jason.encode!()
  end

  defp assert_forbidden_tags(tags) do
    error =
      assert_raise UnsupportedEnvelope, fn ->
        Envelope.validate_tags(tags, tag_opts())
      end

    assert error.reason == :forbidden_clear_metadata
  end

  defp assert_forbidden_open(value) do
    error =
      assert_raise UnsupportedEnvelope, fn ->
        Envelope.open(value,
          origin: @origin,
          promise_id: "run/0",
          field: :value,
          outcome: "rejected",
          keyring: origin_protection()
        )
      end

    assert error.reason == :forbidden_clear_metadata
  end

  defp sealed_failure(value \\ %{"name" => "Error", "message" => "failed"}) do
    Envelope.seal(
      Canonical.encode(value),
      alias: "k1",
      encryption_key: key(1),
      nonce: :binary.copy(<<7>>, 12),
      origin: @origin,
      promise_id: "run/0",
      field: :value,
      extra_headers: %{"workflow:error" => "application"}
    ).value
  end

  defp protected_failure(detail, protection \\ protection(), promise_id \\ "run/0") do
    Codec.encode_failure(
      %{
        "name" => "CompensationActionUnknownError",
        "message" => "provider timed out",
        "detail" => detail
      },
      Codec.context_opts(%{origin: @origin, payload_protection: protection},
        promise_id: promise_id,
        field: :value,
        outcome: "rejected"
      )
    )
  end

  defp tamper_ciphertext(value) do
    data = Map.get(value, :data) || Map.get(value, "data")
    raw = Base.url_decode64!(data, padding: false)
    [_, ciphertext] = Regex.run(~r/"ciphertext":"([A-Za-z0-9_-]*)"/, raw)

    replacement =
      if String.starts_with?(ciphertext, "A") do
        "B" <> String.slice(ciphertext, 1, String.length(ciphertext) - 1)
      else
        "A" <> String.slice(ciphertext, 1, String.length(ciphertext) - 1)
      end

    tampered =
      String.replace(
        raw,
        ~s("ciphertext":") <> ciphertext <> ~s("),
        ~s("ciphertext":") <> replacement <> ~s(")
      )

    Map.put(value, :data, Base.url_encode64(tampered, padding: false))
  end

  defp start_local do
    {:ok, local} = Local.start()
    on_exit(fn -> Local.stop(local) end)
    local
  end

  defp capture_client(parent) do
    %Client{
      origin: @origin,
      transport: fn kind, data ->
        send(parent, {:engine_request, kind, data})
        {:error, {500, kind, %{"code" => "stop"}}}
      end,
      request_timeout_ms: 100,
      capabilities: %{Compensation.capability() => true},
      payload_protection: protection()
    }
  end

  defp begin_request(client, failure, id) do
    {:ok, ctx} =
      Context.start_link(id, 1, [], client, "http://worker.test",
        capabilities: %{Compensation.capability() => true},
        pid: "worker-1"
      )

    plan =
      Compensation.plan()
      |> Compensation.add(%{
        action_key: "release",
        target_child_id: "#{id}/0",
        run: "release"
      })

    assert {:error, _reason} = Context.compensate(ctx, plan, failure: failure)

    assert_receive {:engine_request, "compensation.begin", data}, 1_000
    data
  end

  test "protected compensation tags enforce the exact contract" do
    valid_tags = %{
      "workflow:compensation" => "true",
      "workflow:compensation-action" => "compensation-action-v1:abc",
      "workflow:compensation-idempotent" => "false",
      "workflow:compensation-retry" => retry_json()
    }

    assert :ok = Envelope.validate_tags(valid_tags, tag_opts())
    assert :ok = Envelope.validate_tags(%{"workflow:compensation" => "true"}, tag_opts())

    for value <- ["", "false", "True", "1", " true"] do
      assert_forbidden_tags(%{"workflow:compensation" => value})
    end

    for value <- ["a", String.duplicate("a", 256), "é", "action"] do
      assert :ok =
               Envelope.validate_tags(%{"workflow:compensation-action" => value}, tag_opts())
    end

    for value <- ["", String.duplicate("a", 257), "a\0b", "a\x1fb", <<255>>] do
      assert_forbidden_tags(%{"workflow:compensation-action" => value})
    end

    for value <- ["true", "false"] do
      assert :ok =
               Envelope.validate_tags(
                 %{"workflow:compensation-idempotent" => value},
                 tag_opts()
               )
    end

    for value <- ["", "True", "0", "yes"] do
      assert_forbidden_tags(%{"workflow:compensation-idempotent" => value})
    end
  end

  test "protected compensation action tags reject every Unicode control character" do
    for value <- ["a\x7Fb", "a\u0080b", "a\u009Fb"] do
      assert_forbidden_tags(%{"workflow:compensation-action" => value})

      client = %Client{
        origin: @origin,
        payload_protection: protection(),
        transport: fn _kind, _data -> {:error, :unexpected_write} end
      }

      assert {:error, %UnsupportedEnvelope{} = error} =
               Client.create_promise(client, "run/0",
                 tags: %{"workflow:compensation-action" => value}
               )

      assert error.reason == :forbidden_clear_metadata
    end

    assert :ok =
             Envelope.validate_tags(
               %{"workflow:compensation-action" => "a\u00A0b"},
               tag_opts()
             )
  end

  test "protected compensation retry tags require the exact JSON shape" do
    valid_values = [
      retry_json(),
      retry_json(%{"maxAttempts" => "infinity"}),
      retry_json(%{"maxAttempts" => 1}),
      retry_json(%{"maxAttempts" => 9_007_199_254_740_991}),
      retry_json(%{"baseDelayMs" => 0, "maxDelayMs" => 9_007_199_254_740_991}),
      retry_json(%{"multiplier" => 1}),
      retry_json(%{"multiplier" => 1.5, "jitter" => true})
    ]

    for value <- valid_values do
      assert :ok =
               Envelope.validate_tags(%{"workflow:compensation-retry" => value}, tag_opts())
    end

    invalid_values =
      [
        "",
        "not-json",
        "[]",
        "{}",
        "null",
        ~s({"maxAttempts":3,"baseDelayMs":1000,"maxDelayMs":30000,"multiplier":2,"jitter":false,"extra":1}),
        ~s({"maxAttempts":3,"baseDelayMs":1000,"maxDelayMs":30000,"multiplier":2}),
        ~s({"maxAttempts":3,"baseDelayMs":1000,"maxDelayMs":30000,"jitter":false}),
        retry_json(%{"maxAttempts" => 0}),
        retry_json(%{"maxAttempts" => -1}),
        retry_json(%{"maxAttempts" => 9_007_199_254_740_992}),
        retry_json(%{"maxAttempts" => 1.5}),
        retry_json(%{"maxAttempts" => "3"}),
        retry_json(%{"maxAttempts" => true}),
        retry_json(%{"baseDelayMs" => -1}),
        retry_json(%{"baseDelayMs" => 9_007_199_254_740_992}),
        retry_json(%{"baseDelayMs" => 1.5}),
        retry_json(%{"baseDelayMs" => "1000"}),
        retry_json(%{"maxDelayMs" => -1}),
        retry_json(%{"maxDelayMs" => 9_007_199_254_740_992}),
        retry_json(%{"multiplier" => 0}),
        retry_json(%{"multiplier" => 0.5}),
        retry_json(%{"multiplier" => "2"}),
        retry_json(%{"multiplier" => true}),
        retry_json(%{"jitter" => 0}),
        retry_json(%{"jitter" => "true"}),
        retry_json(%{"jitter" => nil})
      ] ++
        [retry_json() <> String.duplicate(" ", 257)]

    for value <- invalid_values do
      assert_forbidden_tags(%{"workflow:compensation-retry" => value})
    end
  end

  test "protected value reads refuse compensation headers" do
    sealed = sealed_failure()

    for header <- ["workflow:compensation-outcome", "workflow:compensation-evidence"] do
      tampered = %{sealed | headers: Map.put(sealed.headers, header, "unknown")}
      assert_forbidden_open(tampered)
    end
  end

  test "protected unknown markers are read from the decoded failure object" do
    opts = codec_opts(promise_id: "run/0", field: :value, outcome: "rejected")

    marked = protected_failure(%{"compensationOutcome" => "unknown", "evidence" => "proof"})
    assert Compensation.unknown_value?(marked, opts)
    assert Compensation.unknown_evidence(marked, opts) == "proof"

    for detail <- [
          %{"compensationOutcome" => "unknown", "evidence" => 123},
          %{"compensationOutcome" => "unknown", "evidence" => "bad\0evidence"},
          %{
            "compensationOutcome" => "unknown",
            "evidence" => String.duplicate("x", @evidence_max_bytes + 1)
          }
        ] do
      invalid_evidence = protected_failure(detail)
      assert Compensation.unknown_value?(invalid_evidence, opts)
      assert Compensation.unknown_evidence(invalid_evidence, opts) == nil
    end

    refute Compensation.unknown_value?(
             protected_failure(%{"compensationOutcome" => "failed"}),
             opts
           )

    refute Compensation.unknown_value?(protected_failure(%{}), opts)

    clear_marker =
      sealed_failure()
      |> Map.put(:headers, %{"workflow:compensation-outcome" => "unknown"})

    error =
      assert_raise UnsupportedEnvelope, fn ->
        Compensation.unknown_value?(clear_marker, opts)
      end

    assert error.reason == :forbidden_clear_metadata
  end

  test "protected unknown marker reads propagate codec failures" do
    opts = codec_opts(promise_id: "run/0", field: :value, outcome: "rejected")

    foreign =
      protected_failure(
        %{"compensationOutcome" => "unknown", "evidence" => "proof"},
        foreign_protection()
      )

    assert_raise KeyNotFound, fn -> Compensation.unknown_value?(foreign, opts) end
    assert_raise KeyNotFound, fn -> Compensation.unknown_evidence(foreign, opts) end

    tampered =
      protected_failure(%{"compensationOutcome" => "unknown", "evidence" => "proof"})
      |> tamper_ciphertext()

    assert_raise AuthenticationFailed, fn -> Compensation.unknown_value?(tampered, opts) end
    assert_raise AuthenticationFailed, fn -> Compensation.unknown_evidence(tampered, opts) end
  end

  test "protected low-level begin accepts only sealed original failure Values" do
    client = capture_client(self())

    opts = [
      pid: "worker-1",
      version: 1,
      actions: [%{action_id: "release", target_child_id: "run/0"}],
      retry: false
    ]

    plaintext = %{
      data: Base.url_encode64(~s({"name":"Error","message":"plain"}), padding: false),
      headers: %{}
    }

    error =
      assert_raise UnsupportedEnvelope, fn ->
        Compensation.begin(
          client,
          "run",
          Keyword.put(opts, :original_failure, %{child_id: "run/1", value: plaintext})
        )
      end

    assert error.reason == :missing_key_alias

    sealed =
      Codec.encode_failure(
        %{"name" => "Error", "message" => "failed"},
        codec_opts(
          promise_id: "run/1",
          field: :value,
          outcome: "rejected",
          error_kind: "application"
        )
      )

    forbidden =
      Map.put(
        sealed,
        :headers,
        Map.put(sealed.headers, "x-application", "forbidden")
      )

    error =
      assert_raise UnsupportedEnvelope, fn ->
        Compensation.begin(
          client,
          "run",
          Keyword.put(opts, :original_failure, %{child_id: "run/1", value: forbidden})
        )
      end

    assert error.reason == :forbidden_clear_metadata

    assert {:error, _reason} =
             Compensation.begin(
               client,
               "run",
               Keyword.put(opts, :original_failure, %{child_id: "run/1", value: sealed})
             )

    assert_receive {:engine_request, "compensation.begin", sealed_data}, 1_000
    assert sealed_data["originalFailure"]["value"] == sealed

    assert {:error, _reason} =
             Compensation.begin(client, "run", Keyword.put(opts, :original_failure, nil))

    assert_receive {:engine_request, "compensation.begin", nil_data}, 1_000
    assert nil_data["originalFailure"] == %{"value" => %{}}
  end

  test "protected compensation original failure is sealed and absent from the request" do
    sentinel = "ORIGINAL-FAILURE-PLAINTEXT-71c4"
    client = capture_client(self())
    id = "protected-original-failure"

    begin_data =
      begin_request(client, %{"name" => "PaymentError", "message" => sentinel}, id)

    original = begin_data["originalFailure"]["value"]
    headers = Map.get(original, :headers) || Map.get(original, "headers")
    assert headers["durable-nats:key-alias"] == "k1"
    assert headers["workflow:error"] == "application"
    refute Map.has_key?(headers, "workflow:compensation-outcome")

    rendered = inspect(begin_data) <> Jason.encode!(begin_data)

    for form <- [
          sentinel,
          Base.url_encode64(sentinel, padding: false),
          Base.url_encode64(sentinel, padding: true),
          Base.encode64(sentinel)
        ] do
      refute String.contains?(rendered, form)
    end

    assert Codec.decode(
             original,
             codec_opts(promise_id: id, field: :value, outcome: "rejected")
           ) == %{"name" => "PaymentError", "message" => sentinel}
  end

  test "protected compensation original failure refuses a raw Value" do
    local = start_local()
    client = Local.client(local, group: @origin, payload_protection: protection())

    {:ok, ctx} =
      Context.start_link("run", 1, [], client, "http://worker.test",
        capabilities: %{Compensation.capability() => true}
      )

    plan =
      Compensation.plan()
      |> Compensation.add(%{
        action_key: "release",
        target_child_id: "run/0",
        run: "release"
      })

    raw = %{
      "data" => Base.url_encode64(~s({"secret":"RAW-VALUE-PLAINTEXT"}), padding: false),
      "headers" => %{"x-application" => "RAW-HEADER-PLAINTEXT"}
    }

    error =
      assert_raise UnsupportedEnvelope, fn ->
        Context.compensate(ctx, plan, failure: raw)
      end

    assert error.reason == :forbidden_clear_metadata
    assert error.promise_id == "run"
  end

  test "unknown evidence writer limits are enforced" do
    assert :ok = Compensation.validate_unknown_evidence!(nil)
    assert :ok = Compensation.validate_unknown_evidence!("evidence")

    assert_raise ArgumentError, fn ->
      Compensation.validate_unknown_evidence!(String.duplicate("x", @evidence_max_bytes + 1))
    end

    assert_raise ArgumentError, fn ->
      Compensation.validate_unknown_evidence!("bad\0evidence")
    end

    assert_raise ArgumentError, fn ->
      Compensation.validate_unknown_evidence!(<<255>>)
    end

    assert_raise ArgumentError, fn ->
      Compensation.validate_unknown_evidence!(123)
    end
  end
end
