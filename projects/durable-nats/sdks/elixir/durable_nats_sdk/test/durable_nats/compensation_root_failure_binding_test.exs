defmodule DurableNats.CompensationRootFailureBindingTest do
  use ExUnit.Case, async: false

  alias DurableNats.{
    AuthenticationFailed,
    Client,
    Codec,
    Compensation,
    Context,
    Handle,
    Local,
    PayloadProtection,
    Replay,
    RetryPolicy
  }

  alias DurableNats.Protection.KeyEntry

  @origin "compensation-root-failure-binding"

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

  defp protection_client do
    %Client{origin: @origin, payload_protection: protection()}
  end

  defp codec_opts(client, extra) do
    Codec.context_opts(client, extra)
  end

  defp sealed_failure(promise_id, error_kind, failure) do
    Codec.encode_failure(
      failure,
      codec_opts(protection_client(),
        promise_id: promise_id,
        field: :value,
        outcome: "rejected",
        error_kind: error_kind
      )
    )
  end

  defp child_promise(id, state, value) do
    DurableNats.Wire.normalize_promise(%{
      "id" => id,
      "state" => state,
      "param" => %{},
      "value" => value,
      "tags" => %{},
      "timeoutAt" => 1,
      "createdAt" => 1
    })
  end

  defp capture_client(parent, child_promise, payload_protection) do
    %Client{
      origin: @origin,
      transport: fn
        "promise.get", %{"id" => id} ->
          send(parent, {:promise_get, id})

          case child_promise do
            nil -> {:error, {404, "promise.get", %{"code" => "not_found"}}}
            promise -> {:ok, %{data: %{promise: promise}}}
          end

        "compensation.begin", data ->
          send(parent, {:compensation_begin, data})
          {:error, {500, "compensation.begin", %{"code" => "stop"}}}

        "compensation.get", data ->
          send(parent, {:compensation_get, data})
          {:error, {404, "compensation.get", %{"code" => "not_found"}}}

        kind, data ->
          send(parent, {:unexpected_request, kind, data})
          {:error, {500, kind, %{"code" => "stop"}}}
      end,
      request_timeout_ms: 100,
      capabilities: %{Compensation.capability() => true},
      payload_protection: payload_protection
    }
  end

  defp compensate(client, child_id, failure) do
    {:ok, ctx} =
      Context.start_link("run", 1, [], client, "http://worker.test",
        capabilities: %{Compensation.capability() => true},
        pid: "worker-1"
      )

    plan =
      Compensation.plan()
      |> Compensation.add(%{
        action_key: "release",
        target_child_id: "run/0",
        run: "release"
      })

    Context.compensate(ctx, plan, failure: failure, failure_child_id: child_id)
  end

  defp begin_original_failure(client, child_id, failure) do
    assert {:error, _reason} = compensate(client, child_id, failure)
    assert_receive {:compensation_begin, data}, 1_000
    data["originalFailure"]
  end

  defp headers(value) do
    Map.get(value, :headers) || Map.get(value, "headers") || %{}
  end

  defp decode_root_failure(client, value, promise_id) do
    Codec.decode(
      value,
      codec_opts(client,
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

  defp booking_functions do
    %{
      "booking" => fn ctx, [seat] ->
        _reserve_child = Context.next_child_id(ctx)
        {:ok, _} = Context.run(ctx, "reserve", [seat])
        charge_child = Context.next_child_id(ctx)

        case Context.run(ctx, "charge", [seat]) do
          {:ok, receipt} ->
            %{"status" => "booked", "receipt" => receipt}

          {:error, failure} ->
            plan =
              Compensation.plan()
              |> Compensation.add(%{
                action_key: "release",
                target_child_id: charge_child,
                run: "release",
                args: [seat]
              })

            {:ok, compensation} =
              Context.compensate(ctx, plan,
                failure: failure,
                failure_child_id: charge_child
              )

            %{"status" => "cancelled", "compensation" => compensation.status}
        end
      end,
      "reserve" => fn _ctx, [seat] -> seat end,
      "charge" => {fn _ctx, [_seat] -> raise "billing failed" end, retry: RetryPolicy.never()},
      "release" => fn _ctx, [_seat] -> :ok end
    }
  end

  test "the failed child Value is re-sealed for the root id" do
    parent = self()
    child_id = "run/1"

    child_value =
      sealed_failure(child_id, "application", %{
        "name" => "Error",
        "message" => "billing failed"
      })

    client =
      capture_client(
        parent,
        child_promise(child_id, "rejected", child_value),
        protection()
      )

    original = begin_original_failure(client, child_id, %{"name" => "Error"})

    assert original["childId"] == child_id

    decoded =
      decode_root_failure(
        client,
        original["value"],
        "run"
      )

    assert decoded["message"] == "billing failed"
  end

  test "the stored original failure does not authenticate under the child id" do
    parent = self()
    child_id = "run/1"

    child_value =
      sealed_failure(child_id, "application", %{
        "name" => "Error",
        "message" => "billing failed"
      })

    client =
      capture_client(
        parent,
        child_promise(child_id, "rejected", child_value),
        protection()
      )

    original = begin_original_failure(client, child_id, %{"name" => "Error"})

    assert_raise AuthenticationFailed, fn ->
      decode_root_failure(client, original["value"], child_id)
    end
  end

  test "re-sealing keeps the child workflow:error kind" do
    parent = self()
    child_id = "run/1"

    child_value =
      sealed_failure(child_id, "interrupted", %{
        "name" => "Interrupted",
        "message" => "effect interrupted"
      })

    client =
      capture_client(
        parent,
        child_promise(child_id, "rejected", child_value),
        protection()
      )

    original = begin_original_failure(client, child_id, %{"name" => "Error"})
    value = original["value"]

    assert headers(value)["workflow:error"] == "interrupted"
    assert decode_root_failure(client, value, "run")["message"] == "effect interrupted"

    assert_raise AuthenticationFailed, fn ->
      decode_root_failure(client, value, child_id)
    end
  end

  test "a tampered child Value propagates and is not re-sealed" do
    parent = self()
    child_id = "run/1"

    child_value =
      child_id
      |> sealed_failure("application", %{
        "name" => "Error",
        "message" => "billing failed"
      })
      |> tamper_ciphertext()

    client =
      capture_client(
        parent,
        child_promise(child_id, "rejected", child_value),
        protection()
      )

    assert_raise AuthenticationFailed, fn ->
      compensate(client, child_id, %{"name" => "Error", "message" => "billing failed"})
    end

    refute_receive {:compensation_begin, _}, 100
  end

  for state <- ["rejected_timedout", "rejected_canceled"] do
    test "a #{state} child with an empty Value seals the workflow failure for the root" do
      parent = self()
      child_id = "run/1"
      state = unquote(state)

      client =
        capture_client(
          parent,
          child_promise(child_id, state, %{}),
          protection()
        )

      failure = %{"name" => "RuntimeError", "message" => "workflow failed"}
      original = begin_original_failure(client, child_id, failure)
      value = original["value"]

      assert original["childId"] == child_id
      assert headers(value)["workflow:error"] == "application"
      assert decode_root_failure(client, value, "run") == failure

      assert_raise AuthenticationFailed, fn ->
        decode_root_failure(client, value, child_id)
      end
    end
  end

  test "a protected lifecycle child is read from state without decoding its empty Value" do
    client = %Client{origin: @origin, payload_protection: protection()}

    for state <- ["rejected_timedout", "rejected_canceled"] do
      child =
        child_promise("wf/0", state, %{})
        |> Map.put(:tags, %{"workflow:fn" => "charge"})

      {:ok, ctx} = Context.start_link("wf", 1, [child], client, "nats://w")

      assert {:error, %DurableNats.ChildRejectedError{state: ^state, reason: nil}} =
               Context.run(ctx, "charge", [])
    end
  end

  test "a lifecycle child seals a caught exception failure for the root" do
    parent = self()
    child_id = "run/1"

    client =
      capture_client(
        parent,
        child_promise(child_id, "rejected_timedout", %{}),
        protection()
      )

    original =
      begin_original_failure(client, child_id, %RuntimeError{message: "workflow failed"})

    decoded = decode_root_failure(client, original["value"], "run")

    assert decoded["name"] == "RuntimeError"
    assert decoded["message"] == "workflow failed"
  end

  test "clear origins keep the child Value bytes unchanged" do
    parent = self()
    child_id = "run/1"

    child_value = %{
      data: Base.url_encode64(~s({"name":"Error","message":"clear"}), padding: false),
      headers: %{"x-application" => "clear"}
    }

    client = capture_client(parent, child_promise(child_id, "rejected", child_value), nil)
    original = begin_original_failure(client, child_id, %{"name" => "Error"})

    assert original["childId"] == child_id
    assert original["value"] == child_value
  end

  test "compensation begin authenticates a supplied original failure under the root id" do
    parent = self()
    child_id = "run/1"

    child_sealed =
      sealed_failure(child_id, "application", %{
        "name" => "Error",
        "message" => "billing failed"
      })

    client = capture_client(parent, nil, protection())

    assert_raise AuthenticationFailed, fn ->
      Compensation.begin(client, "run",
        pid: "worker-1",
        version: 1,
        original_failure: %{child_id: child_id, value: child_sealed},
        actions: [%{action_id: "release", target_child_id: "run/0"}],
        retry: false
      )
    end

    refute_receive {:compensation_begin, _}, 100
  end

  test "a rewritten childId does not select the id for result reads or replay" do
    {:ok, local} = Local.start()
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local, group: @origin, payload_protection: protection())
    id = "booking-root-binding"

    assert {:ok, _} =
             Client.start_workflow(client, id, "booking",
               param:
                 Codec.encode(
                   ["12A"],
                   Codec.context_opts(client, promise_id: id, field: :param)
                 )
             )

    assert {:ok, :idle} =
             Local.run_until_idle(local, booking_functions(),
               group: @origin,
               payload_protection: protection(),
               max_runs: 100
             )

    assert {:ok, result} = Compensation.get(client, id)
    assert result.record.original_failure.child_id == "#{id}/1"

    Agent.update(local.agent, fn state ->
      record = state.compensations[id]

      updated =
        %{record | original_failure: %{record.original_failure | child_id: "#{id}/0"}}

      %{state | compensations: Map.put(state.compensations, id, updated)}
    end)

    assert {:ok, rewritten} = Compensation.get(client, id)
    assert rewritten.record.original_failure.child_id == "#{id}/0"
    value = rewritten.record.original_failure.value

    assert decode_root_failure(client, value, id)["message"] == "billing failed"

    assert_raise AuthenticationFailed, fn ->
      decode_root_failure(client, value, "#{id}/0")
    end

    assert {:ok, root} = Client.get_promise(client, id)
    assert root.state == "rejected"
    assert decode_root_failure(client, root.value, id)["message"] == "billing failed"

    assert {:error, %DurableNats.ChildRejectedError{} = error} =
             Handle.result_value(Handle.new(id, client), 1_000)

    assert error.reason["message"] == "billing failed"

    assert {:ok, report} = Replay.replay(client, booking_functions(), id)
    refute match?({:corrupt, _}, report.outcome)
  end

  test "a resumed attempt propagates a failed compensation lookup instead of re-sealing" do
    parent = self()

    client = %Client{
      origin: @origin,
      transport: fn
        "compensation.get", data ->
          send(parent, {:compensation_get, data})
          {:error, {503, "compensation.get", %{"code" => "unavailable"}}}

        kind, data ->
          send(parent, {:unexpected_request, kind, data})
          {:error, {500, kind, %{"code" => "stop"}}}
      end,
      request_timeout_ms: 100,
      capabilities: %{Compensation.capability() => true},
      payload_protection: protection()
    }

    {:ok, ctx} =
      Context.start_link("run", 2, [], client, "http://worker.test",
        capabilities: %{Compensation.capability() => true},
        pid: "worker-1"
      )

    plan =
      Compensation.plan()
      |> Compensation.add(%{
        action_key: "release",
        target_child_id: "run/0",
        run: "release"
      })

    assert {:error, reason} =
             Context.compensate(ctx, plan,
               failure: %{"name" => "Error", "message" => "billing failed"},
               failure_child_id: "run/1"
             )

    assert inspect(reason) =~ "unavailable"
    assert_receive {:compensation_get, %{"id" => "run"}}, 1_000
    refute_received {:unexpected_request, "compensation.begin", _}
    refute_received {:unexpected_request, "promise.get", _}
  end
end
