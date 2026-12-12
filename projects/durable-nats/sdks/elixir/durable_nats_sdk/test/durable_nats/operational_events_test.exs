defmodule DurableNats.OperationalEventsTest do
  use ExUnit.Case, async: false

  alias DurableNats.{Client, Codec, OperationalEvents, Worker, Wire}

  require OperationalEvents

  alias DurableNats.OperationalEvents.{
    HandlerAdmitted,
    HandlerFinished,
    OwnershipLost,
    ReplayPerformed,
    WaitLatency
  }

  @max_i64 9_223_372_036_854_775_807

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(owner), do: GenServer.start_link(__MODULE__, owner)

    @impl true
    def init(owner), do: {:ok, owner}

    @impl true
    def handle_call({:subscribe, subject, group}, _from, owner) do
      send(owner, {:subscribed, subject, group})
      {:reply, {:ok, make_ref()}, owner}
    end

    def handle_call({:unsubscribe, _subscription_id}, _from, owner) do
      {:reply, :ok, owner}
    end
  end

  defmodule Engine do
    @moduledoc false
    use Agent

    def start_link(opts) do
      root = Keyword.fetch!(opts, :root)
      owner = Keyword.get(opts, :owner)

      Agent.start_link(fn ->
        %{promises: %{root.id => root}, requests: [], faults: %{}, owner: owner}
      end)
    end

    def request(engine, kind, data) do
      Agent.get_and_update(engine, fn state ->
        state = %{state | requests: [{kind, data} | state.requests]}
        {fault, faults} = Map.pop(state.faults, kind)
        state = %{state | faults: faults}

        {reply, state} =
          case fault do
            nil -> apply_request(kind, data, state)
            response -> {response, state}
          end

        if state.owner, do: send(state.owner, {:engine_request, kind, data})
        {reply, state}
      end)
    end

    def requests(engine), do: engine |> Agent.get(& &1.requests) |> Enum.reverse()

    def promise(engine, id), do: Agent.get(engine, & &1.promises[id])

    def put_promise(engine, id, promise) do
      Agent.update(engine, &put_in(&1.promises[id], promise))
    end

    def set_fault(engine, kind, response) do
      Agent.update(engine, &put_in(&1.faults[kind], response))
    end

    defp apply_request("task.acquire", %{"id" => id, "version" => version}, state) do
      case state.promises[id] do
        nil ->
          {{:error, {404, "task.acquire", "not found"}}, state}

        promise ->
          response = %{
            data: %{
              task: %{id: id, state: "acquired", version: version + 1},
              promise: Wire.normalize_promise(promise),
              preload: []
            }
          }

          {{:ok, response}, state}
      end
    end

    defp apply_request("promise.get", %{"id" => id}, state) do
      case state.promises[id] do
        nil -> {{:error, {404, "promise.get", "not found"}}, state}
        promise -> {{:ok, %{data: %{promise: Wire.normalize_promise(promise)}}}, state}
      end
    end

    defp apply_request("promise.create", data, state) do
      {promise, state} = create_promise(state, data)
      {{:ok, %{data: %{promise: Wire.normalize_promise(promise)}}}, state}
    end

    defp apply_request("promise.settle", data, state) do
      {promise, state} = settle_promise(state, data)
      {{:ok, %{data: %{promise: Wire.normalize_promise(promise)}}}, state}
    end

    defp apply_request(
           "task.fence",
           %{"action" => %{"kind" => "promise.create", "data" => data}},
           state
         ) do
      {promise, state} = create_promise(state, data)

      response = %{
        data: %{action: %{data: %{promise: Wire.normalize_promise(promise)}}, preload: []}
      }

      {{:ok, response}, state}
    end

    defp apply_request(
           "task.fence",
           %{"action" => %{"kind" => "promise.settle", "data" => data}},
           state
         ) do
      {promise, state} = settle_promise(state, data)

      response = %{
        data: %{action: %{data: %{promise: Wire.normalize_promise(promise)}}, preload: []}
      }

      {{:ok, response}, state}
    end

    defp apply_request("task.suspend", _data, state) do
      {{:ok, %{head: %{status: 200}, data: %{}}}, state}
    end

    defp apply_request("task.fulfill", %{"action" => %{"data" => data}}, state) do
      {_promise, state} = settle_promise(state, data)
      {{:ok, %{data: %{}}}, state}
    end

    defp apply_request("task.release", _data, state) do
      {{:ok, %{data: %{}}}, state}
    end

    defp apply_request("task.heartbeat", _data, state) do
      {{:ok, %{data: %{}}}, state}
    end

    defp apply_request("promise.register_listener", _data, state) do
      {{:ok, %{data: %{}}}, state}
    end

    defp apply_request("promise.register_callback", _data, state) do
      {{:ok, %{data: %{}}}, state}
    end

    defp apply_request(_kind, _data, state), do: {{:ok, %{data: %{}}}, state}

    defp create_promise(state, data) do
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

    defp settle_promise(state, data) do
      id = data["id"]

      case state.promises[id] do
        nil ->
          {nil, state}

        promise ->
          settled =
            promise
            |> Map.put(:state, data["state"])
            |> Map.put(:value, data["value"] || %{})
            |> Map.put(:settledAt, 1)

          {settled, put_in(state.promises[id], settled)}
      end
    end
  end

  defp root_promise(id, function, param) do
    %{
      id: id,
      state: "pending",
      param: param,
      value: %{},
      tags: %{"workflow:fn" => function},
      timeoutAt: @max_i64,
      createdAt: 0
    }
  end

  defp start_harness(opts) do
    owner = self()
    root_id = Keyword.get(opts, :root_id, "wf")
    approval_id = Keyword.get(opts, :approval_id, "#{root_id}/approval")
    observer = Keyword.get(opts, :observer)
    function = Keyword.get(opts, :function, "workflow")
    root_param = Keyword.get(opts, :root_param, Codec.encode([5]))
    ttl = Keyword.get(opts, :ttl, 60_000)
    functions = Keyword.get(opts, :functions, workflow_functions(approval_id))

    {:ok, engine} =
      Engine.start_link(root: root_promise(root_id, function, root_param), owner: owner)

    {:ok, nats} = FakeNats.start_link(owner)

    client = %Client{
      group: "events",
      origin: "events",
      http_url: "http://unused",
      lazy_nats: nats,
      transport: fn kind, data -> Engine.request(engine, kind, data) end
    }

    worker_opts =
      [
        group: "events",
        pid: "events-worker",
        ttl: ttl
      ] ++
        if observer do
          [operational_events: observer]
        else
          []
        end

    {:ok, worker} = Worker.start_link(client, functions, worker_opts)

    %{
      engine: engine,
      nats: nats,
      client: client,
      worker: worker,
      root_id: root_id,
      approval_id: approval_id
    }
  end

  defp workflow_functions(approval_id) do
    step = fn _ctx, [value] -> value * 2 end

    workflow = fn ctx, [value] ->
      {:ok, doubled} = DurableNats.Context.run(ctx, "step", [value])
      {:ok, decision} = DurableNats.Context.external(ctx, approval_id)
      doubled + decision
    end

    %{"step" => step, "workflow" => workflow}
  end

  defp stop_harness(%{worker: worker, nats: nats, engine: engine}) do
    if Process.alive?(worker) do
      try do
        Worker.stop(worker, 1_000)
      catch
        :exit, _ -> :ok
      end
    end

    if Process.alive?(nats), do: GenServer.stop(nats)
    if Process.alive?(engine), do: Agent.stop(engine)
    :ok
  end

  defp deliver(worker, task_id, version) do
    body =
      Jason.encode!(%{
        "kind" => "execute",
        "data" => %{"task" => %{"id" => task_id, "version" => version}}
      })

    send(worker, {:msg, %{body: body}})
    :ok
  end

  defp collector(owner), do: fn event -> send(owner, {:event, event}) end

  defp await_suspended(_harness) do
    assert_receive {:event, %HandlerAdmitted{}}, 2_000
    assert_receive {:event, %HandlerFinished{outcome: :suspended}}, 2_000
    :ok
  end

  defp resume(harness, decision) do
    assert {:ok, _} =
             Client.resolve_promise(harness.client, "#{harness.root_id}/0", Codec.encode(10))

    assert {:ok, _} = Client.resolve_external(harness.client, harness.approval_id, decision)
    deliver(harness.worker, harness.root_id, 1)
    :ok
  end

  defp wait_until(fun, timeout_ms) do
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
        Process.sleep(10)
        do_wait_until(fun, deadline)
    end
  end

  defp assert_eventually(fun, timeout_ms) do
    assert wait_until(fun, timeout_ms)
  end

  defp handler_count(worker) do
    worker |> :sys.get_state() |> Map.get(:monitors, %{}) |> map_size()
  end

  defp suspended?(harness) do
    Engine.promise(harness.engine, "#{harness.root_id}/0") != nil and
      Enum.any?(Engine.requests(harness.engine), fn {kind, _data} ->
        kind == "task.suspend"
      end)
  end

  defp normalized_requests(engine) do
    engine
    |> Engine.requests()
    |> Enum.map(fn {kind, data} -> {kind, normalize(data)} end)
  end

  defp normalize(map) when is_map(map) do
    map
    |> Map.drop(["timeoutAt", :timeoutAt])
    |> Map.new(fn {key, value} -> {key, normalize(value)} end)
  end

  defp normalize(list) when is_list(list), do: Enum.map(list, &normalize/1)
  defp normalize(other), do: other

  defp run_isolated_scenario(mode) do
    observer =
      case mode do
        :none -> nil
        :throwing -> fn _event -> raise "observer boom" end
        :slow -> fn _event -> Process.sleep(25) end
      end

    harness = start_harness(observer: observer)
    deliver(harness.worker, harness.root_id, 0)
    poll = fn -> suspended?(harness) end
    assert_eventually(poll, 2_000)
    assert_eventually(fn -> handler_count(harness.worker) == 0 end, 2_000)

    resume(harness, 32)

    assert_eventually(
      fn -> Engine.promise(harness.engine, harness.root_id).state == "resolved" end,
      2_000
    )

    assert_eventually(fn -> handler_count(harness.worker) == 0 end, 2_000)

    result = %{
      requests: normalized_requests(harness.engine),
      value: Codec.decode(Engine.promise(harness.engine, harness.root_id).value),
      stats: Worker.operational_event_stats(harness.worker)
    }

    stop_harness(harness)
    result
  end

  defp start_test_dispatcher(observers, capacity) do
    counters = OperationalEvents.new_counters()
    pid = OperationalEvents.start_dispatcher(observers, counters, capacity)
    monitor = Process.monitor(pid)
    dispatcher_table = OperationalEvents.new_dispatcher_table(pid)

    %{
      pid: pid,
      dispatcher_table: dispatcher_table,
      counters: counters,
      capacity: capacity,
      observers: observers,
      monitor: monitor
    }
  end

  defp sdk_tables do
    for table <- :ets.all(),
        :ets.info(table, :name) in [
          :durable_nats_worker_dispatcher,
          :durable_nats_worker_suspensions
        ] do
      table
    end
  end

  defp gated_functions(owner) do
    %{
      "gated" => fn _ctx, _args ->
        send(owner, {:handler_started, self()})

        receive do
          {:release, value} -> value
        end
      end
    }
  end

  describe "event inventory" do
    test "test_event_inventory_is_bounded" do
      assert Map.keys(HandlerAdmitted.__struct__()) |> Enum.sort() == [:__struct__]

      assert Map.keys(HandlerFinished.__struct__()) |> Enum.sort() == [
               :__struct__,
               :outcome
             ]

      assert Map.keys(ReplayPerformed.__struct__()) |> Enum.sort() == [
               :__struct__,
               :matched,
               :replayed_steps
             ]

      assert Map.keys(WaitLatency.__struct__()) |> Enum.sort() == [
               :__struct__,
               :resume,
               :wait_ms
             ]

      assert Map.keys(OwnershipLost.__struct__()) |> Enum.sort() == [
               :__struct__,
               :reason
             ]

      assert OperationalEvents.name(HandlerAdmitted.__struct__()) == "handler_admitted"
      assert OperationalEvents.unit(HandlerAdmitted.__struct__()) == "count"
      assert OperationalEvents.fields(HandlerAdmitted.__struct__()) == []

      assert OperationalEvents.render(OperationalEvents.handler_admitted()) ==
               "event=handler_admitted unit=count"

      assert OperationalEvents.render(OperationalEvents.handler_finished(:completed)) ==
               "event=handler_finished unit=count outcome=completed"

      assert OperationalEvents.render(OperationalEvents.replay_performed(2, false)) ==
               "event=replay_performed unit=count replayed_steps=2 matched=false"

      assert OperationalEvents.render(OperationalEvents.wait_latency(12, :redelivery)) ==
               "event=wait_latency unit=ms wait_ms=12 resume=redelivery"

      assert OperationalEvents.render(OperationalEvents.ownership_lost(:lease_conflict)) ==
               "event=ownership_lost unit=count reason=lease_conflict"
    end

    test "test_event_constructors_reject_unknown_dimensions" do
      assert_raise FunctionClauseError, fn ->
        apply(OperationalEvents, :handler_finished, [:unknown])
      end

      assert_raise FunctionClauseError, fn ->
        apply(OperationalEvents, :replay_performed, [-1, true])
      end

      assert_raise FunctionClauseError, fn ->
        apply(OperationalEvents, :wait_latency, [-1, :redelivery])
      end

      assert_raise FunctionClauseError, fn ->
        apply(OperationalEvents, :wait_latency, [1, :unknown])
      end

      assert_raise FunctionClauseError, fn ->
        apply(OperationalEvents, :ownership_lost, [:unknown])
      end
    end

    # The heartbeat and the completing handler can both discover the same lost
    # lease, so only the first discovery in a run may report it.
    test "test_ownership_loss_is_claimed_once_per_run" do
      flags = OperationalEvents.new_run_flags()

      assert OperationalEvents.claim_ownership_loss(flags)
      refute OperationalEvents.claim_ownership_loss(flags)
      refute OperationalEvents.claim_ownership_loss(flags)
      assert OperationalEvents.claim_ownership_loss(OperationalEvents.new_run_flags())
    end
  end

  describe "suspension tracking" do
    test "test_default_queue_capacity_is_1024" do
      assert OperationalEvents.default_queue_capacity() == 1024
      assert OperationalEvents.suspension_capacity() == 1024
    end

    test "test_suspension_tracker_requires_the_same_version" do
      table = OperationalEvents.new_suspension_table()
      OperationalEvents.record_suspension(table, "task", 3, 10)

      assert OperationalEvents.take_suspension(table, "task", 4) == nil
      assert OperationalEvents.take_suspension(table, "task", 3) == nil
      :ets.delete(table)
    end

    test "test_suspension_tracker_replaces_same_task" do
      table = OperationalEvents.new_suspension_table()
      OperationalEvents.record_suspension(table, "task", 1, 10)
      OperationalEvents.record_suspension(table, "task", 2, 20)

      assert OperationalEvents.suspension_count(table) == 1
      assert OperationalEvents.take_suspension(table, "task", 1) == nil
      :ets.delete(table)
    end

    test "test_suspension_tracker_is_bounded" do
      table = OperationalEvents.new_suspension_table()

      for index <- 0..(OperationalEvents.suspension_capacity() + 10) do
        OperationalEvents.record_suspension(table, "task-#{index}", 1, index)
      end

      assert OperationalEvents.suspension_count(table) ==
               OperationalEvents.suspension_capacity()

      assert OperationalEvents.take_suspension(table, "task-0", 1) == nil
      assert OperationalEvents.take_suspension(table, "task-10", 1) == nil

      assert OperationalEvents.take_suspension(
               table,
               "task-#{OperationalEvents.suspension_capacity() + 10}",
               1
             ) == OperationalEvents.suspension_capacity() + 10

      :ets.delete(table)
    end
  end

  describe "dispatcher isolation" do
    defp blocking_observer(owner) do
      fn event ->
        send(owner, {:observer_started, self(), event})

        receive do
          :release -> :ok
        end
      end
    end

    defp stop_test_dispatcher(%{pid: pid, monitor: monitor}) do
      if Process.alive?(pid), do: Process.exit(pid, :kill)
      Process.demonitor(monitor, [:flush])
      :ok
    end

    test "test_full_queue_drops_and_counts" do
      dispatcher = start_test_dispatcher([blocking_observer(self())], 2)
      on_exit(fn -> stop_test_dispatcher(dispatcher) end)

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_admitted()
             ) == :ok

      assert_receive {:observer_started, observer_pid, %HandlerAdmitted{}}, 1_000

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_finished(:completed)
             ) == :ok

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_finished(:failed)
             ) == :dropped

      assert OperationalEvents.stats(dispatcher.counters).dropped == 1

      send(observer_pid, :release)

      assert_receive {:observer_started, next_pid, %HandlerFinished{outcome: :completed}},
                     1_000

      send(next_pid, :release)
    end

    test "test_throwing_observer_is_counted" do
      owner = self()

      dispatcher =
        start_test_dispatcher(
          [
            fn _event -> raise "observer boom" end,
            fn event -> send(owner, {:received, event}) end
          ],
          10
        )

      on_exit(fn -> stop_test_dispatcher(dispatcher) end)

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_admitted()
             ) == :ok

      assert_receive {:received, %HandlerAdmitted{}}, 1_000
      assert_eventually(fn -> OperationalEvents.stats(dispatcher.counters).failed == 1 end, 1_000)

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_finished(:completed)
             ) == :ok

      assert_receive {:received, %HandlerFinished{outcome: :completed}}, 1_000
      assert_eventually(fn -> OperationalEvents.stats(dispatcher.counters).failed == 2 end, 1_000)
    end

    test "test_slow_observer_does_not_block_emit" do
      dispatcher = start_test_dispatcher([fn _event -> Process.sleep(500) end], 1)
      on_exit(fn -> stop_test_dispatcher(dispatcher) end)

      started = System.monotonic_time(:millisecond)

      for _ <- 1..20 do
        OperationalEvents.emit_event(dispatcher, OperationalEvents.handler_admitted())
      end

      elapsed = System.monotonic_time(:millisecond) - started
      assert elapsed < 250
    end

    test "test_emit_after_shutdown_counts_as_dropped" do
      dispatcher = start_test_dispatcher([fn _event -> :ok end], 10)

      assert OperationalEvents.shutdown(dispatcher) == :ok

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_admitted()
             ) == :dropped

      assert OperationalEvents.stats(dispatcher.counters).dropped == 1
      stop_test_dispatcher(dispatcher)
    end

    test "test_emit_after_accepting_closed_counts_as_dropped" do
      counters = OperationalEvents.new_counters()
      pid = spawn(fn -> receive do: (:stop -> :ok) end)
      table = OperationalEvents.new_dispatcher_table(pid)

      dispatcher = %{
        pid: pid,
        dispatcher_table: table,
        counters: counters,
        capacity: 10,
        observers: [],
        monitor: Process.monitor(pid)
      }

      :ok = OperationalEvents.close_admission(counters)

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_admitted()
             ) == :dropped

      assert OperationalEvents.stats(counters).dropped == 1

      Process.exit(pid, :kill)
      :ets.delete(table)
    end

    test "test_emit_with_deleted_dispatcher_table_counts_as_dropped" do
      counters = OperationalEvents.new_counters()
      pid = spawn(fn -> receive do: (:stop -> :ok) end)
      table = OperationalEvents.new_dispatcher_table(pid)

      dispatcher = %{
        pid: pid,
        dispatcher_table: table,
        counters: counters,
        capacity: 10,
        observers: [],
        monitor: Process.monitor(pid)
      }

      :ets.delete(table)

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_admitted()
             ) == :dropped

      assert OperationalEvents.stats(counters).dropped == 1
      Process.exit(pid, :kill)
    end

    test "test_shutdown_kills_dispatcher" do
      dispatcher = start_test_dispatcher([blocking_observer(self())], 2)
      on_exit(fn -> stop_test_dispatcher(dispatcher) end)

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_admitted()
             ) == :ok

      assert_receive {:observer_started, _pid, %HandlerAdmitted{}}, 1_000

      monitor = Process.monitor(dispatcher.pid)
      assert OperationalEvents.shutdown(dispatcher) == :ok
      assert_receive {:DOWN, ^monitor, :process, pid, _reason}, 1_000
      assert pid == dispatcher.pid
    end

    test "test_shutdown_removes_dispatcher_monitor" do
      dispatcher = start_test_dispatcher([fn _event -> :ok end], 1)
      on_exit(fn -> stop_test_dispatcher(dispatcher) end)

      monitors = Process.info(self(), :monitors) |> elem(1)
      assert {:process, dispatcher.pid} in monitors
      assert OperationalEvents.shutdown(dispatcher) == :ok
      monitors = Process.info(self(), :monitors) |> elem(1)
      refute {:process, dispatcher.pid} in monitors
    end

    test "test_shutdown_deletes_dispatcher_table" do
      dispatcher = start_test_dispatcher([fn _event -> :ok end], 1)

      table = dispatcher.dispatcher_table
      assert OperationalEvents.shutdown(dispatcher) == :ok
      assert :ets.info(table, :size) == :undefined
    end

    test "test_shutdown_closes_admission" do
      dispatcher = start_test_dispatcher([fn _event -> :ok end], 1)

      assert OperationalEvents.accepting?(dispatcher.counters)
      assert OperationalEvents.shutdown(dispatcher) == :ok
      refute OperationalEvents.accepting?(dispatcher.counters)
    end

    test "test_reset_counters_clears_pending_and_in_flight" do
      counters = OperationalEvents.new_counters()
      :atomics.put(counters, 1, 5)
      :atomics.put(counters, 5, 1)

      assert OperationalEvents.pending(counters) == 5
      assert OperationalEvents.in_flight?(counters)

      assert OperationalEvents.reset_counters(counters) == :ok
      assert OperationalEvents.pending(counters) == 0
      refute OperationalEvents.in_flight?(counters)
    end

    test "test_in_flight_cleared_after_delivery" do
      owner = self()

      dispatcher =
        start_test_dispatcher(
          [fn event -> send(owner, {:received, event}) end],
          1
        )

      on_exit(fn -> stop_test_dispatcher(dispatcher) end)

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_admitted()
             ) == :ok

      assert_receive {:received, %HandlerAdmitted{}}, 1_000
      assert_eventually(fn -> not OperationalEvents.in_flight?(dispatcher.counters) end, 1_000)
    end

    test "test_queue_drains_after_observer_returns" do
      owner = self()

      observer = fn event ->
        send(owner, {:observer_started, self(), event})

        receive do
          :release -> :ok
        end
      end

      dispatcher = start_test_dispatcher([observer], 1)
      on_exit(fn -> stop_test_dispatcher(dispatcher) end)

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_admitted()
             ) == :ok

      assert_receive {:observer_started, pid, %HandlerAdmitted{}}, 1_000

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_finished(:completed)
             ) == :dropped

      send(pid, :release)
      assert_eventually(fn -> OperationalEvents.pending(dispatcher.counters) == 0 end, 1_000)

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_finished(:completed)
             ) == :ok

      assert_receive {:observer_started, next_pid, %HandlerFinished{outcome: :completed}},
                     1_000

      send(next_pid, :release)
    end

    test "test_shutdown_counts_queued_events_as_dropped" do
      dispatcher = start_test_dispatcher([blocking_observer(self())], 4)
      on_exit(fn -> stop_test_dispatcher(dispatcher) end)

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_admitted()
             ) == :ok

      assert_receive {:observer_started, _pid, %HandlerAdmitted{}}, 1_000

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_finished(:completed)
             ) == :ok

      assert OperationalEvents.emit_event(
               dispatcher,
               OperationalEvents.handler_finished(:failed)
             ) == :ok

      assert OperationalEvents.shutdown(dispatcher) == :ok
      assert OperationalEvents.stats(dispatcher.counters).dropped == 3
    end
  end

  describe "worker outcomes" do
    test "test_handler_completed_event" do
      functions = %{"workflow" => fn _ctx, _args -> 42 end}

      harness = start_harness(observer: collector(self()), functions: functions)
      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %HandlerFinished{outcome: :completed}}, 2_000
      refute_receive {:event, _}, 100
    end

    test "test_handler_failed_event" do
      functions = %{
        "workflow" => {fn _ctx, _args -> raise "boom" end, retry: DurableNats.RetryPolicy.never()}
      }

      harness = start_harness(observer: collector(self()), functions: functions)
      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %HandlerFinished{outcome: :failed}}, 2_000
    end

    test "test_handler_released_event" do
      retry = DurableNats.RetryPolicy.constant(max_attempts: 2, delay_ms: 1)

      functions = %{
        "workflow" => {fn _ctx, _args -> raise "retry me" end, retry: retry}
      }

      harness = start_harness(observer: collector(self()), functions: functions)
      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %HandlerFinished{outcome: :released}}, 2_000
    end

    test "test_handler_suspended_event" do
      harness = start_harness(observer: collector(self()))
      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)
      await_suspended(harness)
    end

    test "test_handler_abandoned_event" do
      functions = %{"workflow" => fn _ctx, _args -> :ok end}
      harness = start_harness(observer: collector(self()), functions: functions)
      on_exit(fn -> stop_harness(harness) end)

      Engine.set_fault(
        harness.engine,
        "task.fulfill",
        {:error, {:unrecognized_reply, %{kind: "task.fulfill"}}}
      )

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %HandlerFinished{outcome: :abandoned}}, 2_000
    end

    test "test_handler_lost_ownership_event" do
      functions = %{"workflow" => fn _ctx, _args -> :ok end}
      harness = start_harness(observer: collector(self()), functions: functions)
      on_exit(fn -> stop_harness(harness) end)

      Engine.set_fault(
        harness.engine,
        "task.fulfill",
        {:error, {409, "task.fulfill", %{}}}
      )

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %OwnershipLost{reason: :lease_conflict}}, 2_000
      assert_receive {:event, %HandlerFinished{outcome: :lost_ownership}}, 2_000
    end

    test "test_heartbeat_fencing_conflict_emits_ownership_lost" do
      owner = self()

      harness =
        start_harness(
          observer: collector(owner),
          function: "gated",
          functions: gated_functions(owner),
          root_param: Codec.encode([]),
          ttl: 2_000
        )

      on_exit(fn -> stop_harness(harness) end)

      Engine.set_fault(
        harness.engine,
        "task.heartbeat",
        {:error, {409, "task.heartbeat", %{}}}
      )

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:handler_started, handler}, 2_000
      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %OwnershipLost{reason: :lease_conflict}}, 3_000

      send(handler, {:release, 42})
      assert_receive {:event, %HandlerFinished{outcome: :lost_ownership}}, 2_000
    end

    test "test_handler_acquire_failure_emits_no_events" do
      harness = start_harness(observer: collector(self()))
      on_exit(fn -> stop_harness(harness) end)

      Engine.set_fault(
        harness.engine,
        "task.acquire",
        {:error, {409, "task.acquire", "conflict"}}
      )

      deliver(harness.worker, harness.root_id, 0)

      refute_receive {:event, _}, 300
      assert Worker.operational_event_stats(harness.worker) == %{dropped: 0, failed: 0}
    end

    test "test_acquire_failure_clears_suspension_record" do
      harness = start_harness(observer: collector(self()))
      on_exit(fn -> stop_harness(harness) end)

      events = :sys.get_state(harness.worker).events

      OperationalEvents.record_suspension(
        events.suspensions,
        harness.root_id,
        0,
        System.monotonic_time(:millisecond)
      )

      Engine.set_fault(
        harness.engine,
        "task.acquire",
        {:error, {409, "task.acquire", "conflict"}}
      )

      deliver(harness.worker, harness.root_id, 0)
      refute_receive {:event, _}, 300

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      refute_receive {:event, %WaitLatency{}}, 200
    end
  end

  describe "replay events" do
    test "test_replay_performed_counts_journal_steps" do
      harness = start_harness(observer: collector(self()))
      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)
      await_suspended(harness)
      resume(harness, 32)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %WaitLatency{resume: :redelivery}}, 2_000
      assert_receive {:event, %ReplayPerformed{replayed_steps: 1, matched: true}}, 2_000
      assert_receive {:event, %HandlerFinished{outcome: :completed}}, 2_000
    end

    test "test_replay_divergence_marks_unmatched" do
      harness = start_harness(observer: collector(self()))
      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)
      await_suspended(harness)

      child = Engine.promise(harness.engine, "#{harness.root_id}/0")

      Engine.put_promise(
        harness.engine,
        "#{harness.root_id}/0",
        %{child | tags: %{"workflow:fn" => "other"}}
      )

      resume(harness, 32)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %WaitLatency{resume: :redelivery}}, 2_000
      assert_receive {:event, %ReplayPerformed{replayed_steps: 1, matched: false}}, 2_000
      assert_receive {:event, %HandlerFinished{outcome: :released}}, 2_000
    end

    test "test_replay_unconsumed_journal_marks_unmatched" do
      harness = start_harness(observer: collector(self()))
      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)
      await_suspended(harness)

      assert {:ok, _} =
               Client.resolve_promise(
                 harness.client,
                 "#{harness.root_id}/0",
                 Codec.encode(10)
               )

      assert {:ok, _} = Client.resolve_external(harness.client, harness.approval_id, 32)

      Engine.put_promise(harness.engine, "#{harness.root_id}/1", %{
        id: "#{harness.root_id}/1",
        state: "resolved",
        param: %{},
        value: Codec.encode(11),
        tags: %{"workflow:fn" => "step"},
        timeoutAt: 0,
        createdAt: 0
      })

      deliver(harness.worker, harness.root_id, 1)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %WaitLatency{resume: :redelivery}}, 2_000
      assert_receive {:event, %ReplayPerformed{replayed_steps: 1, matched: false}}, 2_000
      assert_receive {:event, %HandlerFinished{outcome: :released}}, 2_000
    end
  end

  describe "replay accounting" do
    defp context_client(engine) do
      %Client{
        group: "events",
        origin: "events",
        http_url: "http://unused",
        transport: fn kind, data -> Engine.request(engine, kind, data) end
      }
    end

    defp journal_promise(state) do
      %{
        id: "wf/0",
        state: state,
        param: %{},
        value: Codec.encode(10),
        tags: %{"workflow:fn" => "step"},
        timeoutAt: @max_i64,
        createdAt: 0
      }
    end

    test "test_replay_tracking_disabled_by_default" do
      {:ok, engine} = Engine.start_link(root: root_promise("wf", "workflow", Codec.encode([5])))

      {:ok, ctx} =
        DurableNats.Context.start_link(
          "wf",
          1,
          [journal_promise("resolved")],
          context_client(engine),
          "nats://workers.events"
        )

      assert {:ok, 10} = DurableNats.Context.run(ctx, "step", [])
      assert DurableNats.Context.replayed_steps(ctx) == 0
      Agent.stop(ctx)
    end

    test "test_pending_journal_step_is_not_counted" do
      {:ok, engine} = Engine.start_link(root: root_promise("wf", "workflow", Codec.encode([5])))

      {:ok, ctx} =
        DurableNats.Context.start_link(
          "wf",
          1,
          [journal_promise("pending")],
          context_client(engine),
          "nats://workers.events",
          replay_tracking: true
        )

      assert_raise DurableNats.SuspendError, fn ->
        DurableNats.Context.run(ctx, "step", [])
      end

      assert DurableNats.Context.replayed_steps(ctx) == 0
      Agent.stop(ctx)
    end
  end

  describe "wait latency" do
    test "test_no_wait_latency_without_a_suspension_record" do
      harness = start_harness(observer: collector(self()))
      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %HandlerFinished{outcome: :suspended}}, 2_000
      refute_receive {:event, %WaitLatency{}}, 100
    end

    test "test_wait_latency_clock_regression_clamps_to_zero" do
      harness = start_harness(observer: collector(self()))
      on_exit(fn -> stop_harness(harness) end)

      events = :sys.get_state(harness.worker).events

      OperationalEvents.record_suspension(
        events.suspensions,
        harness.root_id,
        0,
        System.monotonic_time(:millisecond) + 10_000
      )

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %WaitLatency{wait_ms: 0, resume: :redelivery}}, 2_000
    end

    test "test_wait_latency_immediate_resume" do
      harness = start_harness(observer: collector(self()))
      on_exit(fn -> stop_harness(harness) end)

      Engine.set_fault(
        harness.engine,
        "task.suspend",
        {:ok, %{head: %{status: 300}, data: %{preload: []}}}
      )

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %WaitLatency{resume: :immediate} = wait}, 2_000
      assert wait.wait_ms >= 0
      assert_receive {:event, %HandlerFinished{outcome: :suspended}}, 2_000
    end
  end

  describe "observer isolation" do
    test "test_invalid_observer_option_is_rejected" do
      {:ok, nats} = FakeNats.start_link(self())

      client = %Client{
        group: "events",
        origin: "events",
        http_url: "http://unused",
        lazy_nats: nats,
        transport: fn _kind, _data -> {:ok, %{data: %{}}} end
      }

      functions = %{"workflow" => fn _ctx, _args -> :ok end}

      assert {:error, {:invalid_operational_events, :bad}} =
               Worker.start_link(client, functions, operational_events: :bad)

      GenServer.stop(nats)
    end

    test "test_invalid_observer_list_is_rejected" do
      {:ok, nats} = FakeNats.start_link(self())

      client = %Client{
        group: "events",
        origin: "events",
        http_url: "http://unused",
        lazy_nats: nats,
        transport: fn _kind, _data -> {:ok, %{data: %{}}} end
      }

      functions = %{"workflow" => fn _ctx, _args -> :ok end}

      assert {:error, {:invalid_operational_events, [:bad]}} =
               Worker.start_link(client, functions, operational_events: [:bad])

      GenServer.stop(nats)
    end

    test "test_empty_observer_list_creates_no_dispatcher" do
      harness = start_harness(observer: [])
      on_exit(fn -> stop_harness(harness) end)

      assert :sys.get_state(harness.worker).events == nil
    end

    test "test_no_observer_start_creates_no_dispatcher" do
      before = sdk_tables()
      harness = start_harness(observer: nil)
      on_exit(fn -> stop_harness(harness) end)

      assert :sys.get_state(harness.worker).events == nil
      assert sdk_tables() == before
      assert Worker.operational_event_stats(harness.worker) == %{dropped: 0, failed: 0}
    end

    test "test_no_observer_handler_does_not_touch_event_state" do
      harness = start_harness(observer: nil)
      on_exit(fn -> stop_harness(harness) end)

      log =
        ExUnit.CaptureLog.capture_log(fn ->
          deliver(harness.worker, harness.root_id, 0)
          assert_eventually(fn -> handler_count(harness.worker) == 0 end, 2_000)
        end)

      refute log =~ "[error]"
    end

    test "test_no_observer_handler_has_no_run_tracking" do
      owner = self()

      functions = %{
        "workflow" => fn _ctx, _args ->
          {:parent, parent} = Process.info(self(), :parent)
          {:dictionary, dictionary} = Process.info(parent, :dictionary)

          run_key =
            case List.keyfind(dictionary, {DurableNats.Worker, :operational_run}, 0) do
              {_, value} -> value
              nil -> nil
            end

          send(owner, {:run_key, run_key})
          :ok
        end
      }

      harness = start_harness(observer: nil, functions: functions)
      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:run_key, value}, 2_000
      assert value == nil
      assert_eventually(fn -> handler_count(harness.worker) == 0 end, 2_000)
    end

    test "test_no_observer_acquire_failure_does_not_touch_event_state" do
      harness = start_harness(observer: nil)
      on_exit(fn -> stop_harness(harness) end)

      Engine.set_fault(
        harness.engine,
        "task.acquire",
        {:error, {409, "task.acquire", "conflict"}}
      )

      log =
        ExUnit.CaptureLog.capture_log(fn ->
          deliver(harness.worker, harness.root_id, 0)
          assert_eventually(fn -> handler_count(harness.worker) == 0 end, 2_000)
        end)

      refute log =~ "BadMapError"
    end

    test "test_no_observer_emission_site_does_not_allocate" do
      iterations = 200_000
      state = %{events: nil}

      warmup = fn -> :ok end
      run_loop(10_000, warmup)

      baseline = measure_allocations(iterations, fn -> :ok end)
      disabled = measure_allocations(iterations, fn -> disabled_emit_site(state) end)
      allocating = measure_allocations(iterations, fn -> allocating_emit_site(state) end)

      assert allocating.words > disabled.words + 100_000
      assert disabled.words <= baseline.words + 1_000
    end

    test "test_worker_operational_event_stats_reports_observer_failures" do
      harness = start_harness(observer: fn _event -> raise "boom" end)
      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)

      assert_eventually(
        fn -> Worker.operational_event_stats(harness.worker).failed > 0 end,
        2_000
      )
    end

    test "test_observer_modes_send_identical_requests" do
      none = run_isolated_scenario(:none)
      throwing = run_isolated_scenario(:throwing)
      slow = run_isolated_scenario(:slow)

      assert none.value == 42
      assert throwing.value == 42
      assert slow.value == 42

      assert throwing.requests == none.requests
      assert slow.requests == none.requests

      assert none.stats == %{dropped: 0, failed: 0}
      assert throwing.stats.failed > 0
    end

    test "test_observer_crash_does_not_delay_worker" do
      owner = self()
      {:ok, calls} = Agent.start_link(fn -> 0 end)

      observer = fn event ->
        call = Agent.get_and_update(calls, &{&1, &1 + 1})

        if call == 0 do
          send(owner, {:observer_crashed, event})
          Process.exit(self(), :kill)
        else
          send(owner, {:event, event})
        end
      end

      harness =
        start_harness(
          observer: observer,
          function: "gated",
          functions: gated_functions(owner),
          root_param: Codec.encode([])
        )

      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:handler_started, handler}, 2_000
      assert_receive {:observer_crashed, %HandlerAdmitted{}}, 2_000

      assert_eventually(
        fn -> Worker.operational_event_stats(harness.worker).failed == 1 end,
        2_000
      )

      assert Process.alive?(harness.worker)

      send(handler, {:release, 42})
      assert_receive {:event, %HandlerFinished{outcome: :completed}}, 2_000
      assert Worker.operational_event_stats(harness.worker).failed == 1
    end

    test "test_dispatcher_restart_updates_worker_state" do
      owner = self()
      {:ok, calls} = Agent.start_link(fn -> 0 end)

      observer = fn event ->
        call = Agent.get_and_update(calls, &{&1, &1 + 1})

        if call == 0 do
          send(owner, {:observer_crashed, event})
          Process.exit(self(), :kill)
        else
          send(owner, {:event, event})
        end
      end

      harness =
        start_harness(
          observer: observer,
          function: "gated",
          functions: gated_functions(owner),
          root_param: Codec.encode([])
        )

      on_exit(fn -> stop_harness(harness) end)

      old_dispatcher = :sys.get_state(harness.worker).events.pid

      deliver(harness.worker, harness.root_id, 0)
      assert_receive {:handler_started, _handler}, 2_000
      assert_receive {:observer_crashed, %HandlerAdmitted{}}, 2_000

      assert_eventually(
        fn -> Worker.operational_event_stats(harness.worker).failed == 1 end,
        2_000
      )

      state = :sys.get_state(harness.worker)
      assert state.events.pid != old_dispatcher
      assert Process.alive?(state.events.pid)
    end

    test "test_never_returning_observer_does_not_delay_handler_settle_or_heartbeat" do
      owner = self()

      observer = fn event ->
        send(owner, {:observer_started, event})

        receive do
          :never -> :ok
        end
      end

      harness =
        start_harness(
          observer: observer,
          function: "gated",
          functions: gated_functions(owner),
          root_param: Codec.encode([]),
          ttl: 2_000
        )

      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)

      assert_receive {:handler_started, handler}, 2_000
      assert_receive {:observer_started, %HandlerAdmitted{}}, 2_000
      assert_receive {:engine_request, "task.heartbeat", _data}, 3_000

      send(handler, {:release, 42})

      assert_eventually(
        fn -> Engine.promise(harness.engine, harness.root_id).state == "resolved" end,
        2_000
      )

      dispatcher = :sys.get_state(harness.worker).events.pid
      dispatcher_monitor = Process.monitor(dispatcher)

      started = System.monotonic_time(:millisecond)
      assert Worker.stop(harness.worker, 1_000) == :ok
      elapsed = System.monotonic_time(:millisecond) - started

      assert elapsed < 500
      assert_receive {:DOWN, ^dispatcher_monitor, :process, ^dispatcher, _reason}, 1_000
      refute_receive {:observer_started, %HandlerFinished{}}, 100
    end

    test "test_abrupt_worker_exit_kills_dispatcher" do
      owner = self()

      observer = fn event ->
        send(owner, {:observer_started, event})

        receive do
          :never -> :ok
        end
      end

      harness =
        start_harness(
          observer: observer,
          function: "gated",
          functions: gated_functions(owner),
          root_param: Codec.encode([])
        )

      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)
      assert_receive {:handler_started, _handler}, 2_000
      assert_receive {:observer_started, %HandlerAdmitted{}}, 2_000

      dispatcher = :sys.get_state(harness.worker).events.pid
      dispatcher_monitor = Process.monitor(dispatcher)

      Process.unlink(harness.worker)
      Process.exit(harness.worker, :kill)

      assert_receive {:DOWN, ^dispatcher_monitor, :process, ^dispatcher, _reason}, 1_000
    end
  end

  defp disabled_emit_site(state) do
    OperationalEvents.emit(state.events, :erlang.make_tuple(4, :event))
  end

  defp allocating_emit_site(state) do
    event = :erlang.make_tuple(4, :event)
    OperationalEvents.emit(state.events, event)
  end

  defp measure_allocations(iterations, fun) do
    :erlang.garbage_collect()
    {_collections_before, words_before, _} = :erlang.statistics(:garbage_collection)
    run_loop(iterations, fun)
    {_collections_after, words_after, _} = :erlang.statistics(:garbage_collection)
    %{words: words_after - words_before}
  end

  defp run_loop(0, _fun), do: :ok

  defp run_loop(remaining, fun) do
    fun.()
    run_loop(remaining - 1, fun)
  end

  describe "worker event sequence" do
    test "test_wait_latency_event_sequence_end_to_end" do
      harness = start_harness(observer: collector(self()))
      on_exit(fn -> stop_harness(harness) end)

      deliver(harness.worker, harness.root_id, 0)
      await_suspended(harness)

      resume(harness, 32)

      assert_receive {:event, %HandlerAdmitted{}}, 2_000
      assert_receive {:event, %WaitLatency{resume: :redelivery} = wait}, 2_000
      assert wait.wait_ms >= 0
      assert_receive {:event, %ReplayPerformed{replayed_steps: 1, matched: true}}, 2_000
      assert_receive {:event, %HandlerFinished{outcome: :completed}}, 2_000
      refute_receive {:event, _}, 200

      assert %{state: "resolved", value: value} =
               Engine.promise(harness.engine, harness.root_id)

      assert Codec.decode(value) == 42
    end
  end
end
