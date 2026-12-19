defmodule DurableNats.ObjectE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.{Client, Object}

  test "a new client reads state and original command receipts across both transports",
       %{nats_url: nats_url, http_url: http_url} do
    group = "objects-#{System.unique_integer([:positive])}"

    definition =
      Object.new(
        name: "account",
        initial_state: %{"balance" => 0},
        handlers: %{
          "deposit" => fn %{state: state}, amount ->
            next = %{"balance" => state["balance"] + amount}
            {next, next}
          end,
          "clear" => fn _ -> {nil, nil} end
        },
        views: %{"snapshot" => & &1.state}
      )

    {:ok, first} = Client.connect(nats_url, http_url, group: group)

    try do
      account = Client.object(first, definition, "alice")
      assert {:ok, %{"balance" => 0}} = Object.view(account, "snapshot")
      assert {:ok, %{"balance" => 10}} = Object.call(account, "deposit", 10, command_id: "p1")
    after
      Client.stop(first)
    end

    {:ok, replacement} = Client.connect(nats_url, http_url, group: group)

    try do
      http = Client.object(replacement, definition, "alice")
      nats = Client.object(replacement, definition, "alice", transport: :nats)
      assert {:ok, %{"balance" => 15}} = Object.call(nats, "deposit", 5, command_id: "p2")
      assert {:ok, %{"balance" => 10}} = Object.call(nats, "deposit", 10, command_id: "p1")
      assert {:ok, %{"balance" => 15}} = Object.view(http, "snapshot")
      assert {:error, :command_conflict} = Object.call(http, "deposit", 12, command_id: "p1")

      assert {:ok, %{"balance" => 0}} =
               Object.view(Client.object(replacement, definition, "bob"), "snapshot")

      assert {:ok, nil} = Object.call(nats, "clear", :no_input, command_id: "clear")
      assert {:ok, nil} = Object.view(http, "snapshot")
      assert {:ok, nil} = Object.call(http, "clear", :no_input, command_id: "clear")
    after
      Client.stop(replacement)
    end
  end

  test "Connect and NATS callers share FIFO order while the holder renews",
       %{nats_url: nats_url, http_url: http_url} do
    group = "turn-#{System.unique_integer([:positive])}"
    observer = self()

    definition =
      Object.new(
        name: "counter",
        initial_state: 0,
        handlers: %{
          "hold" => fn %{state: value} ->
            send(observer, {:holding, self()})

            receive do
              :finish -> {value + 2, value + 2}
            after
              15_000 -> raise "handler timed out"
            end
          end,
          "add" => fn %{state: value, key: key}, amount ->
            send(observer, {:entered, key, value})
            {value + amount, value + amount}
          end
        },
        views: %{"value" => & &1.state}
      )

    {:ok, first} = Client.connect(nats_url, http_url, group: group)
    {:ok, second} = Client.connect(nats_url, http_url, group: group)

    try do
      http = Client.object(first, definition, "alice")
      nats = Client.object(second, definition, "alice", transport: :nats)
      bob = Client.object(second, definition, "bob", transport: :nats)

      holder =
        Task.async(fn ->
          Object.call_exclusive(http, "hold", :no_input, lease_ms: 1_000, command_id: "first")
        end)

      assert_receive {:holding, handler}, 5_000
      assert {:ok, 0} = Object.view(nats, "value")
      assert {:ok, 10} = Object.call_exclusive(bob, "add", 10)
      assert {:error, :turn_busy} = Object.call(nats, "add", 100)
      assert {:error, :turn_busy} = Object.call(http, "add", 100)
      assert_received {:entered, "alice", 0}
      assert_received {:entered, "alice", 0}
      assert {:error, :turn_busy} = Object.call_exclusive(nats, "add", 1, wait_timeout_ms: 0)

      # Pause after the engine registers the first waiter. Later callers can
      # poll for ownership while the head has yet to ask for its turn.
      transport = fn kind, data ->
        result = Client.raw_request(first, kind, data)

        if kind == "object.turn" and data["action"] == "enqueue" do
          assert {:ok, %{data: %{"granted" => false, "position" => 1}}} = result
          send(observer, {:queued, self()})

          receive do
            :continue -> :ok
          after
            5_000 -> raise "waiter timed out"
          end
        end

        result
      end

      paused = %{http | client: %{first | transport: transport}}
      head = Task.async(fn -> Object.call_exclusive(paused, "add", 3) end)
      assert_receive {:queued, waiting}, 5_000
      waiter = Task.async(fn -> Object.call_exclusive(nats, "add", 5, command_id: "next") end)
      refute_receive {:entered, "alice", _}, 1_250
      assert {:ok, 0} = Object.view(nats, "value")
      send(handler, :finish)
      assert {:ok, 2} = Task.await(holder, 5_000)
      assert {:error, :turn_busy} = Object.call_exclusive(nats, "add", 1, wait_timeout_ms: 0)
      assert {:ok, 2} = Object.view(nats, "value")
      send(waiting, :continue)
      assert {:ok, 5} = Task.await(head, 5_000)
      assert {:ok, 10} = Task.await(waiter, 5_000)
      assert_received {:entered, "alice", 2}
      assert_received {:entered, "alice", 5}
      assert {:ok, 2} = Object.call_exclusive(nats, "hold", :no_input, command_id: "first")
      assert {:ok, 10} = Object.call(http, "add", 5, command_id: "next")
      assert {:ok, 10} = Object.view(http, "value")
      refute_received {:holding, _}
      refute_received {:entered, "alice", _}
    after
      Client.stop(second)
      Client.stop(first)
    end
  end
end
