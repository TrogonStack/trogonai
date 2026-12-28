defmodule DurableNats.ObjectProtectionTest do
  use ExUnit.Case, async: true

  alias DurableNats.Local
  alias DurableNats.Object.Inbox

  @address %{"name" => "account", "key" => "alice"}
  @clear %{"data" => "MA"}
  @sealed %{"data" => "MQ", "headers" => %{"durable-nats:key-alias" => "old"}}
  @rotated %{"data" => "Mg", "headers" => %{"durable-nats:key-alias" => "new"}}
  @job Map.put(@address, "invocationId", "job")
  @submit Map.merge(@job, %{"action" => "submit", "method" => "run", "input" => @sealed})
  @claim %{"action" => "claim", "name" => "account", "method" => "run", "leaseMs" => 1000}
  @acquire Map.merge(@address, %{"action" => "acquire", "leaseMs" => 1000})
  @commit Map.merge(@address, %{"expectedVersion" => 0, "state" => @clear})
  @key Jason.encode!(["local", "account", "alice"])
  @message_key Jason.encode!(["local", "m"])
  @empty %{
    now: 0,
    objects: %{},
    object_turns: %{},
    object_waiters: %{},
    actor_inboxes: %{},
    actor_messages: %{}
  }

  setup do
    {:ok, local} = Local.start_link()
    on_exit(fn -> Local.stop(local) end)
    %{local: local}
  end

  defp request(local, data, kind \\ "object.invoke") do
    assert {:ok, %{data: reply}} = Local.request(local, kind, data)
    reply
  end

  defp denied(local, data, kind \\ "object.invoke") do
    before = Local.snapshot(local)

    assert {:error, {409, ^kind, %{"code" => "state_protection_conflict"}}} =
             Local.request(local, kind, data)

    assert Local.snapshot(local) == before
  end

  defp owner(local) do
    request(local, @claim) |> Map.take(~w(name key invocationId turnToken checkpointIndex))
  end

  defp protected_only(local) do
    denied(local, @address, "object.get")
    denied(local, @acquire, "object.turn")
    waiter = Map.merge(@acquire, %{"action" => "enqueue", "waiterId" => "w"})
    denied(local, waiter, "object.turn")
    denied(local, %{waiter | "action" => "poll"}, "object.turn")
    withdraw = Map.merge(@address, %{"action" => "withdraw", "waiterId" => "w"})
    assert %{"granted" => false} = request(local, withdraw, "object.turn")
    release = Map.merge(@address, %{"action" => "release", "turnToken" => "stale"})
    assert %{"granted" => false} = request(local, release, "object.turn")
    denied(local, @commit, "object.commit")
    denied(local, %{@submit | "input" => @clear, "invocationId" => "next"})
  end

  test "the pending head and stored state prevent clear access across rotation", %{local: local} do
    request(local, @submit)
    protected_only(local)
    grant = owner(local)

    checkpoint =
      Map.merge(grant, %{"action" => "checkpoint", "state" => @sealed, "progress" => @sealed})

    denied(local, %{checkpoint | "state" => @clear})
    assert %{"checkpointIndex" => 1} = request(local, checkpoint)

    complete =
      Map.merge(grant, %{
        "action" => "complete",
        "checkpointIndex" => 1,
        "state" => @rotated,
        "result" => @rotated
      })

    denied(local, %{complete | "state" => @clear})
    assert %{"status" => "succeeded"} = request(local, complete)
    protected_only(local)
    assert %{"sequence" => 2} = request(local, %{@submit | "invocationId" => "next"})
    assert %{"state" => @rotated} = request(local, @claim)
  end

  test "clear turns, waiters and state exclude new protected work without blocking retries", %{
    local: local
  } do
    request(local, @submit)
    request(local, Map.put(@job, "action", "cancel"))
    next = %{@submit | "invocationId" => "next"}
    %{"turnToken" => token} = request(local, @acquire, "object.turn")
    denied(local, next)

    denied(
      local,
      Map.merge(@commit, %{"turnToken" => token, "state" => @sealed}),
      "object.turn.commit"
    )

    waiter = Map.merge(@address, %{"action" => "enqueue", "waiterId" => "w", "leaseMs" => 1000})
    assert %{"position" => 1} = request(local, waiter, "object.turn")
    release = Map.merge(@address, %{"action" => "release", "turnToken" => token})
    assert %{"granted" => true} = request(local, release, "object.turn")
    denied(local, next)
    withdraw = Map.merge(@address, %{"action" => "withdraw", "waiterId" => "w"})
    assert %{"granted" => true} = request(local, withdraw, "object.turn")
    denied(local, %{@commit | "state" => @sealed}, "object.commit")
    assert %{"committed" => true} = request(local, @commit, "object.commit")
    denied(local, next)
    assert %{"status" => "cancelled"} = request(local, @submit)
    assert %{"sequence" => 2} = request(local, %{next | "input" => @clear})
    grant = owner(local)

    complete =
      Map.merge(grant, %{
        "action" => "complete",
        "state" => @sealed,
        "result" => @clear
      })

    denied(local, complete)
    request(local, %{complete | "state" => @clear})
    assert %{"version" => 2, "state" => @clear} = request(local, @address, "object.get")
  end

  test "a protected message waits for a clear turn and its waiter to expire", %{local: local} do
    request(local, @submit)
    turn = %{@acquire | "key" => "bob"}
    request(local, turn, "object.turn")
    waiter = Map.merge(turn, %{"action" => "enqueue", "waiterId" => "w"})
    assert %{"position" => 1} = request(local, waiter, "object.turn")

    message =
      Map.merge(@job, %{
        "action" => "send",
        "messageId" => "m",
        "targetName" => "account",
        "targetKey" => "bob",
        "payload" => @sealed
      })

    denied(local, message)
    Local.advance(local, 1000)
    denied(local, message)
    Local.advance(local, 4000)
    request(local, message)

    assert %{"invocationId" => "m", "sequence" => 1} =
             request(local, %{@claim | "method" => "message"})
  end

  defp claimed(input) do
    assert {:ok, _, queued} = Inbox.dispatch(@empty, %{@submit | "input" => input})
    assert {:ok, grant, active} = Inbox.dispatch(queued, @claim)
    {active, Map.take(grant, ~w(name key invocationId turnToken checkpointIndex))}
  end

  test "checkpoint and completion reject stored state incompatible with the claimed input" do
    for {input, stored} <- [{@clear, @sealed}, {@sealed, @clear}] do
      {active, grant} = claimed(input)
      # Simulate a restored object whose format disagrees with the pending invocation.
      restored = put_in(active.objects[@key], %{version: 1, state: stored, receipts: %{}})

      for {action, field} <- [{"checkpoint", "progress"}, {"complete", "result"}] do
        write = Map.merge(grant, %{"action" => action, "state" => input, field => input})

        assert {:error, {409, "object.invoke", %{"code" => "state_protection_conflict"}},
                ^restored} =
                 Inbox.dispatch(restored, write)

        assert {:ok, _, _} = Inbox.dispatch(put_in(restored.objects[@key].state, input), write)
      end
    end
  end

  defp with_retained_message(state, payload) do
    intent = %{
      "origin" => "local",
      "messageId" => "m",
      "targetName" => "account",
      "targetKey" => "alice",
      "payload" => payload,
      "delivered" => false
    }

    put_in(state.actor_messages[@message_key], intent)
  end

  test "retained delivery checks stored state after the recipient queue drains" do
    for {stored, wrong, matching} <- [{@clear, @sealed, @clear}, {@sealed, @clear, @rotated}] do
      {active, grant} = claimed(stored)

      complete =
        Map.merge(grant, %{"action" => "complete", "state" => stored, "result" => stored})

      assert {:ok, %{"status" => "succeeded"}, done} = Inbox.dispatch(active, complete)
      refute Inbox.blocks?(done, @key)

      blocked = with_retained_message(done, wrong)
      assert ^blocked = Inbox.dispatch_messages(blocked)

      delivered = done |> with_retained_message(matching) |> Inbox.dispatch_messages()
      assert delivered.actor_messages[@message_key]["delivered"]

      assert {:ok, %{"invocationId" => "m", "sequence" => 2, "state" => ^stored}, _} =
               Inbox.dispatch(delivered, %{@claim | "method" => "message"})
    end
  end

  test "delivery rechecks retained messages against the current queue head" do
    state = with_retained_message(@empty, @clear)
    assert {:ok, _, blocked} = Inbox.dispatch(state, @submit)
    assert Inbox.dispatch_messages(blocked) == blocked
    assert {:ok, _, ready} = Inbox.dispatch(blocked, Map.put(@job, "action", "cancel"))
    delivered = Inbox.dispatch_messages(ready)

    assert {:ok, %{"invocationId" => "m", "sequence" => 2}, _} =
             Inbox.dispatch(delivered, %{@claim | "method" => "message"})
  end

  test "incompatible recipients reject the entire write and delivered retries reserve no mode", %{
    local: local
  } do
    request(local, %{@submit | "input" => @clear})
    grant = owner(local)
    request(local, %{@submit | "key" => "protected"})

    message = %{
      "messageId" => "m",
      "targetName" => "account",
      "targetKey" => "free",
      "payload" => @clear
    }

    blocked = %{message | "messageId" => "n", "targetKey" => "protected"}
    send_request = Map.merge(@job, Map.put(blocked, "action", "send"))
    denied(local, send_request)

    checkpoint =
      Map.merge(grant, %{"action" => "checkpoint", "state" => @clear, "progress" => @clear})

    sealed = %{message | "messageId" => "n", "payload" => @sealed}

    for second <- [blocked, sealed] do
      denied(local, Map.put(checkpoint, "messages", [message, second]))
      inspect_request = Map.merge(@address, %{"action" => "inspect", "key" => "free"})
      assert %{"entries" => []} = request(local, inspect_request)
    end

    request(local, Map.put(checkpoint, "messages", [message]))

    request(
      local,
      Map.merge(@job, %{"action" => "cancel", "key" => "free", "invocationId" => "m"})
    )

    complete =
      Map.merge(grant, %{
        "action" => "complete",
        "checkpointIndex" => 1,
        "state" => @clear,
        "result" => @clear,
        "messages" => [message, sealed]
      })

    assert %{"status" => "succeeded"} = request(local, complete)

    assert %{"invocationId" => "n", "sequence" => 2} =
             request(local, %{@claim | "method" => "message"})

    assert %{"status" => "succeeded"} =
             request(local, Map.merge(@job, Map.put(message, "action", "send")))

    denied(local, %{send_request | "targetKey" => "free", "messageId" => "new"})
  end
end
