defmodule DurableNats.ResourceBoundsTest do
  use ExUnit.Case, async: false

  alias DurableNats.ResourceBoundsSupport
  alias DurableNats.{Client, Codec, Context, Handle, LazyNats, RetryPolicy, Worker}

  @group "resource-bounds"
  @fixture_path Path.expand("../fixtures/resource_bounds/plateau.json", __DIR__)

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(opts), do: GenServer.start_link(__MODULE__, opts)

    def snapshot(pid), do: GenServer.call(pid, :snapshot)

    def deliver(pid, subject, body), do: GenServer.call(pid, {:deliver, subject, body})

    @impl true
    def init(opts) do
      {:ok, %{owner: Keyword.get(opts, :owner), subscriptions: %{}}}
    end

    @impl true
    def handle_call({:subscribe, subject, group}, {subscriber, _tag}, state) do
      sid = make_ref()
      monitor = Process.monitor(subscriber)

      subscription = %{
        subject: subject,
        group: group,
        subscriber: subscriber,
        monitor: monitor
      }

      {:reply, {:ok, sid}, put_in(state.subscriptions[sid], subscription)}
    end

    def handle_call({:unsubscribe, sid}, _from, state) do
      case Map.pop(state.subscriptions, sid) do
        {nil, subscriptions} ->
          {:reply, :ok, %{state | subscriptions: subscriptions}}

        {%{monitor: monitor}, subscriptions} ->
          Process.demonitor(monitor, [:flush])
          {:reply, :ok, %{state | subscriptions: subscriptions}}
      end
    end

    def handle_call(:snapshot, _from, state) do
      subscriptions = Map.values(state.subscriptions)

      snapshot = %{
        subscriptions: length(subscriptions),
        worker_subscriptions:
          Enum.count(subscriptions, &String.starts_with?(&1.subject, "workers.")),
        inbox_subscriptions:
          Enum.count(subscriptions, &String.starts_with?(&1.subject, "_INBOX.")),
        queued_messages:
          Enum.reduce(subscriptions, 0, fn %{subscriber: subscriber}, total ->
            case Process.info(subscriber, :message_queue_len) do
              {:message_queue_len, count} -> total + count
              nil -> total
            end
          end)
      }

      {:reply, snapshot, state}
    end

    def handle_call({:deliver, subject, body}, _from, state) do
      for %{subject: ^subject, subscriber: subscriber} <- Map.values(state.subscriptions) do
        send(subscriber, {:msg, %{subject: subject, body: body}})
      end

      {:reply, :ok, state}
    end

    @impl true
    def handle_info({:DOWN, ref, :process, _pid, _reason}, state) do
      subscriptions =
        Enum.reduce(state.subscriptions, %{}, fn
          {_sid, %{monitor: ^ref}}, acc -> acc
          {sid, subscription}, acc -> Map.put(acc, sid, subscription)
        end)

      {:noreply, %{state | subscriptions: subscriptions}}
    end

    def handle_info(_message, state), do: {:noreply, state}
  end

  defmodule FakeConnection do
    @moduledoc false
    use GenServer

    def start_link, do: GenServer.start_link(__MODULE__, nil)
    def start, do: GenServer.start(__MODULE__, nil)

    @impl true
    def init(nil), do: {:ok, nil}

    @impl true
    def handle_call({:sub, _subscriber, _topic, _opts}, _from, state),
      do: {:reply, {:ok, make_ref()}, state}

    def handle_call({:unsub, _sid, _opts}, _from, state), do: {:reply, :ok, state}
    def handle_call({:pub, _topic, _message, _opts}, _from, state), do: {:reply, :ok, state}
    def handle_call(:stop, _from, state), do: {:stop, :normal, :ok, state}
  end

  defmodule Engine do
    @moduledoc false

    use Agent

    def start_link(opts \\ []) do
      roots = Keyword.get(opts, :roots, [])

      Agent.start_link(fn ->
        %{promises: Map.new(roots, &{&1.id, &1}), requests: [], tasks: %{}, listeners: %{}}
      end)
    end

    def request(engine, kind, data) do
      Agent.get_and_update(engine, fn state ->
        state = %{state | requests: [{kind, data} | state.requests]}
        apply_request(kind, data, state)
      end)
    end

    def promise(engine, id), do: Agent.get(engine, & &1.promises[id])

    def durable_counts(engine) do
      Agent.get(engine, fn state ->
        %{
          promises: map_size(state.promises),
          tasks: map_size(state.tasks),
          listener_addresses:
            Enum.reduce(state.listeners, 0, fn {_id, addresses}, total ->
              total + length(Enum.uniq(addresses))
            end),
          requests: length(state.requests)
        }
      end)
    end

    def suspended?(engine, id) do
      Agent.get(engine, fn state -> Map.has_key?(state.tasks, {:suspended, id}) end)
    end

    def listeners(engine) do
      Agent.get(engine, fn state ->
        state.listeners |> Map.values() |> List.flatten() |> Enum.uniq()
      end)
    end

    defp apply_request("promise.get", %{"id" => id}, state) do
      reply =
        case state.promises[id] do
          nil -> {:error, {404, "promise.get", "not found"}}
          promise -> {:ok, %{data: %{promise: promise}}}
        end

      {reply, state}
    end

    defp apply_request("promise.create", data, state) do
      {promise, state} = create(data, state)
      {{:ok, %{data: %{promise: promise}}}, state}
    end

    defp apply_request("promise.settle", data, state) do
      {promise, state} = settle(data, state)
      {{:ok, %{data: %{promise: promise}}}, state}
    end

    defp apply_request(
           "promise.register_listener",
           %{"awaited" => id, "address" => address},
           state
         ) do
      promise = state.promises[id]
      listeners = Map.update(state.listeners, id, [address], &[address | &1])
      {{:ok, %{data: %{promise: promise}}}, %{state | listeners: listeners}}
    end

    defp apply_request("promise.register_callback", _data, state) do
      {{:ok, %{data: %{}}}, state}
    end

    defp apply_request("task.acquire", %{"id" => id, "version" => version}, state) do
      case state.promises[id] do
        nil ->
          {{:error, {404, "task.acquire", "not found"}}, state}

        promise ->
          task = %{id: id, state: "acquired", version: version + 1}
          response = %{data: %{task: task, promise: promise, preload: []}}
          {{:ok, response}, put_in(state.tasks[{:acquired, id}], task)}
      end
    end

    defp apply_request("task.suspend", %{"id" => id}, state) do
      {{:ok, %{head: %{status: 200}, data: %{}}}, put_in(state.tasks[{:suspended, id}], true)}
    end

    defp apply_request("task.fulfill", %{"action" => %{"data" => data}}, state) do
      {_promise, state} = settle(data, state)
      {{:ok, %{data: %{}}}, state}
    end

    defp apply_request("task.release", _data, state), do: {{:ok, %{data: %{}}}, state}
    defp apply_request("task.heartbeat", _data, state), do: {{:ok, %{data: %{}}}, state}

    defp apply_request(
           "task.fence",
           %{"action" => %{"kind" => "promise.create", "data" => data}},
           state
         ) do
      {promise, state} = create(data, state)
      response = %{data: %{action: %{data: %{promise: promise}}, preload: []}}
      {{:ok, response}, state}
    end

    defp apply_request(
           "task.fence",
           %{"action" => %{"kind" => "promise.settle", "data" => data}},
           state
         ) do
      {promise, state} = settle(data, state)
      response = %{data: %{action: %{data: %{promise: promise}}, preload: []}}
      {{:ok, response}, state}
    end

    defp apply_request(_kind, _data, state), do: {{:ok, %{data: %{}}}, state}

    defp create(data, state) do
      id = data["id"]

      case state.promises[id] do
        nil ->
          promise = %{
            id: id,
            state: "pending",
            param: data["param"] || %{},
            value: %{},
            tags: data["tags"] || %{},
            timeoutAt: data["timeoutAt"] || 0,
            createdAt: 0
          }

          {promise, put_in(state.promises[id], promise)}

        promise ->
          {promise, state}
      end
    end

    defp settle(%{"id" => id} = data, state) do
      case state.promises[id] do
        nil ->
          {nil, state}

        promise ->
          settled =
            promise
            |> Map.put(:state, data["state"])
            |> Map.put(:value, data["value"] || %{})
            |> Map.put(:settledAt, 1)

          state = put_in(state.promises[id], settled)
          {settled, %{state | listeners: Map.delete(state.listeners, id)}}
      end
    end
  end

  defp start_client do
    {:ok, engine} = Engine.start_link()
    {:ok, nats} = FakeNats.start_link(owner: self())

    client = %Client{
      group: @group,
      origin: @group,
      http_url: "http://unused",
      lazy_nats: nats,
      transport: fn kind, data -> Engine.request(engine, kind, data) end
    }

    on_exit(fn ->
      if Process.alive?(nats), do: GenServer.stop(nats)
      if Process.alive?(engine), do: Agent.stop(engine)
    end)

    %{engine: engine, nats: nats, client: client}
  end

  defp start_worker(harness, opts) do
    functions =
      Keyword.get(opts, :functions, %{
        "workflow" => fn ctx, [value] ->
          {:ok, child} = Context.run(ctx, "child", [value])
          child
        end,
        "child" => fn _ctx, [value] -> value * 2 end
      })

    worker_opts =
      [
        group: @group,
        pid: "resource-bounds-worker",
        operational_events: fn _event -> :ok end
      ]
      |> Keyword.merge(Keyword.get(opts, :worker_opts, []))

    {:ok, worker} = Worker.start_link(harness.client, functions, worker_opts)

    on_exit(fn ->
      if Process.alive?(worker) do
        try do
          Worker.stop(worker, 1_000)
        catch
          :exit, _ -> :ok
        end
      end
    end)

    Map.put(harness, :worker, worker)
  end

  defp start_harness(opts \\ []) do
    start_client() |> start_worker(opts)
  end

  defp deliver(harness, task_id, version) do
    body =
      Jason.encode!(%{
        "kind" => "execute",
        "data" => %{"task" => %{"id" => task_id, "version" => version}}
      })

    FakeNats.deliver(harness.nats, Client.worker_subject(@group), body)
  end

  defp run_cycle(harness, id, value) do
    assert {:ok, _promise} =
             Client.start_workflow(harness.client, id, "workflow", param: Codec.encode([value]))

    deliver(harness, id, 0)

    assert ResourceBoundsSupport.wait_until(fn -> Engine.suspended?(harness.engine, id) end)
    assert ResourceBoundsSupport.wait_until(fn -> worker_counts(harness).monitors == 0 end)

    assert {:ok, _child} =
             Client.resolve_promise(harness.client, "#{id}/0", Codec.encode(value * 2))

    deliver(harness, id, 1)

    assert ResourceBoundsSupport.wait_until(fn ->
             case Engine.promise(harness.engine, id) do
               %{state: "resolved"} -> true
               _ -> false
             end
           end)

    assert ResourceBoundsSupport.wait_until(fn -> worker_counts(harness).monitors == 0 end)
    :ok
  end

  defp worker_counts(harness), do: Worker.resource_counts_for_test(harness.worker)

  defp snapshot(harness) do
    snapshot = %{
      nats: FakeNats.snapshot(harness.nats),
      direct_children: ResourceBoundsSupport.direct_children(self()),
      engine: Engine.durable_counts(harness.engine)
    }

    if Map.has_key?(harness, :worker) do
      Map.merge(snapshot, %{
        worker: worker_counts(harness),
        registered_names:
          ResourceBoundsSupport.registered_names([harness.worker, harness.client.lazy_nats])
      })
    else
      Map.put(
        snapshot,
        :registered_names,
        ResourceBoundsSupport.registered_names([harness.client.lazy_nats])
      )
    end
  end

  test "fixed suspend and resume workload reaches a per-process plateau at N and 2N" do
    harness = start_harness()
    :ok = run_cycle(harness, "warmup", 1)
    baseline = snapshot(harness)
    IO.puts("MEASURED baseline " <> Jason.encode!(baseline))

    for index <- 1..4, do: run_cycle(harness, "n-#{index}", index)
    at_n = snapshot(harness)
    IO.puts("MEASURED n " <> Jason.encode!(at_n))

    for index <- 5..8, do: run_cycle(harness, "n-#{index}", index)
    at_double_n = snapshot(harness)
    IO.puts("MEASURED double_n " <> Jason.encode!(at_double_n))

    assert Map.delete(at_n, :engine) == Map.delete(baseline, :engine)
    assert Map.delete(at_double_n, :engine) == Map.delete(at_n, :engine)

    assert_fixture("suspend_resume.start", baseline)
    assert_fixture("suspend_resume.n", at_n)
    assert_fixture("suspend_resume.double_n", at_double_n)

    assert at_n.engine.promises - baseline.engine.promises == 8
    assert at_double_n.engine.promises - at_n.engine.promises == 8
    assert at_n.engine.tasks - baseline.engine.tasks == 8
    assert at_double_n.engine.tasks - at_n.engine.tasks == 8
  end

  test "abandoned result waits release caller resources and listener addresses at settlement" do
    for count <- [4, 8] do
      %{baseline: baseline, after_waits: after_waits, after_completion: after_completion} =
        measure_abandoned_waits(count)

      IO.puts("MEASURED abandoned_#{count}_baseline " <> Jason.encode!(baseline))
      IO.puts("MEASURED abandoned_#{count}_after_waits " <> Jason.encode!(after_waits))

      IO.puts("MEASURED abandoned_#{count}_after_completion " <> Jason.encode!(after_completion))

      assert after_waits.engine.listener_addresses == count
      assert after_completion.engine.listener_addresses == 0

      assert Map.delete(after_waits, :engine) == Map.delete(baseline, :engine)
      assert Map.delete(after_completion, :engine) == Map.delete(baseline, :engine)

      assert_fixture("abandoned.#{count}.baseline", baseline)
      assert_fixture("abandoned.#{count}.after_waits", after_waits)
      assert_fixture("abandoned.#{count}.after_completion", after_completion)
    end
  end

  defp measure_abandoned_waits(count) do
    harness = start_client()
    baseline = snapshot(harness)

    ids =
      for index <- 1..count do
        id = "abandoned-#{count}-#{index}"

        assert {:ok, _promise} =
                 Client.start_workflow(harness.client, id, "workflow",
                   param: Codec.encode([index])
                 )

        id
      end

    for id <- ids do
      assert {:error, :timeout} = Handle.result(Handle.new(id, harness.client), 100)
    end

    assert ResourceBoundsSupport.wait_until(fn ->
             FakeNats.snapshot(harness.nats).subscriptions == 0 and
               ResourceBoundsSupport.direct_children(self()) == baseline.direct_children
           end)

    after_waits = snapshot(harness)

    for id <- ids do
      assert {:ok, _promise} = Client.resolve_promise(harness.client, id, Codec.encode(:done))
    end

    assert ResourceBoundsSupport.wait_until(fn ->
             Engine.durable_counts(harness.engine).listener_addresses == 0
           end)

    after_completion = snapshot(harness)

    result = %{baseline: baseline, after_waits: after_waits, after_completion: after_completion}
    stop_client_harness(harness)
    result
  end

  defp stop_client_harness(harness) do
    if Process.alive?(harness.nats), do: GenServer.stop(harness.nats)
    if Process.alive?(harness.engine), do: Agent.stop(harness.engine)
    :ok
  end

  test "a drained worker stop leaves no worker process, timer, subscription, or listener" do
    owner = self()

    gated = fn _ctx, _args ->
      send(owner, {:handler_started, self()})

      receive do
        :release -> :done
      end
    end

    harness =
      start_harness(
        functions: %{"gated" => gated},
        worker_opts: [max_concurrency: 1]
      )

    worker_state = :sys.get_state(harness.worker)
    process_owner = worker_state.process_owner
    task_supervisor = worker_state.supervisor
    started = snapshot(harness)

    for id <- ["running", "queued"] do
      assert {:ok, _promise} =
               Client.start_workflow(harness.client, id, "gated", param: Codec.encode([]))
    end

    deliver_task(harness, "running", 0)
    assert_receive {:handler_started, handler}, 2_000

    deliver_task(harness, "queued", 0)
    assert ResourceBoundsSupport.wait_until(fn -> worker_counts(harness).pending == 1 end)
    before_stop = snapshot(harness)
    stopping = Task.async(fn -> Worker.stop(harness.worker, 5_000) end)

    assert ResourceBoundsSupport.wait_until(fn ->
             FakeNats.snapshot(harness.nats).worker_subscriptions == 0
           end)

    send(handler, :release)
    assert Task.await(stopping, 5_000) == :ok

    immediate = %{
      worker_alive: Process.alive?(harness.worker),
      process_owner_alive: Process.alive?(process_owner),
      task_supervisor_alive: Process.alive?(task_supervisor),
      direct_children: ResourceBoundsSupport.direct_children(self()),
      nats: FakeNats.snapshot(harness.nats),
      registered_names:
        ResourceBoundsSupport.registered_names([
          harness.worker,
          process_owner,
          task_supervisor,
          harness.client.lazy_nats
        ])
    }

    IO.puts("MEASURED busy_stop_started " <> Jason.encode!(started))
    IO.puts("MEASURED busy_stop_before " <> Jason.encode!(before_stop))
    IO.puts("MEASURED busy_stop_immediate " <> Jason.encode!(immediate))

    assert_fixture("busy_stop.started", started)
    assert_fixture("busy_stop.before", before_stop)
    assert_fixture("busy_stop.immediate", immediate)

    assert ResourceBoundsSupport.wait_until(fn ->
             not Process.alive?(process_owner) and not Process.alive?(task_supervisor)
           end)

    after_stop = %{
      direct_children: ResourceBoundsSupport.direct_children(self()),
      nats: FakeNats.snapshot(harness.nats),
      registered_names:
        ResourceBoundsSupport.registered_names([
          harness.worker,
          process_owner,
          task_supervisor,
          harness.client.lazy_nats
        ])
    }

    IO.puts("MEASURED busy_stop_after " <> Jason.encode!(after_stop))

    assert immediate.nats.worker_subscriptions == 0
    assert after_stop.direct_children == 2
    assert after_stop.nats.subscriptions == 0
    assert after_stop.registered_names == 0

    assert_fixture("busy_stop.after", after_stop)
  end

  test "a worker stop during a half-processed delivery leaves no worker resources and a replacement starts clean" do
    owner = self()
    harness = start_client()

    transport =
      fn kind, data ->
        if kind == "task.acquire" and data["id"] == "half" do
          send(owner, {:acquire_started, self()})

          receive do
            :continue -> :ok
          end
        end

        Engine.request(harness.engine, kind, data)
      end

    harness =
      start_worker(%{harness | client: %{harness.client | transport: transport}},
        functions: %{"gated" => fn _ctx, _args -> :done end}
      )

    worker_state = :sys.get_state(harness.worker)
    process_owner = worker_state.process_owner
    task_supervisor = worker_state.supervisor

    assert {:ok, _promise} =
             Client.start_workflow(harness.client, "half", "gated", param: Codec.encode([]))

    deliver_task(harness, "half", 0)
    assert_receive {:acquire_started, acquirer}, 2_000

    before_stop = snapshot(harness)
    IO.puts("MEASURED half_processed_before " <> Jason.encode!(before_stop))

    stopping = Task.async(fn -> Worker.stop(harness.worker, 5_000) end)

    assert ResourceBoundsSupport.wait_until(fn ->
             FakeNats.snapshot(harness.nats).worker_subscriptions == 0
           end)

    send(acquirer, :continue)
    assert Task.await(stopping, 5_000) == :ok

    immediate = %{
      worker_alive: Process.alive?(harness.worker),
      process_owner_alive: Process.alive?(process_owner),
      task_supervisor_alive: Process.alive?(task_supervisor),
      direct_children: ResourceBoundsSupport.direct_children(self()),
      nats: FakeNats.snapshot(harness.nats),
      registered_names:
        ResourceBoundsSupport.registered_names([
          harness.worker,
          process_owner,
          task_supervisor,
          harness.client.lazy_nats
        ])
    }

    IO.puts("MEASURED half_processed_immediate " <> Jason.encode!(immediate))

    assert_fixture("half_processed.before", before_stop)
    assert_fixture("half_processed.immediate", immediate)

    assert immediate.worker_alive == false
    assert immediate.process_owner_alive == false
    assert immediate.task_supervisor_alive == false
    assert immediate.direct_children == 2
    assert immediate.nats.subscriptions == 0
    assert immediate.registered_names == 0

    replacement =
      start_worker(harness, functions: %{"gated" => fn _ctx, _args -> :done end})

    replacement_state = :sys.get_state(replacement.worker)

    assert FakeNats.snapshot(harness.nats).worker_subscriptions == 1
    assert worker_counts(replacement).monitors == 0
    assert worker_counts(replacement).task_children == 0
    assert replacement_state.process_owner != process_owner

    :ok = Worker.stop(replacement.worker, 5_000)
  end

  test "a caller cancelled during a result wait releases its local resources" do
    harness = start_client()
    baseline = snapshot(harness)
    id = "cancelled-wait"

    assert {:ok, _promise} =
             Client.start_workflow(harness.client, id, "workflow", param: Codec.encode([1]))

    waiter = Task.async(fn -> Handle.result(Handle.new(id, harness.client), 60_000) end)

    assert ResourceBoundsSupport.wait_until(fn ->
             Engine.durable_counts(harness.engine).listener_addresses == 1
           end)

    assert ResourceBoundsSupport.wait_until(fn ->
             FakeNats.snapshot(harness.nats).inbox_subscriptions == 1
           end)

    _ = Task.shutdown(waiter, :brutal_kill)

    assert ResourceBoundsSupport.wait_until(fn ->
             FakeNats.snapshot(harness.nats).subscriptions == 0 and
               ResourceBoundsSupport.direct_children(self()) == baseline.direct_children
           end)

    after_cancel = snapshot(harness)
    IO.puts("MEASURED cancelled_wait_after_cancel " <> Jason.encode!(after_cancel))

    assert after_cancel.engine.listener_addresses == 1
    assert after_cancel.nats.subscriptions == 0

    assert_fixture("cancelled_wait.after_cancel", after_cancel)

    assert {:ok, _promise} =
             Client.resolve_promise(harness.client, id, Codec.encode(:done))

    assert ResourceBoundsSupport.wait_until(fn ->
             Engine.durable_counts(harness.engine).listener_addresses == 0
           end)

    assert Map.delete(snapshot(harness), :engine) == Map.delete(baseline, :engine)
  end

  test "client close after the workloads leaves no SDK process" do
    harness = start_harness()
    :ok = run_cycle(harness, "close-cycle", 3)

    assert {:ok, _promise} =
             Client.start_workflow(harness.client, "close-wait", "workflow",
               param: Codec.encode([1])
             )

    assert {:error, :timeout} =
             Handle.result(Handle.new("close-wait", harness.client), 50)

    before_close = snapshot(harness)
    IO.puts("MEASURED close_before " <> Jason.encode!(before_close))

    :ok = Worker.stop(harness.worker, 5_000)

    after_worker_stop = %{
      direct_children: ResourceBoundsSupport.direct_children(self()),
      nats: FakeNats.snapshot(harness.nats),
      registered_names:
        ResourceBoundsSupport.registered_names([
          harness.worker,
          harness.client.lazy_nats
        ])
    }

    IO.puts("MEASURED close_after_worker " <> Jason.encode!(after_worker_stop))

    assert :ok = Client.stop(harness.client)

    assert ResourceBoundsSupport.wait_until(fn ->
             not Process.alive?(harness.nats)
           end)

    after_client_close = %{
      client_alive: Process.alive?(harness.client.lazy_nats),
      worker_alive: Process.alive?(harness.worker),
      direct_children: ResourceBoundsSupport.direct_children(self()),
      registered_names: ResourceBoundsSupport.registered_names([harness.client.lazy_nats])
    }

    IO.puts("MEASURED close_after_client " <> Jason.encode!(after_client_close))

    assert_fixture("close.before", before_close)
    assert_fixture("close.after_worker", after_worker_stop)
    assert_fixture("close.after_client", after_client_close)

    stop_client_harness(harness)

    assert ResourceBoundsSupport.wait_until(fn ->
             ResourceBoundsSupport.direct_children(self()) == 0
           end)

    assert after_client_close.client_alive == false
    assert after_client_close.worker_alive == false
    assert after_client_close.direct_children == 1
    assert after_client_close.registered_names == 0
  end

  test "a reconnecting lazy connection retains only live connection pids" do
    {:ok, lazy} =
      LazyNats.start_link(
        nats_url: "nats://unused",
        connect_fun: fn _settings -> FakeConnection.start_link() end
      )

    assert {:ok, _sid} = LazyNats.subscribe(lazy, "reconnect")
    started = LazyNats.resource_counts_for_test(lazy)
    IO.puts("MEASURED reconnect_started " <> Jason.encode!(started))

    for reason <- [:kill, :down_first, :normal, :down_first_normal] do
      connection = :sys.get_state(lazy).conn

      case reason do
        :kill -> Process.exit(connection, :kill)
        :normal -> GenServer.stop(connection)
        :down_first -> deliver_down_first(lazy, connection, :kill)
        :down_first_normal -> deliver_down_first(lazy, connection, :normal)
      end

      cleared =
        ResourceBoundsSupport.wait_until(fn ->
          :sys.get_state(lazy).conn == nil
        end)

      assert cleared

      assert {:ok, _sid} = LazyNats.subscribe(lazy, "reconnect")
    end

    after_reconnects = LazyNats.resource_counts_for_test(lazy)
    IO.puts("MEASURED reconnect_after " <> Jason.encode!(after_reconnects))

    assert ResourceBoundsSupport.wait_until(
             fn -> LazyNats.resource_counts_for_test(lazy).connection_pids == 1 end,
             1_000
           )

    settled = LazyNats.resource_counts_for_test(lazy)
    IO.puts("MEASURED reconnect_settled " <> Jason.encode!(settled))

    assert_fixture("reconnect.started", started)
    assert_fixture("reconnect.after", after_reconnects)
    assert_fixture("reconnect.settled", settled)

    LazyNats.stop(lazy)
  end

  defp deliver_down_first(lazy, connection, exit_reason) do
    state = :sys.get_state(lazy)
    send(lazy, {:DOWN, state.conn_monitor, :process, connection, :killed})

    case exit_reason do
      :kill -> Process.exit(connection, :kill)
      :normal -> GenServer.stop(connection)
    end
  end

  test "an external connection pid is forgotten when its connection exits" do
    {:ok, connection} = FakeConnection.start()

    {:ok, lazy} =
      LazyNats.start_link(nats_url: "nats://unused", connection: connection)

    started = LazyNats.resource_counts_for_test(lazy)
    Process.exit(connection, :kill)

    assert ResourceBoundsSupport.wait_until(
             fn -> LazyNats.resource_counts_for_test(lazy).connection_pids == 0 end,
             1_000
           )

    stopped = LazyNats.resource_counts_for_test(lazy)

    IO.puts("MEASURED external_reconnect_started " <> Jason.encode!(started))
    IO.puts("MEASURED external_reconnect_stopped " <> Jason.encode!(stopped))

    assert_fixture("reconnect.external_started", started)
    assert_fixture("reconnect.external_stopped", stopped)

    LazyNats.stop(lazy)
  end

  test "retry bookkeeping is released when the worker stops" do
    retry =
      RetryPolicy.constant(max_attempts: 3, delay_ms: 1)

    harness =
      start_harness(
        functions: %{
          "flaky" => {fn _ctx, _args -> raise "boom" end, retry: retry}
        }
      )

    assert {:ok, _promise} =
             Client.start_workflow(harness.client, "retry-task", "flaky", param: Codec.encode([]))

    deliver_task(harness, "retry-task", 0)

    assert ResourceBoundsSupport.wait_until(fn ->
             Worker.retry_attempt(harness.worker, "retry-task") == 1
           end)

    assert ResourceBoundsSupport.wait_until(fn -> worker_counts(harness).monitors == 0 end)

    attempts_table = :sys.get_state(harness.worker).attempts
    before_stop = %{retry_attempt: Worker.retry_attempt(harness.worker, "retry-task")}
    :ok = Worker.stop(harness.worker, 5_000)
    after_stop = %{attempts_table: :ets.info(attempts_table)}

    IO.puts("MEASURED retry_before_stop " <> Jason.encode!(before_stop))
    IO.puts("MEASURED retry_after_stop " <> Jason.encode!(after_stop))

    assert before_stop.retry_attempt == 1
    assert after_stop.attempts_table == :undefined
  end

  defp assert_fixture(path, actual) do
    if System.get_env("DURABLE_RESOURCE_BOUNDS_MEASURE") != "1" do
      expected =
        @fixture_path
        |> File.read!()
        |> Jason.decode!()
        |> fetch_path!(path)

      assert json_roundtrip(actual) == expected, "fixture mismatch at #{path}"
    end

    :ok
  end

  # A worker can reply to the stop request and then stall while tearing down, so
  # waiting for its exit must not outlast the budget the caller gave to stop.
  test "a stop that replies but never exits still returns within its budget" do
    stalled =
      spawn(fn ->
        receive do
          {:"$gen_call", from, :graceful_stop} -> GenServer.reply(from, :ok)
        end

        receive do
          :release -> :ok
        end
      end)

    started = System.monotonic_time(:millisecond)
    assert Worker.stop(stalled, 200) == :ok
    elapsed = System.monotonic_time(:millisecond) - started

    assert elapsed < 1_000
    assert Process.alive?(stalled)
    refute_received {:DOWN, _, :process, ^stalled, _}
    send(stalled, :release)
  end

  # A handler task can take a while to exit, so the owner must finish stopping its
  # tasks before it reports shutdown, not leave them to wind down afterwards.
  test "owner shutdown returns only after its handler tasks have exited" do
    worker = spawn(fn -> receive do: (:release -> :ok) end)
    {:ok, owner} = DurableNats.WorkerProcessOwner.start(worker)
    {:ok, supervisor} = DurableNats.WorkerProcessOwner.task_supervisor(owner)
    test = self()

    {:ok, slow_task} =
      Task.Supervisor.start_child(supervisor, fn ->
        Process.flag(:trap_exit, true)
        send(test, :trapping)

        receive do
          {:EXIT, _from, _reason} -> Process.sleep(200)
        end
      end)

    assert_receive :trapping, 1_000
    assert DurableNats.WorkerProcessOwner.shutdown(owner) == :ok
    refute Process.alive?(slow_task)
    refute Process.alive?(supervisor)
    send(worker, :release)
  end

  defp fetch_path!(fixture, path) do
    Enum.reduce(String.split(path, "."), fixture, fn key, value ->
      Map.fetch!(value, key)
    end)
  end

  defp json_roundtrip(value), do: value |> Jason.encode!() |> Jason.decode!()

  defp deliver_task(harness, id, version) do
    body =
      Jason.encode!(%{
        "kind" => "execute",
        "data" => %{"task" => %{"id" => id, "version" => version}}
      })

    FakeNats.deliver(harness.nats, Client.worker_subject(@group), body)
  end
end
