defmodule DurableNats.ActorE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.{ActorClient, ActorWorker, Client, Object}

  test "Connect and NATS can resume only the current wait on the same attempt",
       %{nats_url: nats, http_url: http} do
    group = "approval-#{System.unique_integer([:positive])}"
    {:ok, client} = Client.connect(nats, http, group: group)

    review = fn ctx, _ ->
      case ctx.progress do
        nil ->
          :ok = ActorWorker.checkpoint(ctx, ctx.state, "submitted")
          {:suspend, "approval"}

        "submitted" ->
          :ok = ActorWorker.checkpoint(ctx, ctx.state, ctx.resume_value)
          {:suspend, "release"}

        approved ->
          {ctx.state, [approved, ctx.resume_value]}
      end
    end

    try do
      actor = Client.actor(client, "orders", "a")
      native = Client.actor(client, "orders", "a", transport: :nats)

      worker =
        ActorWorker.new(client, name: "orders", initial_state: 0, handlers: %{"review" => review})

      assert {:ok, _} =
               ActorClient.submit(actor, "review", nil, invocation_id: "one", max_attempts: 1)

      assert {:ok, %{wait_id: "approval"}} = ActorWorker.run_once(worker)
      assert {:error, {409, _, _}} = ActorClient.resume(native, "one", wait_id: "release")
      assert {:ok, _} = ActorClient.resume(actor, "one", "approved", wait_id: "approval")
      assert {:ok, %{wait_id: "release"}} = ActorWorker.run_once(worker)
      assert {:error, {409, _, _}} = ActorClient.resume(actor, "one", wait_id: "approval")
      assert {:ok, _} = ActorClient.resume(native, "one", false, wait_id: "release")
      assert {:error, {409, _, _}} = ActorClient.resume(native, "one", wait_id: "release")

      assert {:ok, %{status: :succeeded, attempt: 1, result: ["approved", false]}} =
               ActorWorker.run_once(worker)
    after
      Client.stop(client)
    end
  end

  test "a disconnected caller and a killed NATS worker leave recoverable work for Connect",
       %{nats_url: nats, http_url: http} do
    group = "actor-#{System.unique_integer([:positive])}"
    {:ok, sender} = Client.connect(nats, http, group: group)

    try do
      actor = Client.actor(sender, "counter", "alice")

      assert {:ok, %{status: :queued, sequence: 1}} =
               ActorClient.submit(actor, "add", 7, invocation_id: "first")

      assert {:ok, %{status: :queued, sequence: 2}} =
               ActorClient.submit(actor, "add", 3, invocation_id: "second")
    after
      Client.stop(sender)
    end

    {:ok, client} = Client.connect(nats, http, group: group)
    observer = self()

    add = fn ctx, input ->
      case ctx do
        %{checkpoint_index: 0, invocation_id: "first"} ->
          :ok = ActorWorker.checkpoint(ctx, ctx.state + input, %{"added" => true})
          send(observer, {:saved, self()})
          Process.sleep(:infinity)

        %{attempt: 2, checkpoint_index: 1, progress: %{"added" => true}} ->
          {ctx.state, ctx.state}

        %{invocation_id: "second"} ->
          {ctx.state + input, ctx.state + input}
      end
    end

    try do
      actor = Client.actor(client, "counter", "alice", transport: :nats)
      opts = [name: "counter", initial_state: 0, handlers: %{"add" => add}, lease_ms: 1_000]
      worker = ActorWorker.new(client, [transport: :nats] ++ opts)
      replacement = ActorWorker.new(client, opts)
      assert {:ok, pid} = ActorWorker.start_link(worker)
      Process.unlink(pid)
      on_exit(fn -> if Process.alive?(pid), do: ActorWorker.stop(pid) end)
      assert_receive {:saved, handler}, 5_000
      monitor = Process.monitor(handler)

      assert {:ok,
              %{
                status: :running,
                checkpoint_index: 1,
                attempt: 1,
                progress: %{"added" => true}
              }} = ActorClient.get(actor, "first")

      assert {:error, :invocation_conflict} =
               ActorClient.submit(actor, "add", 8, invocation_id: "first")

      definition =
        Object.new(
          name: "counter",
          initial_state: 0,
          handlers: %{
            "set" => fn _, value -> {value, value} end
          },
          views: %{"read" => & &1.state}
        )

      object = Client.object(client, definition, "alice")
      assert {:ok, 7} = Object.view(object, "read")
      assert {:error, :turn_busy} = Object.call(object, "set", 100)
      Process.sleep(1_200)
      assert {:ok, :idle} = ActorWorker.run_once(replacement)
      Process.exit(pid, :kill)
      assert_receive {:DOWN, ^monitor, :process, ^handler, _}, 5_000

      assert {:ok, %{status: :succeeded, result: 7, attempt: 2} = record} =
               await_work(replacement, System.monotonic_time(:millisecond) + 5_000)

      assert {:ok, ^record} = ActorClient.submit(actor, "add", 7, invocation_id: "first")
      assert {:ok, ^record} = ActorClient.cancel(actor, "first")
      assert {:ok, %{status: :succeeded, result: 10, attempt: 1}} = ActorWorker.run_once(worker)
      assert {:ok, 10} = Object.view(object, "read")
      assert {:ok, :idle} = ActorWorker.run_once(worker)
    after
      Client.stop(client)
    end
  end

  test "only compatible workers claim the head, and cancellation fences the current writer",
       %{nats_url: nats, http_url: http} do
    group = "actor-cancel-#{System.unique_integer([:positive])}"
    {:ok, client} = Client.connect(nats, http, group: group)
    observer = self()

    try do
      actor = Client.actor(client, "counter", "key", transport: :nats)
      other = Client.actor(client, "counter", "key")
      assert {:error, :invocation_not_found} = ActorClient.get(actor, "missing")
      assert {:error, :invocation_not_found} = ActorClient.cancel(other, "missing")
      assert {:ok, _} = ActorClient.submit(actor, "hold", nil, invocation_id: "one")
      assert {:ok, _} = ActorClient.submit(actor, "fail", nil, invocation_id: "two")

      worker =
        ActorWorker.new(client,
          name: "counter",
          initial_state: 0,
          handlers: %{
            "fail" => fn _, _ -> {:error, :terminal} end
          }
        )

      assert {:ok, :idle} = ActorWorker.run_once(worker)

      holding =
        ActorWorker.new(client,
          name: "counter",
          initial_state: 0,
          handlers: %{
            "hold" => fn ctx, nil ->
              :ok = ActorWorker.checkpoint(ctx, 1, nil)
              send(observer, {:holding, self()})

              receive do
                :release -> {2, nil}
              after
                5_000 -> raise "test handler timeout"
              end
            end
          }
        )

      task = Task.async(fn -> ActorWorker.run_once(holding) end)
      assert_receive {:holding, handler}, 5_000
      assert {:ok, %{status: :cancelled, checkpoint_index: 1}} = ActorClient.cancel(actor, "one")
      send(handler, :release)
      assert {:error, :turn_lost} = Task.await(task)
      assert {:ok, %{status: :failed, attempt: 1}} = ActorWorker.run_once(worker)
      assert {:ok, %{status: :failed}} = ActorClient.get(other, "two")
    after
      Client.stop(client)
    end
  end

  test "a replacement reconciles an interrupted charge against a separate provider ledger",
       %{nats_url: nats, http_url: http} do
    group = "actor-ledger-#{System.unique_integer([:positive])}"
    {:ok, client} = Client.connect(nats, http, group: group)
    {:ok, ledger} = Agent.start_link(fn -> %{charges: [], lookups: []} end)
    input = %{"amount" => 750, "currency" => "USD"}
    expected_key = Jason.encode!([group, "account", "alice", "payment-1", "charge"])

    charge = fn ctx, payment ->
      case ctx do
        %{checkpoint_index: 0} ->
          key = Jason.encode!([group, "account", ctx.key, ctx.invocation_id, "charge"])
          intent = %{"key" => key, "payment" => payment}
          :ok = ActorWorker.checkpoint(ctx, "pending", intent)
          # The provider accepts the charge before the handler records a receipt.
          Agent.update(ledger, fn log ->
            %{log | charges: [{key, payment, "receipt-1"} | log.charges]}
          end)

          Process.exit(self(), :kill)

        %{state: "pending", progress: %{"key" => key, "payment" => ^payment}} ->
          receipt =
            Agent.get_and_update(ledger, fn log ->
              match = Enum.find(log.charges, fn {k, p, _} -> k == key and p == payment end)
              {match, %{log | lookups: [key | log.lookups]}}
            end)

          case receipt do
            {^key, ^payment, id} -> {"paid", id}
            nil -> {:error, :terminal}
          end
      end
    end

    try do
      actor = Client.actor(client, "account", "alice")
      opts = [name: "account", initial_state: "open", handlers: %{"charge" => charge}]
      assert {:ok, _} = ActorClient.submit(actor, "charge", input, invocation_id: "payment-1")

      assert {:ok, %{status: :queued, attempt: 1, checkpoint_index: 1, result: nil}} =
               ActorWorker.run_once(ActorWorker.new(client, opts))

      assert {:ok, %{status: :succeeded, attempt: 2, result: "receipt-1"}} =
               ActorWorker.run_once(ActorWorker.new(client, [transport: :nats] ++ opts))

      assert %{charges: [{^expected_key, ^input, "receipt-1"}], lookups: [^expected_key]} =
               Agent.get(ledger, & &1)
    after
      Agent.stop(ledger)
      Client.stop(client)
    end
  end

  test "a checkpoint message is delivered once across NATS and Connect",
       %{nats_url: nats, http_url: http} do
    group = "actor-message-#{System.unique_integer([:positive])}"
    {:ok, client} = Client.connect(nats, http, group: group)

    try do
      source = Client.actor(client, "sender", "one", transport: :nats)

      assert {:ok, _} =
               ActorClient.submit(source, "produce", nil, invocation_id: "source-1")

      producer =
        ActorWorker.new(client,
          name: "sender",
          initial_state: 0,
          transport: :nats,
          handlers: %{
            "produce" => fn ctx, nil ->
              :ok =
                ActorWorker.checkpoint(ctx, "sent", "sent",
                  messages: [
                    %{
                      message_id: "message-1",
                      target_name: "receiver",
                      target_key: "alice",
                      payload: %{"amount" => 7}
                    }
                  ]
                )

              {ctx.state, nil}
            end
          }
        )

      assert {:ok, %{status: :succeeded}} = ActorWorker.run_once(producer)

      receiver =
        ActorWorker.new(client,
          name: "receiver",
          initial_state: 0,
          handlers: %{
            "message" => fn ctx, %{"amount" => amount} ->
              next = ctx.state + amount
              {next, next}
            end
          }
        )

      assert {:ok, %{invocation_id: "message-1", result: 7}} = ActorWorker.run_once(receiver)
      assert {:ok, :idle} = ActorWorker.run_once(receiver)

      assert {:ok, %{invocation_id: "source-1"}} =
               ActorClient.send_intent(
                 source,
                 "source-1",
                 "message-1",
                 "receiver",
                 "alice",
                 %{"amount" => 7}
               )

      assert {:ok, :idle} = ActorWorker.run_once(receiver)
    after
      Client.stop(client)
    end
  end

  defp await_work(worker, deadline) do
    result = ActorWorker.run_once(worker)

    if result == {:ok, :idle} and System.monotonic_time(:millisecond) < deadline do
      Process.sleep(50)
      await_work(worker, deadline)
    else
      result
    end
  end
end
