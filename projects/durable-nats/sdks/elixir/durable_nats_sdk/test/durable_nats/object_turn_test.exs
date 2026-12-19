defmodule DurableNats.ObjectTurnTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Client, Local, Object, PayloadTooLargeError}
  alias DurableNats.Object.Wire

  @key %{"name" => "counter", "key" => "alice"}
  @acquire Map.merge(@key, %{"action" => "acquire", "leaseMs" => 1_000})

  setup do
    {:ok, local} = Local.start_link()
    on_exit(fn -> Local.stop(local) end)
    observer = self()

    counter =
      Object.new(
        name: "counter",
        initial_state: 0,
        handlers: %{
          "add" => fn %{state: state, key: key}, amount ->
            send(observer, {:add, key, state, amount})
            {state + amount, state + amount}
          end,
          "hold" => fn %{state: state} ->
            send(observer, {:holding, self(), state})

            receive do
              :complete -> {state + 1, state + 1}
            after
              10_000 -> raise "test handler timed out"
            end
          end,
          "fail" => fn _ -> raise "handler failed" end,
          "void" => fn _ -> {nil, nil} end,
          "large" => fn _ -> {String.duplicate("a", 5_000), nil} end
        },
        views: %{"state" => & &1.state}
      )

    client = Local.client(local)

    %{
      local: local,
      client: client,
      counter: counter,
      alice: Client.object(client, counter, "alice")
    }
  end

  test "only the owner can write, other keys can run and a waiting handler sees the committed state",
       %{alice: alice, client: client, counter: counter, local: local} do
    assert Local.capability?("object.turn.v1")
    assert Local.capability?("object.turn.fifo.v1")
    holder = Task.async(fn -> Object.call_exclusive(alice, "hold") end)
    assert_receive {:holding, pid, 0}, 2_000

    assert {:ok, 0} = Object.view(alice, "state")
    assert {:error, :turn_busy} = Object.call(alice, "add", 10)
    assert_receive {:add, "alice", 0, 10}

    assert {:error, :turn_busy} =
             Object.call_exclusive(alice, "add", 10, wait_timeout_ms: 0)

    refute_received {:add, "alice", 0, _}
    assert {:ok, 20} = Object.call_exclusive(Client.object(client, counter, "bob"), "add", 20)
    other = Local.client(local, group: "other")
    assert {:ok, 30} = Object.call_exclusive(Client.object(other, counter, "alice"), "add", 30)

    observer = self()

    contender =
      intercept(alice, fn
        "object.turn", %{"action" => "enqueue"}, {:ok, %{data: %{"position" => 1}}} ->
          send(observer, :busy)

        _, _, _ ->
          :ok
      end)

    waiter = Task.async(fn -> Object.call_exclusive(contender, "add", 4) end)
    assert_receive :busy, 2_000
    refute_received {:add, "alice", _, 4}
    send(pid, :complete)
    assert {:ok, 1} = Task.await(holder)
    assert {:ok, 5} = Task.await(waiter)
    assert_received {:add, "alice", 1, 4}
    refute_received {:add, "alice", _, 4}
    assert {:ok, 5} = Object.view(alice, "state")
  end

  test "a faster poller cannot pass the head, even between turns", %{alice: alice, client: client} do
    holder = Task.async(fn -> Object.call_exclusive(alice, "hold") end)
    assert_receive {:holding, handler, 0}, 2_000
    observer = self()

    paused =
      intercept(alice, fn
        "object.turn",
        %{"action" => "enqueue", "waiterId" => id},
        {:ok, %{data: %{"position" => 1}}} ->
          send(observer, {:first, self(), id})

          receive do
            :continue -> :ok
          after
            5_000 -> raise "waiter timed out"
          end

        "object.turn", %{"action" => "poll", "waiterId" => id}, _ ->
          send(observer, {:polled, id})

        _, _, _ ->
          :ok
      end)

    follower =
      intercept(alice, fn
        "object.turn",
        %{"action" => action, "waiterId" => id},
        {:ok, %{data: %{"position" => 2}}} ->
          send(observer, {action, id})

        _, _, _ ->
          :ok
      end)

    first = Task.async(fn -> Object.call_exclusive(paused, "add", 3) end)
    assert_receive {:first, pid, first_id}, 2_000
    second = Task.async(fn -> Object.call_exclusive(follower, "add", 5) end)
    assert_receive {"enqueue", second_id}, 2_000
    refute first_id == second_id
    send(handler, :complete)
    assert {:ok, 1} = Task.await(holder)
    assert_receive {"poll", ^second_id}, 2_000
    refute_received {:add, "alice", _, _}

    assert {:ok, %{data: %{"granted" => false}}} =
             Client.raw_request(client, "object.turn", @acquire)

    assert {:error, :turn_busy} = Object.call(alice, "add", 7)
    assert {:error, :turn_busy} = Object.call_exclusive(alice, "add", 7, wait_timeout_ms: 0)

    send(pid, :continue)
    assert {:ok, 4} = Task.await(first)
    assert_received {:polled, ^first_id}
    assert {:ok, 9} = Task.await(second)
    assert_received {:add, "alice", 1, 3}
    assert_received {:add, "alice", 4, 5}
  end

  test "killed callers and deadlines withdraw only their own tickets", %{alice: alice} do
    holder = Task.async(fn -> Object.call_exclusive(alice, "hold") end)
    assert_receive {:holding, handler, 0}, 2_000
    observer = self()

    waiting =
      intercept(alice, fn
        "object.turn",
        %{"action" => "enqueue", "waiterId" => id},
        {:ok, %{data: %{"position" => position}}} ->
          send(observer, {:queued, id, position})

        "object.turn",
        %{"action" => "withdraw", "waiterId" => id},
        {:ok, %{data: %{"granted" => true}}} ->
          send(observer, {:withdrawn, id})

        _, _, _ ->
          :ok
      end)

    caller = spawn(fn -> Object.call_exclusive(waiting, "add", 2, command_id: "same") end)
    assert_receive {:queued, first, 1}, 2_000

    assert {:error, :turn_busy} =
             Object.call_exclusive(waiting, "add", 2, command_id: "same", wait_timeout_ms: 0)

    assert_received {:queued, second, 2}
    refute first == second
    assert_received {:withdrawn, ^second}
    Process.exit(caller, :kill)
    assert_receive {:withdrawn, ^first}, 2_000
    send(handler, :complete)
    assert {:ok, 1} = Task.await(holder)
    refute_received {:add, "alice", _, 2}
    assert {:ok, 5} = Object.call_exclusive(alice, "add", 4, wait_timeout_ms: 0)
  end

  test "duplicate registrations retain position and only polling waiters survive expiry",
       %{client: client, local: local} do
    acquire(client)
    assert %{"position" => 1} = queue(client, "enqueue", "a")
    assert %{"position" => 2} = queue(client, "enqueue", "b")
    assert %{"position" => 1} = queue(client, "enqueue", "a")
    Local.advance(local, 2_500)
    assert %{"position" => 2} = queue(client, "poll", "b")
    Local.advance(local, 2_500)
    assert queue(client, "poll", "a") == %{"granted" => false}
    assert %{"granted" => true, "turnToken" => token} = queue(client, "poll", "b")
    assert %{"granted" => false} = queue(client, "withdraw", "b")
    Local.advance(local, 900)
    assert %{"turnToken" => ^token} = queue(client, "enqueue", "b")
    Local.advance(local, 900)
    assert %{"turnToken" => ^token} = queue(client, "poll", "b")
    assert %{"position" => 1} = queue(client, "enqueue", "c")
  end

  test "abandoned waiters release payload space and cannot block receipt replay",
       %{client: client, local: local} do
    data = Wire.commit(Map.put(@key, "commandId", "a"), 0, 1, 1, String.duplicate("0", 64))

    assert {:ok, %{data: %{"committed" => true}}} =
             Client.raw_request(client, "object.commit", data)

    baseline = Local.payload_size(local)
    acquire(client)
    assert %{"position" => 1} = queue(client, "enqueue", "waiting")
    Local.advance(local, 1_000)
    assert Local.payload_size(local) > baseline

    assert {:ok, %{data: %{"duplicate" => true}}} =
             Client.raw_request(client, "object.commit", data)

    Local.advance(local, 4_000)
    assert Local.payload_size(local) == baseline

    assert {:ok, %{data: %{"committed" => true}}} =
             Client.raw_request(client, "object.commit", Wire.commit(@key, 1, 2, 2, nil))
  end

  test "an expired ticket fails the call without rejoining", %{
    alice: alice,
    client: client,
    local: local
  } do
    acquire(client)

    handle =
      intercept(alice, fn
        "object.turn", %{"action" => "enqueue"}, _ -> Local.advance(local, 5_000)
        _, _, _ -> :ok
      end)

    assert {:error, :turn_lost} = Object.call_exclusive(handle, "add", 1)
    refute_received {:add, "alice", _, _}
    assert {:ok, 2} = Object.call_exclusive(alice, "add", 2, wait_timeout_ms: 0)
  end

  test "lost poll replies trigger withdrawal and preserve the transport failure",
       %{alice: alice, client: client, local: local} do
    acquire(client)

    transport = fn
      "object.turn", %{"action" => "poll"} -> {:error, :timeout}
      kind, data -> alice.client.transport.(kind, data)
    end

    handle = %{alice | client: %{alice.client | transport: transport}}
    assert {:error, :timeout} = Object.call_exclusive(handle, "add", 5)
    Local.advance(local, 1_000)
    assert {:ok, 4} = Object.call_exclusive(alice, "add", 4, wait_timeout_ms: 0)
  end

  test "lost commit reply and cross-mode retries reuse one command without repeating the handler",
       %{alice: alice} do
    lost = %{
      alice.client
      | transport: fn kind, data ->
          reply = alice.client.transport.(kind, data)
          if kind == "object.turn.commit", do: {:error, :timeout}, else: reply
        end
    }

    opts = [command_id: "p1", wait_timeout_ms: 0]
    assert {:error, :timeout} = Object.call_exclusive(%{alice | client: lost}, "add", 2, opts)
    assert_received {:add, "alice", 0, 2}

    assert {:ok, 7} = Object.call(alice, "add", 5, command_id: "p2")
    assert {:ok, 2} = Object.call_exclusive(alice, "add", 2, opts)
    assert {:ok, 2} = Object.call(alice, "add", 2, command_id: "p1")
    assert {:ok, 7} = Object.call_exclusive(alice, "add", 5, command_id: "p2")
    assert {:error, :command_conflict} = Object.call_exclusive(alice, "add", 3, opts)
    refute_received {:add, "alice", _, 2}
    refute_received {:add, "alice", _, 3}
    assert {:ok, 7} = Object.view(alice, "state")
    assert {:ok, nil} = Object.call_exclusive(alice, "void", :no_input, command_id: "v")
    assert {:ok, nil} = Object.call(alice, "void", :no_input, command_id: "v")
  end

  test "renews during a blocked handler and releases after the commit",
       %{alice: alice, local: local} do
    observer = self()

    handle =
      intercept(alice, fn
        "object.turn", %{"action" => "renew"}, {:ok, %{data: %{"granted" => true}}} ->
          send(observer, :renewed)

        _, _, _ ->
          :ok
      end)

    holder =
      Task.async(fn -> Object.call_exclusive(handle, "hold", :no_input, lease_ms: 1_000) end)

    assert_receive {:holding, pid, 0}, 2_000
    Local.advance(local, 800)
    assert_receive :renewed, 2_000
    Local.advance(local, 500)
    assert {:error, :turn_busy} = Object.call_exclusive(alice, "add", 1, wait_timeout_ms: 0)
    send(pid, :complete)
    assert {:ok, 1} = Task.await(holder)
    assert {:ok, 2} = Object.call_exclusive(alice, "add", 1, wait_timeout_ms: 0)
  end

  test "expiry fences the first owner even when a new owner has not changed the version",
       %{local: local, client: client} do
    first = acquire(client)
    Local.advance(local, 1_000)
    second = acquire(client)
    refute first == second

    for action <- ["renew", "release"] do
      data = Map.merge(@key, %{"action" => action, "turnToken" => first})
      data = if action == "renew", do: Map.put(data, "leaseMs", 1_000), else: data

      assert {:ok, %{data: %{"granted" => false}}} =
               Client.raw_request(client, "object.turn", data)
    end

    commit = Wire.commit(@key, 0, 1, nil, nil)

    assert {:error, {409, "object.turn.commit", %{"code" => "turn_lost"}}} =
             Client.raw_request(client, "object.turn.commit", Map.put(commit, "turnToken", first))

    assert {:ok, %{data: %{"committed" => true}}} =
             Client.raw_request(
               client,
               "object.turn.commit",
               Map.put(commit, "turnToken", second)
             )

    assert {:error, {409, "object.turn.commit", %{"code" => "turn_lost"}}} =
             Client.raw_request(
               client,
               "object.turn.commit",
               Map.put(commit, "turnToken", second)
             )
  end

  test "a lost renewal aborts a blocked handler and leaves its successor untouched",
       %{local: local, alice: alice, client: client} do
    owner = Task.async(fn -> Object.call_exclusive(alice, "hold", :no_input, lease_ms: 1_000) end)
    assert_receive {:holding, pid, 0}, 2_000
    monitor = Process.monitor(pid)
    Local.advance(local, 1_000)
    _token = acquire(client)
    assert {:error, :turn_lost} = Task.await(owner)
    assert_receive {:DOWN, ^monitor, :process, ^pid, :killed}, 2_000
    assert {:error, :turn_busy} = Object.call_exclusive(alice, "add", 1, wait_timeout_ms: 0)
    assert {:ok, 0} = Object.view(alice, "state")
  end

  test "a caller killed during a handler releases promptly and stops renewal", %{alice: alice} do
    caller = spawn(fn -> Object.call_exclusive(alice, "hold") end)
    assert_receive {:holding, pid, 0}, 2_000
    monitor = Process.monitor(pid)
    Process.exit(caller, :kill)
    assert_receive {:DOWN, ^monitor, :process, ^pid, :killed}, 2_000
    assert {:ok, 2} = Object.call_exclusive(alice, "add", 2, wait_timeout_ms: 2_000)
  end

  test "exceptions and oversized writes preserve state and relinquish the lease",
       %{alice: alice, local: local, counter: counter} do
    assert_raise RuntimeError, "handler failed", fn -> Object.call_exclusive(alice, "fail") end
    assert Local.snapshot(local).objects == %{}

    {:ok, small} = Local.start_link(payload_limit: 500)
    on_exit(fn -> Local.stop(small) end)
    key = Client.object(Local.client(small), counter, "small")

    assert {:error, %PayloadTooLargeError{operation: "object.turn.commit"}} =
             Object.call_exclusive(key, "large", :no_input, command_id: "too-large")

    assert Local.snapshot(small).objects == %{}
    assert {:ok, 1} = Object.call_exclusive(key, "add", 1, wait_timeout_ms: 0)
  end

  test "a killed handler releases ownership without waiting for lease expiry", %{alice: alice} do
    caller = Task.async(fn -> Object.call_exclusive(alice, "hold") end)
    assert_receive {:holding, pid, 0}, 2_000
    Process.exit(pid, :kill)
    assert {:error, {:handler_stopped, :killed}} = Task.await(caller)
    assert {:ok, 4} = Object.call_exclusive(alice, "add", 4, wait_timeout_ms: 0)
  end

  test "a failed renewal or an unexpected replacement token aborts the attempt", %{alice: alice} do
    for {failure, reason} <- [
          {{:error, :timeout}, :timeout},
          {{:ok, %{data: %{"granted" => true, "turnToken" => "unexpected"}}},
           :invalid_object_reply}
        ] do
      transport = fn
        "object.turn", %{"action" => "renew"} -> failure
        kind, data -> alice.client.transport.(kind, data)
      end

      handle = %{alice | client: %{alice.client | transport: transport}}

      caller =
        Task.async(fn -> Object.call_exclusive(handle, "hold", :no_input, lease_ms: 1_000) end)

      assert_receive {:holding, pid, 0}, 2_000
      monitor = Process.monitor(pid)
      assert {:error, ^reason} = Task.await(caller)
      assert_receive {:DOWN, ^monitor, :process, ^pid, :killed}, 2_000
      assert {:ok, 0} = Object.view(alice, "state")
    end
  end

  test "invalid ticket requests cannot queue or acquire a turn", %{client: client} do
    valid = Map.merge(@acquire, %{"action" => "enqueue", "waiterId" => "id"})

    for data <- [
          Map.delete(valid, "waiterId"),
          %{valid | "waiterId" => ""},
          %{valid | "waiterId" => "bad" <> <<0>>},
          %{valid | "waiterId" => String.duplicate("é", 129)},
          %{valid | "action" => "acquire"},
          %{valid | "action" => "withdraw"},
          Map.delete(%{valid | "action" => "poll"}, "leaseMs"),
          Map.put(valid, "turnToken", "1")
        ] do
      assert {:error, {400, "object.turn", _}} = Client.raw_request(client, "object.turn", data)
    end

    assert %{"granted" => true} = queue(client, "enqueue", String.duplicate("é", 128))
  end

  test "the two commit endpoints require the matching token shape", %{client: client} do
    token = acquire(client)
    data = Wire.commit(@key, 0, 1, nil, nil)

    assert {:error, {400, "object.turn.commit", _}} =
             Client.raw_request(client, "object.turn.commit", data)

    assert {:error, {400, "object.commit", _}} =
             Client.raw_request(client, "object.commit", Map.put(data, "turnToken", token))
  end

  test "malformed grants and invalid options cannot start handlers", %{alice: alice} do
    for body <- [
          %{},
          %{"granted" => true},
          %{"granted" => false},
          %{"granted" => true, "turnToken" => ""},
          %{"granted" => true, "turnToken" => "1", "position" => 1},
          %{"granted" => false, "position" => 0},
          %{"granted" => false, "position" => "1"},
          %{"granted" => false, "position" => 4_294_967_296},
          %{"granted" => false, "turnToken" => "1"}
        ] do
      bad = %{alice.client | transport: fn "object.turn", _ -> {:ok, %{data: body}} end}

      assert {:error, :invalid_object_reply} =
               Object.call_exclusive(%{alice | client: bad}, "add", 1)
    end

    for opts <- [[lease_ms: 999], [lease_ms: 300_001], [wait_timeout_ms: -1]] do
      assert_raise ArgumentError, fn -> Object.call_exclusive(alice, "add", 1, opts) end
    end

    refute_received {:add, _, _, _}
  end

  defp queue(client, action, id) do
    data = Map.merge(@key, %{"action" => action, "waiterId" => id})
    data = if action == "withdraw", do: data, else: Map.put(data, "leaseMs", 1_000)
    assert {:ok, %{data: reply}} = Client.raw_request(client, "object.turn", data)
    reply
  end

  defp acquire(client) do
    assert {:ok, %{data: %{"granted" => true, "turnToken" => token}}} =
             Client.raw_request(client, "object.turn", @acquire)

    token
  end

  defp intercept(handle, observer) do
    transport = fn kind, data ->
      result = handle.client.transport.(kind, data)
      observer.(kind, data, result)
      result
    end

    %{handle | client: %{handle.client | transport: transport}}
  end
end
