defmodule DurableNats.SignalInboxE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.{Client, Codec, Context, Handle, Signals, Worker}

  @wire_vectors Path.expand("../../../../../conformance/wire_vectors.json", __DIR__)
                |> File.read!()
                |> Jason.decode!()

  setup %{nats_url: nats_url, http_url: http_url} do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "signal-e2e-#{suffix}"

    {:ok, client} = Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    %{client: client, group: group, suffix: suffix, nats_url: nats_url, http_url: http_url}
  end

  defp send_signal(client, inbox, signal, message_id, opts \\ []) do
    Signals.send(
      client,
      Keyword.merge(
        [inbox: inbox, signal: signal, message_id: message_id],
        opts
      )
    )
  end

  defp task_state(client, task_id) do
    case Client.raw_request(client, "task.get", %{"id" => task_id}) do
      {:ok, resp} -> get_in(resp.data, [:task, :state])
      {:error, _} -> nil
    end
  end

  defp wait_until(fun, timeout_ms \\ 15_000) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_until(fun, deadline)
  end

  defp do_wait_until(fun, deadline) do
    cond do
      fun.() ->
        true

      System.monotonic_time(:millisecond) >= deadline ->
        false

      true ->
        Process.sleep(100)
        do_wait_until(fun, deadline)
    end
  end

  test "signal inbox round trip over Connect", %{client: client, suffix: suffix} do
    inbox = "order-#{suffix}"
    payload = %{"data" => "aGVsbG8="}

    assert {:ok, sent} =
             send_signal(client, inbox, "approval", "m-1",
               payload: payload,
               inbox_capacity: 8,
               signal_capacity: 8
             )

    assert sent.receipt.sequence == 1
    assert sent.receipt.state == "accepted"
    refute sent.duplicate

    assert {:ok, duplicate} =
             send_signal(client, inbox, "approval", "m-1",
               payload: payload,
               inbox_capacity: 8,
               signal_capacity: 8
             )

    assert duplicate.duplicate
    assert duplicate.receipt.sequence == 1

    assert {:error,
            {409, "signal.send",
             %{"code" => "conflict", "receipt" => %{"messageId" => "m-1", "sequence" => 1}}}} =
             send_signal(client, inbox, "approval", "m-1", payload: %{"data" => "ZGlmZmVyZW50"})

    assert {:ok, conflict_receipt} =
             Signals.receipt(client,
               inbox: inbox,
               signal: "approval",
               message_id: "m-1"
             )

    assert conflict_receipt.receipt.sequence == 1

    assert {:ok, bound} =
             Signals.bind(client, inbox: inbox, generation: 1, task_id: "task-a")

    assert bound.activeGeneration == 1
    assert bound.taskId == "task-a"

    assert {:ok, received} =
             Signals.receive(client,
               inbox: inbox,
               signal: "approval",
               generation: 1,
               cursor: 0
             )

    refute received.replay
    assert received.message.receipt.sequence == 1
    assert received.message.receipt.deliveryCount == 1
    assert received.message.payload == %{data: "aGVsbG8="}

    assert {:ok, replay} =
             Signals.receive(client,
               inbox: inbox,
               signal: "approval",
               generation: 1,
               cursor: 0
             )

    assert replay.replay
    assert replay.message.receipt.deliveryCount == 1

    assert {:ok, closed} = Signals.close(client, inbox)
    assert closed.state == "terminal"
    assert {:ok, closed_again} = Signals.close(client, inbox)
    assert closed_again.state == "terminal"

    assert {:error, {409, "signal.bind", %{"code" => "workflow_finished"}}} =
             Signals.bind(client, inbox: inbox, generation: 2, task_id: "task-b")

    full_inbox = "full-#{suffix}"

    assert {:ok, _first} =
             send_signal(client, full_inbox, "approval", "m-1",
               generation: 3,
               inbox_capacity: 1,
               signal_capacity: 1
             )

    assert {:error,
            {429, "signal.send",
             %{"code" => "inbox_full", "retryable" => true, "activeGeneration" => 3}}} =
             send_signal(client, full_inbox, "approval", "m-2")

    assert {:error, {410, "signal.send", %{"code" => "expired"}}} =
             send_signal(client, "expired-#{suffix}", "approval", "m-1", timeout_at: 1)
  end

  test "a waiting context receive suspends and wakes on send", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    inbox = "wait-#{suffix}"

    functions = %{
      "wait_signal" => fn ctx, [inbox] ->
        case Context.signal_receive(ctx, inbox, "approval",
               generation: 1,
               cursor: 0,
               wait: true
             ) do
          {:ok, received} -> Codec.decode(received.message.payload)
          {:error, reason} -> raise "signal receive failed: #{inspect(reason)}"
        end
      end
    }

    {:ok, worker} = Worker.start_link(client, functions, group: group, pid: "worker-#{suffix}")

    on_exit(fn ->
      if Process.alive?(worker) do
        try do
          Worker.stop(worker, 2_000)
        catch
          :exit, _ -> :ok
        end
      end
    end)

    {:ok, promise} =
      Client.start_workflow(client, "wait-#{suffix}", "wait_signal", param: Codec.encode([inbox]))

    assert wait_until(fn -> task_state(client, promise.id) == "suspended" end), "task suspended"

    value = %{"approved" => true}

    assert {:ok, sent} =
             send_signal(client, inbox, "approval", "m-1", payload: Codec.encode(value))

    assert sent.receipt.sequence == 1

    assert {:ok, settled} = Handle.result(Handle.new(promise.id, client), 30_000)
    assert settled.state == "resolved"
    assert Codec.decode(settled.value) == value
  end

  # The SDK refuses these requests before sending, so the engine's status for
  # them is only reachable by a raw client.
  @refused_before_sending ["bind-rejects-generation-zero"]

  test "signal wire vectors match the SDK over NATS", %{
    nats_url: nats_url,
    http_url: http_url
  } do
    cases = @wire_vectors["signalVectors"]
    assert cases != []

    for test_case <- cases do
      id = test_case["id"]
      origin = "signal-vec-#{id}-#{:erlang.unique_integer([:positive])}"

      {:ok, client} = Client.connect(nats_url, http_url, group: origin)

      try do
        for step <- test_case["steps"] do
          observed = call_signal(client, step["kind"], step["data"])

          if id in @refused_before_sending do
            assert observed == {:error, {:invalid_signal_option, :generation}}, id
          else
            check_expectation(id, observed, step["expect"])
          end
        end
      after
        Client.stop(client)
      end
    end
  end

  defp call_signal(client, "signal.send", data) do
    Signals.send(client, Map.put(data, "transport", :nats))
  end

  defp call_signal(client, "signal.receive", data) do
    Signals.receive(client, Map.put(data, "transport", :nats))
  end

  defp call_signal(client, "signal.bind", data) do
    Signals.bind(client, Map.put(data, "transport", :nats))
  end

  defp call_signal(client, "signal.receipt", data) do
    Signals.receipt(client, Map.put(data, "transport", :nats))
  end

  defp call_signal(client, "signal.close", data) do
    Signals.close(client, Map.put(data, "transport", :nats))
  end

  defp observed_status({:ok, _data}), do: 200
  defp observed_status({:error, {status, _kind, _data}}), do: status

  defp observed_data({:ok, data}), do: data
  defp observed_data({:error, {_status, _kind, data}}), do: data

  defp check_expectation(id, observed, expected) do
    for {field, wanted} <- expected do
      case field do
        "status" ->
          assert observed_status(observed) == wanted, "#{id} status"

        "message" ->
          message = field_value(observed, "message")

          case wanted do
            "null" -> assert message == nil, "#{id} message"
            "present" -> assert message != nil, "#{id} message"
          end

        "payload" ->
          assert field_value(observed, "payload") == wanted, "#{id} payload"

        "inboxExists" ->
          :ok

        "messages" ->
          :ok

        "inboxState" ->
          if state = field_value(observed, "state") do
            assert state == wanted, "#{id} inboxState"
          end

        _ ->
          assert field_value(observed, field) == wanted, "#{id} #{field}"
      end
    end
  end

  defp field_value(observed, field) do
    data = observed_data(observed)

    case field do
      "sequence" ->
        get_path(data, ["receipt", "sequence"]) ||
          get_path(data, ["message", "receipt", "sequence"]) ||
          get_path(data, ["message", "sequence"])

      "state" ->
        get_path(data, ["receipt", "state"]) || get_path(data, ["state"])

      "deliveryCount" ->
        get_path(data, ["receipt", "deliveryCount"]) ||
          get_path(data, ["message", "receipt", "deliveryCount"]) ||
          get_path(data, ["message", "deliveryCount"])

      "payload" ->
        get_path(data, ["message", "payload", "data"])

      "activeGeneration" ->
        get_path(data, ["activeGeneration"])

      "duplicate" ->
        get_path(data, ["duplicate"])

      "replay" ->
        get_path(data, ["replay"])

      "waiting" ->
        get_path(data, ["waiting"])

      "inbox" ->
        get_path(data, ["inbox"])

      "taskId" ->
        get_path(data, ["taskId"])

      "retryable" ->
        get_path(data, ["retryable"])

      "code" ->
        get_path(data, ["code"])

      "message" ->
        get_path(data, ["message"])
    end
  end

  defp get_path(value, []), do: value

  defp get_path(map, [key | rest]) when is_map(map) do
    case fetch_key(map, key) do
      {:ok, next} -> get_path(next, rest)
      :error -> nil
    end
  end

  defp get_path(_value, _path), do: nil

  defp fetch_key(map, key) do
    case Map.fetch(map, key) do
      {:ok, value} ->
        {:ok, value}

      :error ->
        try do
          Map.fetch(map, String.to_existing_atom(key))
        rescue
          ArgumentError -> :error
        end
    end
  end
end
