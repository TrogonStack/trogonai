defmodule DurableNats.ActorCoordinationTest do
  use ExUnit.Case, async: true

  alias DurableNats.{ActorClient, ActorWorker, Client, Local}
  alias DurableNats.Object.Wire

  setup do
    {:ok, local} = Local.start_link()
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    %{
      local: local,
      client: client,
      parent: Client.actor(client, "support", "alice"),
      child: Client.actor(client, "refund", "order")
    }
  end

  defp submit(actor, id, max_attempts \\ 1) do
    {:ok, record} =
      ActorClient.submit(actor, "run", nil, invocation_id: id, max_attempts: max_attempts)

    record
  end

  defp worker(client, handler) do
    ActorWorker.new(client, name: "support", initial_state: 0, handlers: %{"run" => handler})
  end

  defp invoke(client, data), do: Client.raw_request(client, "object.invoke", data)

  defp claim(client, name) do
    {:ok, %{data: record}} =
      invoke(client, %{"action" => "claim", "name" => name, "method" => "run", "leaseMs" => 1_000})

    Map.take(record, ~w(name key invocationId turnToken))
  end

  test "a child's final lease expiry wakes only the waiting parent and preserves its position",
       %{client: client, parent: parent, child: child, local: local} do
    submit(parent, "one")
    submit(parent, "two")
    target = submit(child, "pay")

    handler = fn ctx, _ ->
      if ctx.checkpoint_index == 0, do: ActorWorker.checkpoint(ctx, 7, "waiting")
      {:ok, settled} = ActorWorker.wait_for_child(ctx, target)
      {ctx.state, Atom.to_string(settled.status)}
    end

    manager = worker(client, handler)

    assert {:ok, %{status: :suspended, child: %{invocation_id: "pay"}}} =
             ActorWorker.run_once(manager)

    assert {:error, {409, _, _}} = ActorClient.resume(parent, "one", wait_id: "external")

    assert {:error, {409, _, _}} =
             invoke(client, %{
               "action" => "resume",
               "name" => "support",
               "key" => "alice",
               "invocationId" => "one"
             })

    assert {:ok, :idle} = ActorWorker.run_once(manager)
    claim(client, "refund")
    Local.advance(local, 1_000)

    assert {:ok, %{entries: [%{lease_expirations: 1, status: :failed}]}} =
             ActorClient.inspect(child)

    assert {:ok, %{status: :queued, child: nil, checkpoint_index: 1}} =
             ActorClient.get(parent, "one")

    for id <- ["one", "two"] do
      assert {:ok, %{invocation_id: ^id, status: :succeeded, attempt: 1, result: "failed"}} =
               ActorWorker.run_once(manager)
    end
  end

  test "a child settling between lookup and registration ends the turn and requeues it",
       %{client: client, parent: parent, child: child} do
    submit(parent, "one")
    submit(child, "pay")

    transport = fn kind, data ->
      if data["action"] == "waitchild", do: ActorClient.cancel(child, "pay")
      client.transport.(kind, data)
    end

    observer = self()

    manager =
      worker(%{client | transport: transport}, fn ctx, _ ->
        {:ok, record} = ActorWorker.wait_for_child(ctx, "refund", "order", "pay")
        send(observer, {:finished, record.status})
        {ctx.state, true}
      end)

    assert {:ok, %{status: :queued, child: nil, attempt: 1}} = ActorWorker.run_once(manager)
    refute_received {:finished, _}
    assert {:ok, %{status: :succeeded, attempt: 1}} = ActorWorker.run_once(manager)
    assert_received {:finished, :cancelled}
  end

  test "waiting rejects a FIFO dependency cycle and a cancelled parent stays terminal",
       %{client: client, parent: parent, child: child} do
    first = submit(parent, "one")
    follower = submit(parent, "two")
    target = submit(child, "pay")
    manager = worker(client, fn ctx, _ -> ActorWorker.wait_for_child(ctx, target) end)
    assert {:ok, %{status: :suspended}} = ActorWorker.run_once(manager)

    refund =
      ActorWorker.new(client,
        name: "refund",
        initial_state: 0,
        handlers: %{
          "run" => fn ctx, _ ->
            for blocked <- [first, follower, target] do
              {:error, {409, _, %{"code" => "child_cycle"}}} =
                ActorWorker.wait_for_child(ctx, blocked)
            end

            {:suspend, "external"}
          end
        }
      )

    assert {:ok, %{status: :suspended, wait_id: "external"}} = ActorWorker.run_once(refund)
    assert {:ok, %{status: :cancelled, child: nil}} = ActorClient.cancel(parent, "one")
    assert {:ok, %{status: :cancelled}} = ActorClient.cancel(child, "pay")
    assert {:ok, %{status: :cancelled, child: nil}} = ActorClient.get(parent, "one")
  end

  test "a lost lease redelivers instructions and fences old reads and unobserved acknowledgements",
       %{client: client, parent: parent, local: local} do
    submit(parent, "one", 2)
    assert {:ok, _} = ActorClient.steer(parent, "one", false, instruction_id: "a")
    old = claim(client, "support")
    read = Map.put(old, "action", "readsteering")
    assert {:ok, %{data: %{"instructions" => [%{"sequence" => 1}]}}} = invoke(client, read)
    Local.advance(local, 1_000)
    owner = claim(client, "support")
    assert {:error, {409, _, %{"code" => "turn_lost"}}} = invoke(client, read)

    complete =
      Map.merge(owner, %{
        "action" => "complete",
        "result" => Wire.encode(1),
        "state" => Wire.encode(1),
        "checkpointIndex" => 0
      })

    assert {:error, {409, _, %{"code" => "steering_pending"}}} = invoke(client, complete)
    ack = Map.put(complete, "ackSteeringThrough", 1)
    assert {:error, {409, _, %{"code" => "invalid_ack"}}} = invoke(client, ack)

    assert {:ok, %{data: %{"instructions" => [%{"sequence" => 1}]}}} =
             invoke(client, Map.put(owner, "action", "readsteering"))

    assert {:ok, %{data: %{"status" => "succeeded"}}} = invoke(client, ack)

    assert {:ok, %{entries: [%{pending_instructions: 0, lease_expirations: 1}]}} =
             ActorClient.inspect(parent)
  end

  test "a late instruction requeues the same attempt and retains the uncommitted prefix",
       %{client: client, parent: parent} do
    submit(parent, "one")

    assert {:ok, _} =
             ActorClient.steer(parent, "one", %{"z" => true, "a" => 2}, instruction_id: "a")

    work =
      worker(client, fn ctx, _ ->
        {:ok, [%{sequence: 1}]} = ActorWorker.read_steering(ctx)
        {:ok, []} = ActorWorker.read_steering(ctx)
        :ok = ActorWorker.steer(ctx, nil, instruction_id: "b")
        {42, "raced"}
      end)

    assert {:ok, %{status: :queued, attempt: 1}} = ActorWorker.run_once(work)

    replacement =
      worker(client, fn ctx, _ ->
        {:ok, [%{instruction_id: "a"}, %{instruction_id: "b", instruction: nil}]} =
          ActorWorker.read_steering(ctx)

        :ok = ActorWorker.steer(ctx, false, instruction_id: "c")
        :ok = ActorWorker.checkpoint(ctx, ctx.state, "saved")
        {:ok, [%{sequence: 3, instruction: false}]} = ActorWorker.read_steering(ctx)
        {ctx.state, ctx.state}
      end)

    assert {:ok, %{status: :succeeded, result: 0, attempt: 1}} = ActorWorker.run_once(replacement)

    assert {:ok, %{status: :succeeded}} =
             ActorClient.steer(parent, "one", %{"a" => 2, "z" => true}, instruction_id: "a")

    assert {:error, {409, _, %{"code" => "instruction_conflict"}}} =
             ActorClient.steer(parent, "one", true, instruction_id: "a")

    assert {:ok, %{entries: [%{pending_instructions: 0, checkpoint_index: 1}]}} =
             ActorClient.inspect(parent)
  end

  test "a full steering inbox accepts retries and frees capacity at a checkpoint",
       %{client: client, parent: parent} do
    submit(parent, "one")

    for n <- 1..100 do
      {:ok, _} = ActorClient.steer(parent, "one", n, instruction_id: Integer.to_string(n))
    end

    assert {:ok, _} = ActorClient.steer(parent, "one", 1, instruction_id: "1")

    assert {:error, {409, _, %{"code" => "instruction_limit"}}} =
             ActorClient.steer(parent, "one", 101, instruction_id: "101")

    assert {:ok, %{entries: [%{pending_instructions: 100}]}} = ActorClient.inspect(parent)

    work =
      worker(client, fn ctx, _ ->
        {:ok, items} = ActorWorker.read_steering(ctx)
        assert Enum.map(items, &{&1.sequence, &1.instruction}) == Enum.map(1..100, &{&1, &1})
        :ok = ActorWorker.checkpoint(ctx, 100, "saved")
        :ok = ActorWorker.steer(ctx, 101, instruction_id: "101")
        {:ok, [%{sequence: 101, instruction: result}]} = ActorWorker.read_steering(ctx)
        {result, result}
      end)

    assert {:ok, %{status: :succeeded, result: 101}} = ActorWorker.run_once(work)
  end

  test "a recipient collision leaves steering and the sender's checkpoint untouched",
       %{client: client, parent: parent, child: child} do
    submit(parent, "one")
    submit(child, "existing")
    {:ok, _} = ActorClient.steer(parent, "one", 7, instruction_id: "a")

    work =
      worker(client, fn ctx, _ ->
        {:ok, [_]} = ActorWorker.read_steering(ctx)

        message = %{
          message_id: "existing",
          target_name: "refund",
          target_key: "order",
          payload: 1
        }

        ActorWorker.checkpoint(ctx, 1, "saved", messages: [message])
      end)

    assert {:error, {409, _, %{"code" => "recipient_conflict"}}} = ActorWorker.run_once(work)

    assert {:ok, %{entries: [%{pending_instructions: 1, checkpoint_index: 0}]}} =
             ActorClient.inspect(parent)
  end

  test "another sender's message ID cannot acknowledge an instruction at completion",
       %{client: client, parent: parent, child: child} do
    submit(parent, "one")
    submit(child, "two")
    {:ok, _} = ActorClient.send_intent(child, "two", "receipt", "ledger", "billing", 7)
    {:ok, _} = ActorClient.steer(parent, "one", 7, instruction_id: "a")

    work =
      worker(client, fn ctx, _ ->
        {:ok, [_]} = ActorWorker.read_steering(ctx)

        message = %{
          message_id: "receipt",
          target_name: "ledger",
          target_key: "billing",
          payload: 7
        }

        {1, "saved", [message]}
      end)

    assert {:error, {409, _, %{"code" => "message_conflict"}}} = ActorWorker.run_once(work)

    assert {:ok, %{entries: [%{pending_instructions: 1, status: :running}]}} =
             ActorClient.inspect(parent)
  end

  test "the same message ID delivers independently for each origin", %{local: local} do
    for {group, amount} <- [{"alpha", 7}, {"beta", 7}, {"gamma", 8}] do
      client = Local.client(local, group: group)
      sender = Client.actor(client, "support", "alice")
      recipient = Client.actor(client, "ledger", "billing")
      submit(sender, "one")
      {:ok, _} = ActorClient.steer(sender, "one", amount, instruction_id: "a")

      work =
        worker(client, fn ctx, _ ->
          {:ok, [%{instruction: value}]} = ActorWorker.read_steering(ctx)

          message = %{
            message_id: "receipt",
            target_name: "ledger",
            target_key: "billing",
            payload: value
          }

          {value, "saved", [message]}
        end)

      assert {:ok, %{status: :succeeded}} = ActorWorker.run_once(work)
      assert {:ok, %{entries: [%{pending_instructions: 0}]}} = ActorClient.inspect(sender)
      assert {:ok, %{input: ^amount, method: "message"}} = ActorClient.get(recipient, "receipt")
    end
  end

  test "a failed message batch cannot acknowledge steering or publish progress",
       %{client: client, parent: parent, child: child} do
    submit(parent, "one")
    {:ok, _} = ActorClient.steer(parent, "one", 7, instruction_id: "a")

    work =
      worker(client, fn ctx, _ ->
        {:ok, [_]} = ActorWorker.read_steering(ctx)
        message = %{message_id: "same", target_name: "refund", target_key: "order", payload: 1}
        ActorWorker.checkpoint(ctx, 1, "saved", messages: [message, %{message | payload: 2}])
      end)

    assert {:error, {409, _, %{"code" => "message_conflict"}}} = ActorWorker.run_once(work)

    assert {:ok, %{entries: [%{pending_instructions: 1, checkpoint_index: 0}]}} =
             ActorClient.inspect(parent)

    assert {:ok, %{entries: []}} = ActorClient.inspect(child)
  end

  test "inspection is capability advertised, scoped, bounded and payload-free",
       %{client: client, local: local, parent: parent} do
    assert Local.capability?(ActorClient.coordination_capability())
    assert Local.capability?(:object_coordination)
    assert_raise ArgumentError, fn -> ActorClient.inspect(parent, limit: 101) end
    assert_raise ArgumentError, fn -> ActorClient.inspect(parent, after_sequence: -1) end
    assert_raise ArgumentError, fn -> ActorClient.steer(parent, "one", 1, instruction_id: "") end
    submit(parent, "one")
    submit(parent, "two")
    {:ok, _} = ActorClient.suspend(parent, "one", "approval")

    assert {:ok, %{entries: [%{wait_id: "approval"}], next_sequence: 1}} =
             ActorClient.inspect(parent, limit: 1)

    assert {:ok, %{entries: [%{sequence: 2}], next_sequence: nil}} =
             ActorClient.inspect(parent, after_sequence: 1)

    assert {:ok, %{entries: []}} = ActorClient.inspect(parent, after_sequence: 2)
    other = Client.actor(Local.client(local, group: "other"), "support", "alice")
    assert {:ok, %{entries: []}} = ActorClient.inspect(other)

    request = %{"name" => "support", "key" => "alice", "action" => "inspect"}
    {:ok, %{data: page}} = invoke(client, request)
    [first, second] = page["entries"]

    for bad <- [
          Map.put(page, "key", "other"),
          Map.put(page, "entries", [second, first]),
          Map.put(page, "entries", [Map.put(first, "input", Wire.encode("data"))]),
          Map.put(page, "turnToken", "lease"),
          Map.put(page, "nextSequence", 3)
        ] do
      fake = %{client | transport: fn _, _ -> {:ok, %{data: bad}} end}

      assert {:error, :invalid_object_reply} =
               ActorClient.inspect(Client.actor(fake, "support", "alice"))
    end
  end
end
