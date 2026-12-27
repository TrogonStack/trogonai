defmodule DurableNats.ActorProtectionTest do
  use ExUnit.Case, async: true

  alias DurableNats.{ActorClient, ActorInvocation, ActorWorker, Client, Codec, Local}
  alias DurableNats.{ActorPayload, AuthenticationFailed}
  alias DurableNats.Object.Wire

  @state_vectors Path.expand("../../../../../conformance/actor_state_ids.json", __DIR__)
                 |> File.read!()
                 |> Jason.decode!()

  defp client(local, mode) do
    key = fn byte -> {:binary, :binary.copy(<<byte>>, 32)} end
    old = %{encryptionKey: key.(1), fingerprintKey: key.(2), readOnly: mode == :rotated}
    fresh = %{encryptionKey: key.(3), fingerprintKey: key.(4)}

    keys =
      case mode do
        :old -> %{"k1" => old}
        :rotated -> %{"k1" => old, "k2" => fresh}
        :missing -> %{"k2" => fresh}
      end

    Local.client(local,
      group: "actors",
      payload_protection: %{
        "actors" => %{
          current: if(mode == :old, do: "k1", else: "k2"),
          keys: keys
        }
      }
    )
  end

  setup do
    {:ok, local} = Local.start_link()
    on_exit(fn -> Local.stop(local) end)
    old = client(local, :old)
    rotated = client(local, :rotated)

    %{
      old: old,
      rotated: rotated,
      local: local,
      sender: Client.actor(old, "sender", "a"),
      replacement: Client.actor(rotated, "sender", "a")
    }
  end

  defp worker(client, handler),
    do: ActorWorker.new(client, name: "sender", initial_state: 0, handlers: %{"run" => handler})

  defp submit(actor, value), do: ActorClient.submit(actor, "run", value, invocation_id: "job")

  test "protected state binds distinct actor names and keys across SDKs", %{
    old: old,
    rotated: rotated
  } do
    opts = Codec.context_opts(rotated)

    for %{"name" => name, "key" => key, "stateId" => id, "wrongId" => wrong} <- @state_vectors do
      actor = Client.actor(old, name, key)

      worker =
        ActorWorker.new(old,
          name: name,
          initial_state: 0,
          handlers: %{"run" => fn _ctx, _ -> {2, nil} end}
        )

      assert {:ok, _} = submit(actor, nil)
      assert {:ok, %{status: :succeeded}} = ActorWorker.run_once(worker)
      assert {:ok, _} = ActorClient.submit(actor, "run", nil, invocation_id: "next")
      request = %{"action" => "claim", "name" => name, "method" => "run", "leaseMs" => 1000}

      assert {:ok, %{data: %{"state" => state}}} =
               Client.raw_request(old, "object.invoke", request)

      assert {:ok, 2.0} = ActorPayload.decode(state, id, :value, opts)
      assert {:error, %AuthenticationFailed{}} = ActorPayload.decode(state, wrong, :value, opts)
    end
  end

  test "protected retries authenticate retained input and keep null values across rotation", %{
    old: old,
    rotated: rotated,
    local: local,
    sender: sender,
    replacement: replacement
  } do
    assert {:ok, %{input: nil} = queued} = submit(sender, nil)
    assert {:ok, ^queued} = submit(replacement, nil)
    assert {:error, :invocation_conflict} = submit(replacement, false)

    assert {:error, :invocation_conflict} =
             ActorClient.submit(replacement, "other", nil, invocation_id: "job")

    assert {:error, :invocation_conflict} =
             ActorClient.submit(replacement, "run", nil, invocation_id: "job", max_attempts: 2)

    assert {:error, :invalid_object_reply} =
             client(local, :missing) |> Client.actor("sender", "a") |> ActorClient.get("job")

    first =
      worker(old, fn ctx, nil ->
        :ok = ActorWorker.checkpoint(ctx, 42, nil)
        {:suspend, "approval"}
      end)

    assert {:ok, %{status: :suspended, checkpoint_index: 1, progress: nil}} =
             ActorWorker.run_once(first)

    assert {:ok, :idle} = ActorWorker.run_once(first)
    assert {:ok, _} = ActorClient.steer(sender, "job", "continue")
    assert {:ok, _} = ActorClient.steer(sender, "job", nil, instruction_id: "first")
    assert {:ok, _} = ActorClient.resume(replacement, "job", true, wait_id: "approval")

    second =
      worker(rotated, fn %{state: 42.0, steering: ["continue"], resume_value: true} = ctx, nil ->
        :ok = ActorWorker.steer(ctx, false, instruction_id: "second")
        {:ok, [%{instruction: nil}, %{instruction: false}]} = ActorWorker.read_steering(ctx)
        {ctx.state, nil}
      end)

    assert {:ok, %{status: :succeeded, result: nil} = done} = ActorWorker.run_once(second)
    assert {:ok, ^done} = submit(replacement, nil)
    assert {:ok, :idle} = ActorWorker.run_once(second)
  end

  test "send, handler retry and mixed checkpoint and completion batches deliver once", %{
    old: old,
    sender: sender,
    replacement: replacement,
    rotated: rotated
  } do
    assert {:ok, _} = submit(sender, 1)

    send_one = fn actor, key, value ->
      ActorClient.send_intent(actor, "job", "a", "receiver", key, value)
    end

    assert {:ok, %{outbox: [%{"payload" => nil}]}} = send_one.(sender, "b", nil)
    assert {:ok, _} = send_one.(replacement, "b", nil)
    assert {:error, {409, _, _}} = send_one.(replacement, "b", 0)
    assert {:error, {409, _, _}} = send_one.(replacement, "c", nil)

    first =
      worker(old, fn ctx, _ ->
        :ok = ActorWorker.send_intent(ctx, "b", "receiver", "b", 2)
        {:error, :retry}
      end)

    assert {:ok, %{status: :queued}} = ActorWorker.run_once(first)

    second =
      worker(rotated, fn ctx, _ ->
        :ok = ActorWorker.send_intent(ctx, "b", "receiver", "b", 2)
        earlier = %{message_id: "a", target_name: "receiver", target_key: "b", payload: nil}

        fresh = %{
          "messageId" => "c",
          "targetName" => "receiver",
          "targetKey" => "b",
          "payload" => 3
        }

        :ok = ActorWorker.checkpoint(ctx, 1, "sent", messages: [earlier, fresh, fresh])
        {2, "finished", [fresh, %{earlier | message_id: "d", payload: 4}]}
      end)

    assert {:ok, %{status: :succeeded, result: "finished", outbox: outbox}} =
             ActorWorker.run_once(second)

    assert Enum.map(outbox, & &1["payload"]) == [nil, 2, 3, 4]

    receiver =
      ActorWorker.new(rotated,
        name: "receiver",
        initial_state: nil,
        handlers: %{"message" => fn ctx, value -> {ctx.state, value} end}
      )

    for expected <- [nil, 2.0, 3.0, 4.0] do
      assert {:ok, %{result: ^expected}} = ActorWorker.run_once(receiver)
    end

    assert {:ok, :idle} = ActorWorker.run_once(receiver)
  end

  test "malformed single and list steering and outbox values invalidate the whole record", %{
    sender: sender,
    old: old
  } do
    assert {:ok, _} = submit(sender, nil)
    assert {:ok, _} = ActorClient.send_intent(sender, "job", "m", "receiver", "b", "ok")
    assert {:ok, _} = ActorClient.steer(sender, "job", "continue")
    request = %{"action" => "get", "name" => "sender", "key" => "a", "invocationId" => "job"}
    assert {:ok, %{data: record}} = Client.raw_request(old, "object.invoke", request)
    opts = Codec.context_opts(old)
    assert {:ok, _} = ActorInvocation.decode(record, request, opts)

    assert {:error, :invalid_object_reply} =
             ActorInvocation.decode(Map.delete(record, "input"), request, opts)

    [wrapper] = record["outbox"]
    {:ok, intent} = Wire.decode(wrapper)

    for {field, bad} <- [
          {"steering", Wire.encode("clear")},
          {"outbox", Wire.encode(%{"messageId" => "m"})},
          {"outbox", Wire.encode(Map.put(intent, "payload", Wire.encode("clear")))},
          {"outbox", Wire.encode(Map.put(intent, "messageId", "other"))},
          {"outbox", Wire.encode(Map.put(intent, "extra", "clear"))}
        ],
        value <- [bad, List.wrap(record[field]) ++ [bad]] do
      assert {:error, :invalid_object_reply} =
               ActorInvocation.decode(Map.put(record, field, value), request, opts)
    end
  end

  test "encoding failures inside the handler release the lease for retry", %{
    old: old,
    sender: sender
  } do
    invalid = %{message_id: "m", target_name: "receiver", target_key: "b", payload: self()}

    for {operation, i} <-
          Enum.with_index([
            fn _ -> {1, self()} end,
            fn _ -> {1, "done", [invalid]} end,
            fn ctx -> ActorWorker.checkpoint(ctx, self(), nil) end,
            fn ctx -> ActorWorker.checkpoint(ctx, nil, nil, messages: [invalid]) end,
            fn ctx -> ActorWorker.steer(ctx, self()) end,
            fn ctx -> ActorWorker.send_intent(ctx, "m", "receiver", "b", self()) end
          ]) do
      id = "job-#{i}"
      assert {:ok, _} = ActorClient.submit(sender, "run", nil, invocation_id: id)

      assert {:ok, %{status: :queued, attempt: 1}} =
               ActorWorker.run_once(worker(old, fn ctx, _ -> operation.(ctx) end))

      assert {:ok, %{status: :succeeded, attempt: 2}} =
               ActorWorker.run_once(worker(old, fn ctx, _ -> {ctx.state, nil} end))
    end
  end
end
