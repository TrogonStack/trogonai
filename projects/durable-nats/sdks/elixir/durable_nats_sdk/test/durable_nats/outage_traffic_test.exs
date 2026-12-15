defmodule DurableNats.OutageTrafficTest do
  use ExUnit.Case, async: false

  import ExUnit.CaptureLog

  alias DurableNats.{Client, Handle, Worker}

  @probe_id "durable-nats-sdk-readiness-probe"

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(opts) do
      GenServer.start_link(__MODULE__, opts)
    end

    def set_fail_subscribe(pid, value) do
      GenServer.call(pid, {:set_fail_subscribe, value})
    end

    def connection(pid), do: GenServer.call(pid, :connection)

    def clear_attempts(pid) do
      GenServer.call(pid, :clear_attempts)
    end

    def attempts(pid), do: GenServer.call(pid, :attempts)

    def active_subscriptions(pid), do: GenServer.call(pid, :active_subscriptions)

    @impl true
    def init(opts) do
      Process.flag(:trap_exit, true)

      {:ok,
       %{
         owner: Keyword.fetch!(opts, :owner),
         conn: start_connection(),
         fail_subscribe: false,
         attempts: [],
         subscriptions: %{}
       }}
    end

    @impl true
    def handle_call({:set_fail_subscribe, value}, _from, state) do
      {:reply, :ok, %{state | fail_subscribe: value}}
    end

    def handle_call(:connection, _from, state), do: {:reply, state.conn, state}

    def handle_call(:clear_attempts, _from, state), do: {:reply, :ok, %{state | attempts: []}}

    def handle_call(:attempts, _from, state), do: {:reply, Enum.reverse(state.attempts), state}

    def handle_call(:active_subscriptions, _from, state) do
      {:reply, map_size(state.subscriptions), state}
    end

    def handle_call({:subscribe, subject, group}, {subscriber, _tag}, state) do
      attempt = %{subject: subject, group: group, at_ms: System.monotonic_time(:millisecond)}
      state = %{state | attempts: [attempt | state.attempts]}
      send(state.owner, {:subscribe_attempt, subject, group, attempt.at_ms})

      if state.fail_subscribe do
        {:reply, {:error, :unavailable}, state}
      else
        conn = live_connection(state.conn)
        sid = make_ref()
        monitor = Process.monitor(subscriber)

        subscriptions =
          Map.put(state.subscriptions, sid, %{monitor: monitor, subscriber: subscriber})

        {:reply, {:ok, sid}, %{state | conn: conn, subscriptions: subscriptions}}
      end
    end

    def handle_call({:unsubscribe, sid}, _from, state) do
      {monitor, subscriptions} = pop_subscription(state.subscriptions, sid)
      if monitor, do: Process.demonitor(monitor, [:flush])
      send(state.owner, {:unsubscribed, sid})
      {:reply, :ok, %{state | subscriptions: subscriptions}}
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

    @impl true
    def terminate(_reason, state) do
      if is_pid(state.conn) and Process.alive?(state.conn) do
        send(state.conn, :stop)
      end

      :ok
    end

    defp pop_subscription(subscriptions, sid) do
      case Map.pop(subscriptions, sid) do
        {nil, subscriptions} -> {nil, subscriptions}
        {%{monitor: monitor}, subscriptions} -> {monitor, subscriptions}
      end
    end

    defp live_connection(conn) when is_pid(conn) do
      if Process.alive?(conn), do: conn, else: start_connection()
    end

    defp live_connection(_conn), do: start_connection()

    defp start_connection do
      spawn(fn ->
        receive do
          :stop -> :ok
        end
      end)
    end
  end

  defmodule Recorder do
    @moduledoc false
    use Agent

    def start_link(owner) do
      Agent.start_link(fn -> %{owner: owner, mode: :up, requests: []} end)
    end

    def set_mode(pid, mode) when mode in [:up, :down] do
      Agent.update(pid, &%{&1 | mode: mode})
    end

    def clear_requests(pid) do
      Agent.update(pid, &%{&1 | requests: []})
    end

    def requests(pid), do: Agent.get(pid, &Enum.reverse(&1.requests))

    def record(pid, kind, data) do
      at_ms = System.monotonic_time(:millisecond)
      Agent.update(pid, &%{&1 | requests: [{kind, data, at_ms} | &1.requests]})
      mode = Agent.get(pid, & &1.mode)
      owner = Agent.get(pid, & &1.owner)
      send(owner, {:transport_request, kind, data, mode, at_ms})
      mode
    end
  end

  defmodule PendingEngine do
    @moduledoc false
    use Agent

    def start_link do
      Agent.start_link(fn -> %{promise: pending_promise(), listeners: []} end)
    end

    def promise(pid), do: Agent.get(pid, & &1.promise)

    def listeners(pid), do: Agent.get(pid, & &1.listeners)

    def register_listener(pid, address) do
      Agent.update(pid, fn state ->
        if address in state.listeners do
          state
        else
          %{state | listeners: [address | state.listeners]}
        end
      end)
    end

    def settle(pid) do
      Agent.update(pid, fn state ->
        %{state | promise: %{state.promise | state: "resolved", value: %{data: "done"}}}
      end)
    end

    defp pending_promise do
      %{
        id: "pending-run",
        state: "pending",
        param: %{},
        value: %{},
        tags: %{"workflow:scope" => "global"},
        timeoutAt: 9_223_372_036_854_775_807,
        createdAt: 0
      }
    end
  end

  test "request transport outage probes are bounded and jittered" do
    %{worker: worker, recorder: recorder, nats: nats} = start_worker()

    send(worker, {:request_transport_result, :ok})
    assert wait_until(fn -> worker_state(worker).probe_timer != nil end)

    :ok = Recorder.set_mode(recorder, :down)
    :ok = Recorder.clear_requests(recorder)
    :ok = FakeNats.clear_attempts(nats)

    probe_log =
      capture_log(fn ->
        delays =
          for _ <- 1..6 do
            drive_probe(worker)
          end

        send(self(), {:request_probe_delays, delays})
      end)

    assert_receive {:request_probe_delays, delays}
    requests = Recorder.requests(recorder)
    kinds = request_kind_counts(requests)
    rate = virtual_requests_per_minute(delays)

    assert kinds == %{"promise.get" => 6}
    assert Enum.all?(delays, &(&1 >= 900 and &1 <= 2_100))
    assert length(Enum.uniq(delays)) >= 2
    assert rate <= 66.0
    assert FakeNats.attempts(nats) == []
    assert count_message(probe_log, "readiness=degraded transport=request") == 1
    assert count_message(probe_log, "request transport still unavailable") == 5

    recovery_log =
      capture_log(fn ->
        :ok = Recorder.set_mode(recorder, :up)
        drive_probe(worker)
        assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)
      end)

    assert count_message(recovery_log, "readiness=healthy") == 1
  end

  test "request probe delays stay at or above the heartbeat interval and spread across it" do
    %{worker: worker, recorder: recorder} = start_worker()

    send(worker, {:request_transport_result, :ok})
    assert wait_until(fn -> worker_state(worker).probe_timer != nil end)
    :ok = Recorder.set_mode(recorder, :down)

    # Six samples miss a halved lower bound about one run in seven, and a
    # fixed delay can pass a distinct-values check through timer drift alone.
    capture_log(fn ->
      send(self(), {:request_probe_delays, for(_ <- 1..40, do: drive_probe(worker))})
    end)

    assert_receive {:request_probe_delays, delays}

    assert Enum.all?(delays, &(&1 >= 900 and &1 <= 2_100))
    assert Enum.max(delays) - Enum.min(delays) >= 300
  end

  test "in-flight request outages have bounded heartbeats and one write per task" do
    one_settle = measure_inflight(1, 1_100, :settle)
    one_step = measure_inflight(1, 1_100, :step)
    many = measure_inflight(20, 2_200, :mixed)

    assert map_size(one_settle.heartbeat_counts) == 1
    assert Enum.all?(Map.values(one_settle.heartbeat_counts), &(&1 in 1..2))
    assert one_settle.write_counts == %{"task.fulfill" => 1}
    assert_heartbeat_spacing(one_settle)

    assert map_size(one_step.heartbeat_counts) == 1
    assert Enum.all?(Map.values(one_step.heartbeat_counts), &(&1 in 1..2))
    assert one_step.write_counts == %{"task.fence" => 1, "task.release" => 1}
    assert_heartbeat_spacing(one_step)

    assert map_size(many.heartbeat_counts) == 20
    assert Enum.all?(Map.values(many.heartbeat_counts), &(&1 in 1..3))
    assert_heartbeat_spacing(many)
    assert many.write_counts == %{"task.fence" => 10, "task.fulfill" => 10, "task.release" => 10}
  end

  test "delivery resubscribe backoff grows, stays capped, and has jitter" do
    %{worker: worker, nats: nats, recorder: recorder} = start_worker()
    :ok = FakeNats.set_fail_subscribe(nats, true)
    :ok = FakeNats.clear_attempts(nats)
    :ok = Recorder.clear_requests(recorder)

    log =
      capture_log(fn ->
        connection = FakeNats.connection(nats)
        Process.exit(connection, :kill)

        assert_receive {:subscribe_attempt, _subject, _group, _at_ms}, 2_000

        delays =
          for attempt <- 1..6 do
            drive_resubscribe(worker, attempt)
          end

        send(self(), {:resubscribe_delays, delays})
      end)

    assert_receive {:resubscribe_delays, delays}

    rate = virtual_requests_per_minute(delays)

    assert Enum.all?(Enum.zip(1..6, delays), fn {attempt, delay} ->
             assert_delay_in_bounds(attempt, delay)
           end)

    assert Enum.any?(Enum.zip(1..4, delays), fn {attempt, delay} ->
             delay > resubscribe_base_ms(attempt) + 10
           end)

    assert length(Enum.uniq(Enum.take(delays, 5))) >= 4
    assert Enum.max(delays) <= 4_050
    assert rate <= 32.0
    assert Recorder.requests(recorder) == []
    assert count_message(log, "readiness=degraded transport=delivery") == 1

    recovery_log =
      capture_log(fn ->
        send(worker, {:request_transport_result, :ok})
        :ok = FakeNats.set_fail_subscribe(nats, false)
        drive_resubscribe(worker)

        assert wait_until(fn ->
                 Worker.readiness(worker) == %{state: :healthy}
               end)
      end)

    assert count_message(recovery_log, "delivery subscription restored") == 1
    assert count_message(recovery_log, "readiness=healthy") == 1
  end

  test "request outage logs are one start, bounded summaries, and one recovery" do
    %{worker: worker, recorder: recorder} =
      start_worker(function: gated_function(self()))

    execute(worker, "log-task", 0)
    assert_receive {:handler_started, "log-task", handler}, 2_000
    :ok = Recorder.clear_requests(recorder)

    log =
      capture_log(fn ->
        :ok = Recorder.set_mode(recorder, :down)
        Process.sleep(1_100)
        drive_probe(worker)
        send(handler, {:finish, "log-task", :settle})
        assert wait_until(fn -> map_size(worker_state(worker).monitors) == 0 end)

        :ok = Recorder.set_mode(recorder, :up)
        send(worker, {:request_transport_result, :ok})
        assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)
      end)

    entries = log_entries(log)
    failure_entries = Enum.filter(entries, &failure_log?/1)
    summary_count = count_message(log, "request transport still unavailable")

    assert count_message(log, "readiness=degraded transport=request") == 1
    assert count_message(log, "readiness=healthy") == 1
    assert count_message(log, "heartbeat failed") == 0
    assert count_message(log, "task.fulfill failed") == 0
    assert summary_count >= 1
    assert summary_count <= 3
    assert length(failure_entries) <= 5
  end

  test "a caller deadline leaves the run pending and returns local resources to baseline" do
    {:ok, engine} = PendingEngine.start_link()
    {:ok, nats} = FakeNats.start_link(owner: self())
    {:ok, recorder} = Recorder.start_link(self())

    on_exit(fn ->
      if Process.alive?(engine) do
        try do
          Agent.stop(engine)
        catch
          :exit, _ -> :ok
        end
      end

      if Process.alive?(nats) do
        try do
          GenServer.stop(nats)
        catch
          :exit, _ -> :ok
        end
      end

      if Process.alive?(recorder), do: Agent.stop(recorder)
    end)

    transport =
      fn kind, data ->
        case Recorder.record(recorder, kind, data) do
          :down -> {:error, {:request_timeout, 50, kind}}
          :up -> handle_pending_engine(engine, kind, data)
        end
      end

    client = %Client{
      http_url: "http://unused",
      lazy_nats: nats,
      group: "outage",
      origin: "outage",
      transport: transport
    }

    handle = Handle.new("pending-run", client)
    baseline = resource_snapshot(nats)

    :ok = Recorder.set_mode(recorder, :down)
    started = System.monotonic_time(:millisecond)
    assert {:error, {:request_timeout, 50, "promise.get"}} = Handle.result(handle, 150)
    elapsed = System.monotonic_time(:millisecond) - started

    assert elapsed >= 100
    assert elapsed < 1_500
    assert PendingEngine.promise(engine).state == "pending"

    mutation_kinds =
      recorder
      |> Recorder.requests()
      |> Enum.map(&elem(&1, 0))
      |> Enum.filter(&(&1 not in ["promise.get", "promise.register_listener"]))

    assert mutation_kinds == []

    :ok = PendingEngine.settle(engine)
    :ok = Recorder.set_mode(recorder, :up)
    assert {:ok, %{state: "resolved"}} = Handle.result(handle, 500)

    :ok = Recorder.set_mode(recorder, :down)
    :ok = Recorder.clear_requests(recorder)

    max_growth =
      Enum.reduce(1..1_000, 0, fn _, max_growth ->
        _ = Handle.result(handle, 0)
        growth = direct_child_count(self()) - baseline.children
        max(max_growth, growth)
      end)

    assert wait_until(fn ->
             snapshot = resource_snapshot(nats)

             snapshot.children == baseline.children and
               snapshot.subscriptions == baseline.subscriptions and
               snapshot.monitors == baseline.monitors
           end)

    assert max_growth <= 2
  end

  test "one thousand waits reuse one listener and leave no local subscriptions" do
    {:ok, engine} = PendingEngine.start_link()
    {:ok, nats} = FakeNats.start_link(owner: self())

    on_exit(fn ->
      safe_stop(engine)
      safe_stop(nats)
    end)

    transport =
      fn kind, data ->
        handle_pending_engine(engine, kind, data)
      end

    client = %Client{
      http_url: "http://unused",
      lazy_nats: nats,
      group: "outage",
      origin: "outage",
      transport: transport
    }

    handle = Handle.new("pending-run", client)
    baseline = resource_snapshot(nats)

    1..1_000
    |> Task.async_stream(
      fn _ -> Handle.result(handle, 100) end,
      max_concurrency: 1_000,
      timeout: 2_000,
      ordered: false
    )
    |> Stream.run()

    assert wait_until(fn ->
             snapshot = resource_snapshot(nats)

             snapshot.children == baseline.children and
               snapshot.subscriptions == baseline.subscriptions and
               snapshot.monitors == baseline.monitors
           end)

    listeners = PendingEngine.listeners(engine)

    assert length(Enum.uniq(listeners)) <= 1
  end

  test "worker recovers without a restart and redelivered work settles once" do
    {:ok, counter} = Agent.start_link(fn -> 0 end)

    owner = self()

    function =
      fn ctx, _args ->
        task_id = Agent.get(ctx, & &1.task_id)
        invocation = Agent.get_and_update(counter, &{&1, &1 + 1})
        send(owner, {:handler_started, task_id, self(), invocation})

        if invocation == 0 do
          receive do
            {:finish, ^task_id, :settle} -> :done
          end
        else
          :done
        end
      end

    %{worker: worker, recorder: recorder, nats: nats} =
      start_worker(function: function, ttl: 2_000)

    on_exit(fn -> if Process.alive?(counter), do: Agent.stop(counter) end)

    execute(worker, "recovery-task", 0)
    assert_receive {:handler_started, "recovery-task", handler, 0}, 2_000

    :ok = FakeNats.set_fail_subscribe(nats, true)
    :ok = Recorder.set_mode(recorder, :down)
    :ok = Recorder.clear_requests(recorder)

    connection = FakeNats.connection(nats)
    Process.exit(connection, :kill)
    assert wait_until(fn -> worker_state(worker).delivery == :down end)
    assert_receive {:subscribe_attempt, _subject, _group, _at_ms}, 2_000

    send(handler, {:finish, "recovery-task", :settle})
    assert wait_until(fn -> map_size(worker_state(worker).monitors) == 0 end)

    :ok = FakeNats.set_fail_subscribe(nats, false)
    :ok = Recorder.set_mode(recorder, :up)
    :ok = FakeNats.clear_attempts(nats)
    :ok = Recorder.clear_requests(recorder)

    drive_resubscribe(worker)

    assert wait_until(fn ->
             Worker.readiness(worker) == %{state: :degraded, transport: :request}
           end)

    drive_probe(worker)
    assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)

    execute(worker, "recovery-task", 0)
    assert_receive {:handler_started, "recovery-task", _handler, 1}, 2_000
    assert_receive {:fulfilled, "recovery-task", 0}, 2_000
    refute_receive {:fulfilled, "recovery-task", 0}, 200

    recovery_requests = Recorder.requests(recorder)
    kinds = request_kind_counts(recovery_requests)

    assert Process.alive?(worker)
    assert length(FakeNats.attempts(nats)) <= 2
    assert Map.get(kinds, "promise.get", 0) <= 2
    assert Map.get(kinds, "task.heartbeat", 0) <= 1
    assert Map.get(kinds, "task.fulfill", 0) == 1
    assert Map.get(kinds, "task.release", 0) == 0
  end

  test "non-infrastructure request failures still log at the original level" do
    responder =
      responder_with(fn
        "task.acquire", _data -> {:error, {400, "task.acquire", "bad request"}}
        _kind, _data -> :next
      end)

    %{worker: worker} = start_worker(responder: responder)
    log = capture_task_log(worker, "non-infrastructure-acquire", ["task.acquire"])

    assert Enum.any?(log_entries(log), fn {level, message} ->
             level == "error" and String.contains?(message, "acquire failed")
           end)
  end

  test "infrastructure failures at task acquire do not log per-failure lines" do
    responder =
      responder_with(fn
        "task.acquire", _data -> {:error, {:request_timeout, 50, "task.acquire"}}
        _kind, _data -> :next
      end)

    %{worker: worker} = start_worker(responder: responder)
    log = capture_task_log(worker, "acquire-log", ["task.acquire"])

    refute String.contains?(log, "acquire failed")
  end

  test "infrastructure failures at journal or marker load do not log per-failure lines" do
    journal_responder =
      responder_with(fn
        "promise.get", %{"id" => "journal-log/0"} ->
          {:error, {:request_timeout, 50, "promise.get"}}

        _kind, _data ->
          :next
      end)

    %{worker: journal_worker} = start_worker(responder: journal_responder)
    journal_log = capture_task_log(journal_worker, "journal-log", ["promise.get"])
    refute String.contains?(journal_log, "journal or marker access failed")

    marker_responder =
      responder_with(fn
        "promise.get", %{"id" => "marker-log/inflight/0"} ->
          {:error, {:request_timeout, 50, "promise.get"}}

        _kind, _data ->
          :next
      end)

    %{worker: marker_worker} =
      start_worker(
        responder: marker_responder,
        function_entry: {fn _ctx, _args -> :done end, idempotent: false}
      )

    marker_log = capture_task_log(marker_worker, "marker-log", ["promise.get"])
    refute String.contains?(marker_log, "journal or marker access failed")
  end

  test "infrastructure failures at transient failure release do not log per-failure lines" do
    responder =
      responder_with(fn
        "task.fence", _data -> {:error, {:request_timeout, 50, "task.fence"}}
        "task.release", _data -> {:ok, %{data: %{}}}
        _kind, _data -> :next
      end)

    function = fn ctx, _args -> DurableNats.Context.run(ctx, "child", []) end
    %{worker: worker} = start_worker(function: function, responder: responder)
    log = capture_task_log(worker, "transient-log", ["task.fence", "task.release"])

    refute String.contains?(log, "transient failure")
  end

  test "infrastructure failures at in-flight marker close do not log per-failure lines" do
    responder =
      responder_with(fn
        "promise.create", data ->
          {:ok, %{data: %{promise: %{id: data["id"]}}}}

        "promise.settle", _data ->
          {:error, {:request_timeout, 50, "promise.settle"}}

        _kind, _data ->
          :next
      end)

    %{worker: worker} =
      start_worker(
        responder: responder,
        function_entry: {fn _ctx, _args -> :done end, idempotent: false}
      )

    log = capture_task_log(worker, "marker-close", ["promise.create", "promise.settle"])

    refute String.contains?(log, "inflight marker not resolved")
  end

  test "infrastructure failures at task release do not log per-failure lines" do
    responder =
      responder_with(fn
        "task.fence", _data -> {:error, {:request_timeout, 50, "task.fence"}}
        "task.release", _data -> {:error, {:request_timeout, 50, "task.release"}}
        _kind, _data -> :next
      end)

    function = fn ctx, _args -> DurableNats.Context.run(ctx, "child", []) end
    %{worker: worker} = start_worker(function: function, responder: responder)
    log = capture_task_log(worker, "release-log", ["task.fence", "task.release"])

    refute String.contains?(log, "task.release failed")
  end

  test "infrastructure failures at task suspend do not log per-failure lines" do
    responder =
      responder_with(fn
        "task.fence", _data -> {:ok, %{data: %{action: %{data: %{}}}}}
        "task.suspend", _data -> {:error, {:request_timeout, 50, "task.suspend"}}
        _kind, _data -> :next
      end)

    function = fn ctx, _args -> DurableNats.Context.run(ctx, "child", []) end
    %{worker: worker} = start_worker(function: function, responder: responder)
    log = capture_task_log(worker, "suspend-log", ["task.fence", "task.suspend"])

    refute String.contains?(log, "task.suspend failed")
  end

  test "infrastructure failures at task fulfill do not log per-failure lines" do
    responder =
      responder_with(fn
        "task.fulfill", _data -> {:error, {:request_timeout, 50, "task.fulfill"}}
        _kind, _data -> :next
      end)

    %{worker: worker} = start_worker(responder: responder)
    log = capture_task_log(worker, "fulfill-log", ["task.fulfill"])

    refute String.contains?(log, "task.fulfill failed")
  end

  test "a summary is not emitted when the failure count is zero" do
    %{worker: worker} = start_worker()

    state =
      callback_state(worker,
        request: :down,
        request_failure_count: 0,
        closed_reason: :connection_closed
      )

    {log, {:noreply, _state}} =
      capture_callback({:request_probe_result, :error, "timeout"}, state)

    assert count_message(log, "request transport still unavailable") == 0
  end

  test "a periodic summary resets the failure count after it is emitted" do
    %{worker: worker} = start_worker()

    state =
      callback_state(worker,
        request: :down,
        request_failure_count: 0,
        request_failure_reason: "timeout"
      )

    log =
      capture_log(fn ->
        {:noreply, state} =
          Worker.handle_info({:request_probe_result, :error, "timeout"}, state)

        {:noreply, _state} =
          Worker.handle_info({:request_probe_result, :error, "timeout"}, state)
      end)

    assert summary_counts(log) == [1, 1]
  end

  test "the first probe that finds the request transport down does not emit a summary" do
    %{worker: worker} = start_worker()

    state =
      callback_state(worker,
        request: :up,
        request_failure_count: 0,
        request_failure_reason: nil
      )

    {log, {:noreply, _state}} =
      capture_callback({:request_probe_result, :error, "timeout"}, state)

    assert count_message(log, "readiness=degraded transport=request") == 1
    assert count_message(log, "request transport still unavailable") == 0
  end

  test "a successful probe does not emit a summary while the request transport is down" do
    %{worker: worker} = start_worker()

    state =
      callback_state(worker,
        request: :down,
        request_failure_count: 1,
        request_failure_reason: "timeout",
        closed_reason: :connection_closed
      )

    {log, {:noreply, _state}} = capture_callback({:request_probe_result, :ok}, state)

    assert count_message(log, "request transport still unavailable") == 0
  end

  test "a successful request clears earlier failures from the next summary" do
    %{worker: worker} = start_worker()

    state =
      callback_state(worker,
        request: :down,
        request_failure_count: 1,
        request_failure_reason: "timeout"
      )

    log =
      capture_log(fn ->
        {:noreply, state} = Worker.handle_info({:request_probe_result, :ok}, state)

        {:noreply, state} =
          Worker.handle_info({:request_probe_result, :error, "connection_refused"}, state)

        {:noreply, _state} =
          Worker.handle_info({:request_probe_result, :error, "connection_refused"}, state)
      end)

    assert summary_counts(log) == [2]
  end

  test "request recovery logs the restored line once per down-to-up transition" do
    %{worker: worker} = start_worker()

    state =
      callback_state(worker,
        request: :down,
        delivery: :down,
        request_failure_count: 0
      )

    log =
      capture_log(fn ->
        {:noreply, state} = Worker.handle_info({:request_transport_result, :ok}, state)
        {:noreply, _state} = Worker.handle_info({:request_transport_result, :ok}, state)
      end)

    assert count_message(log, "request transport restored") == 1
  end

  test "request recovery does not log the restored line when the request was not down" do
    %{worker: worker} = start_worker()

    state = callback_state(worker, request: :up, delivery: :down)

    {log, {:noreply, _state}} = capture_callback({:request_transport_result, :ok}, state)

    assert count_message(log, "request transport restored") == 0
  end

  test "request recovery does not log the restored line while the request remains down" do
    %{worker: worker} = start_worker()

    state = callback_state(worker, request: :down, delivery: :down)

    {log, {:noreply, _state}} = capture_callback({:request_transport_result, :error}, state)

    assert count_message(log, "request transport restored") == 0
  end

  test "request recovery does not log the restored line when delivery is up" do
    %{worker: worker} = start_worker()

    state = callback_state(worker, request: :down, delivery: :up)

    {log, {:noreply, _state}} = capture_callback({:request_transport_result, :ok}, state)

    assert count_message(log, "request transport restored") == 0
  end

  test "listener inboxes differ for different promises on one client" do
    {:ok, engine} = PendingEngine.start_link()
    {:ok, nats} = FakeNats.start_link(owner: self())
    {:ok, recorder} = Recorder.start_link(self())

    on_exit(fn ->
      safe_stop(engine)
      safe_stop(nats)
      safe_stop(recorder)
    end)

    client = listener_client(nats, recorder, engine, "shared-origin")
    first = listener_address(client, "promise-a")
    second = listener_address(client, "promise-b")

    assert first != second
  end

  test "listener inboxes differ for clients with different connection holders" do
    {:ok, engine} = PendingEngine.start_link()
    {:ok, first_nats} = FakeNats.start_link(owner: self())
    {:ok, second_nats} = FakeNats.start_link(owner: self())
    {:ok, recorder} = Recorder.start_link(self())

    on_exit(fn ->
      safe_stop(engine)
      safe_stop(first_nats)
      safe_stop(second_nats)
      safe_stop(recorder)
    end)

    first_client = listener_client(first_nats, recorder, engine, "shared-origin")
    second_client = listener_client(second_nats, recorder, engine, "shared-origin")

    assert listener_address(first_client, "shared-promise") !=
             listener_address(second_client, "shared-promise")
  end

  test "listener inboxes differ for clients with different origins" do
    {:ok, engine} = PendingEngine.start_link()
    {:ok, nats} = FakeNats.start_link(owner: self())
    {:ok, recorder} = Recorder.start_link(self())

    on_exit(fn ->
      safe_stop(engine)
      safe_stop(nats)
      safe_stop(recorder)
    end)

    first_client = listener_client(nats, recorder, engine, "origin-a")
    second_client = listener_client(nats, recorder, engine, "origin-b")

    assert listener_address(first_client, "shared-promise") !=
             listener_address(second_client, "shared-promise")
  end

  test "a rescued heartbeat exception is logged as a defect and does not degrade readiness" do
    assert_heartbeat_crash_logged(
      fn -> raise "heartbeat rescue boom" end,
      "heartbeat rescue boom"
    )
  end

  test "a caught heartbeat throw is logged as a defect and does not degrade readiness" do
    assert_heartbeat_crash_logged(
      fn -> throw({:heartbeat_throw, "payload"}) end,
      "heartbeat_throw"
    )
  end

  test "request outage start and summary include the most recent bounded reason" do
    %{worker: worker} = start_worker()

    state =
      callback_state(worker,
        request: :up,
        delivery: :up,
        request_failure_count: 0,
        request_failure_reason: nil
      )

    log =
      capture_log(fn ->
        {:noreply, state} =
          Worker.handle_info(
            {:request_probe_result, :error, {:request_timeout, 50, "promise.get"}},
            state
          )

        {:noreply, _state} =
          Worker.handle_info(
            {:request_probe_result, :error,
             {503, "promise.get",
              %{"token" => "secret-token", "url" => "http://u:p@example.test"}}},
            state
          )
      end)

    assert String.contains?(log, "readiness=degraded transport=request reason=timeout")

    assert Enum.any?(log_entries(log), fn {_level, message} ->
             String.contains?(message, "request transport still unavailable") and
               String.contains?(message, "failures_since_last_summary=2") and
               String.contains?(message, "reason=status_503")
           end)

    refute String.contains?(log, "secret-token")
    refute String.contains?(log, "u:p@example.test")
    refute String.contains?(log, "promise.get")
  end

  test "failure reasons use a fixed bounded vocabulary" do
    cases = [
      {{:request_timeout, 50, "promise.get"}, "timeout"},
      {%Req.TransportError{reason: :econnrefused}, "connection_refused"},
      {{503, "promise.get", %{"token" => "secret-token"}}, "status_503"},
      {{:unexpected, "http://user:pass@example.test"}, "other"}
    ]

    %{worker: worker} = start_worker()

    for {reason, expected} <- cases do
      state =
        callback_state(worker,
          request: :up,
          delivery: :up,
          request_failure_count: 0,
          request_failure_reason: nil
        )

      {log, {:noreply, _state}} =
        capture_callback({:request_probe_result, :error, reason}, state)

      assert String.contains?(log, "reason=#{expected}")
      refute String.contains?(log, "secret-token")
      refute String.contains?(log, "user:pass@example.test")
      refute String.contains?(log, "promise.get")
    end
  end

  test "every request failure shape maps to one bounded reason" do
    cases = [
      {nil, nil},
      {{:ok, %{}}, nil},
      {{:error, :timeout}, "timeout"},
      {{:request_timeout, 50, "promise.get"}, "timeout"},
      {:timeout, "timeout"},
      {%Req.TransportError{reason: :timeout}, "timeout"},
      {:econnrefused, "connection_refused"},
      {%Req.TransportError{reason: :econnrefused}, "connection_refused"},
      {{503, "promise.get", nil}, "status_503"},
      {{500, "promise.get", nil}, "other"},
      {%Req.TransportError{reason: :closed}, "other"},
      {"timeout", "timeout"},
      {"connection_refused", "connection_refused"},
      {"status_503", "status_503"},
      {"other", "other"},
      {"http://user:pass@example.test", "other"}
    ]

    for {reason, expected} <- cases do
      assert Client.request_failure_reason(reason) == expected
    end
  end

  test "the request observer carries a bounded reason into the outage start line" do
    responder =
      responder_with(fn
        "task.acquire", _data -> {:error, :econnrefused}
        _kind, _data -> :next
      end)

    %{worker: worker} = start_worker(responder: responder)

    log =
      capture_log(fn ->
        execute(worker, "observer-reason", 0)
        assert_receive {:transport_request, "task.acquire", _data, _mode, _at_ms}, 2_000
        assert wait_until(fn -> worker_state(worker).request == :down end)
      end)

    assert String.contains?(
             log,
             "readiness=degraded transport=request reason=connection_refused"
           )
  end

  test "the probe carries a bounded reason into the outage start line" do
    responder =
      responder_with(fn
        "promise.get", %{"id" => @probe_id} ->
          {:error, {503, "promise.get", "unavailable"}}

        _kind, _data ->
          :next
      end)

    %{worker: worker} = start_worker(responder: responder)
    send(worker, {:request_transport_result, :ok})
    assert wait_until(fn -> worker_state(worker).probe_timer != nil end)

    log =
      capture_log(fn ->
        drive_probe(worker)
      end)

    assert String.contains?(log, "readiness=degraded transport=request reason=status_503")
    refute String.contains?(log, "unavailable")
  end

  defp start_worker(opts \\ []) do
    owner = self()
    responder = Keyword.get(opts, :responder, engine_responder(owner))
    {:ok, recorder} = Recorder.start_link(owner)
    {:ok, nats} = FakeNats.start_link(owner: owner)

    transport =
      fn kind, data ->
        case Recorder.record(recorder, kind, data) do
          :down -> {:error, {:request_timeout, 1, kind}}
          :up -> responder.(kind, data)
        end
      end

    client = %Client{
      http_url: "http://unused",
      lazy_nats: nats,
      group: "outage",
      origin: "outage",
      transport: transport
    }

    function = Keyword.get(opts, :function, fn _ctx, _args -> :done end)
    function_entry = Keyword.get(opts, :function_entry, function)

    worker_opts =
      opts
      |> Keyword.take([:ttl])
      |> Keyword.put_new(:ttl, 1_000)
      |> Keyword.put_new(:group, "outage")
      |> Keyword.put_new(:pid, "outage-worker")

    {:ok, worker} = Worker.start_link(client, %{"fun" => function_entry}, worker_opts)

    on_exit(fn ->
      if Process.alive?(worker) do
        try do
          Worker.stop(worker, 100)
        catch
          :exit, _ -> :ok
        end
      end

      if Process.alive?(nats) do
        try do
          GenServer.stop(nats)
        catch
          :exit, _ -> :ok
        end
      end

      if Process.alive?(recorder) do
        try do
          Agent.stop(recorder)
        catch
          :exit, _ -> :ok
        end
      end
    end)

    %{worker: worker, recorder: recorder, nats: nats}
  end

  defp engine_responder(owner) do
    fn
      "task.acquire", %{"id" => id, "version" => version} ->
        send(owner, {:acquired, id, version})

        {:ok,
         %{
           data: %{
             task: %{version: version},
             promise: %{id: id, tags: %{"workflow:fn" => "fun"}, param: %{}}
           }
         }}

      "promise.get", %{"id" => id} ->
        {:error, {404, "promise.get", "not found: #{id}"}}

      "task.heartbeat", %{"tasks" => [%{"id" => id, "version" => version} | _]} ->
        send(owner, {:heartbeat, id, version})
        {:ok, %{data: %{}}}

      "task.fulfill", %{"id" => id, "version" => version} ->
        send(owner, {:fulfilled, id, version})
        {:ok, %{data: %{}}}

      "task.release", %{"id" => id, "version" => version} ->
        send(owner, {:released, id, version})
        {:ok, %{data: %{}}}

      "task.suspend", _data ->
        {:ok, %{head: %{status: 200}, data: %{}}}

      kind, data ->
        {:error, {:unexpected_request, kind, data}}
    end
  end

  defp handle_pending_engine(engine, kind, data) do
    case kind do
      "promise.get" ->
        {:ok, %{data: %{promise: PendingEngine.promise(engine)}}}

      "promise.register_listener" ->
        :ok = PendingEngine.register_listener(engine, data["address"])
        {:ok, %{data: %{promise: PendingEngine.promise(engine)}}}

      _ ->
        {:error, {:unexpected_request, kind, data}}
    end
  end

  defp gated_function(owner) do
    fn ctx, _args ->
      task_id = Agent.get(ctx, & &1.task_id)
      send(owner, {:handler_started, task_id, self()})

      receive do
        {:finish, ^task_id, action} -> apply_finish_action(ctx, task_id, action)
      end
    end
  end

  defp apply_finish_action(_ctx, _task_id, :settle), do: :done

  defp apply_finish_action(ctx, _task_id, :step) do
    DurableNats.Context.run(ctx, "child-step", [1])
  end

  defp measure_inflight(count, duration_ms, action) do
    label = "n#{count}-#{action}"
    %{worker: worker, recorder: recorder} = start_worker(function: gated_function(self()))

    handlers =
      for index <- 1..count do
        id = "#{label}-#{index}"
        execute(worker, id, 0)
        assert_receive {:handler_started, ^id, handler}, 2_000
        {id, handler}
      end

    :ok = Recorder.set_mode(recorder, :down)

    for _ <- 1..count do
      assert_receive {:transport_request, "task.heartbeat", _data, :down, _at_ms}, 3_000
    end

    :ok = Recorder.clear_requests(recorder)
    Process.sleep(duration_ms)

    heartbeat_requests =
      recorder
      |> Recorder.requests()
      |> Enum.filter(&(elem(&1, 0) == "task.heartbeat"))

    heartbeat_counts =
      Enum.frequencies_by(heartbeat_requests, fn {_kind, data, _at_ms} ->
        get_in(data, ["tasks", Access.at(0), "id"])
      end)

    :ok = Recorder.clear_requests(recorder)

    Enum.each(handlers, fn {id, handler} ->
      task_action =
        case action do
          :mixed ->
            if rem(String.to_integer(String.replace(id, ~r/\D/, "")), 2) == 0,
              do: :step,
              else: :settle

          other ->
            other
        end

      send(handler, {:finish, id, task_action})
    end)

    assert wait_until(fn -> map_size(worker_state(worker).monitors) == 0 end)

    write_counts =
      recorder
      |> Recorder.requests()
      |> Enum.map(&elem(&1, 0))
      |> Enum.filter(&(&1 in ["task.fence", "task.fulfill", "task.release"]))
      |> Enum.frequencies()

    %{
      heartbeat_counts: heartbeat_counts,
      heartbeat_delays_ms: heartbeat_delays(heartbeat_requests),
      write_counts: write_counts
    }
  end

  defp heartbeat_delays(requests) do
    requests
    |> Enum.group_by(fn {_kind, data, _at_ms} -> get_in(data, ["tasks", Access.at(0), "id"]) end)
    |> Map.new(fn {id, entries} ->
      times = entries |> Enum.map(&elem(&1, 2)) |> Enum.sort()
      delays = Enum.zip(times, Enum.drop(times, 1)) |> Enum.map(fn {a, b} -> b - a end)
      {id, delays}
    end)
  end

  defp assert_heartbeat_spacing(measurement) do
    assert Enum.all?(measurement.heartbeat_delays_ms, fn {_id, delays} ->
             Enum.all?(delays, &(&1 >= 900))
           end)
  end

  defp execute(worker, id, version) do
    body = Jason.encode!(%{kind: "execute", data: %{task: %{id: id, version: version}}})
    send(worker, {:msg, %{body: body}})
  end

  defp drive_probe(worker) do
    assert wait_until(fn ->
             state = worker_state(worker)
             state.probe_timer != nil and state.probe_pid == nil
           end)

    timer = worker_state(worker).probe_timer
    remaining = Process.read_timer(timer)
    assert is_integer(remaining)
    Process.cancel_timer(timer)
    send(worker, :run_request_probe)

    assert_receive {:transport_request, "promise.get", %{"id" => @probe_id}, _mode, _at_ms},
                   10_000

    assert wait_until(fn ->
             state = worker_state(worker)
             state.probe_timer != nil and state.probe_pid == nil
           end)

    remaining
  end

  defp drive_resubscribe(worker, expected_attempt \\ nil) do
    if expected_attempt do
      assert wait_until(fn -> worker_state(worker).resubscribe_attempt == expected_attempt end)
    end

    assert wait_until(fn -> worker_state(worker).resubscribe_timer != nil end)
    timer = worker_state(worker).resubscribe_timer
    remaining = Process.read_timer(timer)
    assert is_integer(remaining)
    Process.cancel_timer(timer)
    send(worker, :resubscribe)

    if expected_attempt do
      assert_receive {:subscribe_attempt, _subject, _group, _at_ms}, 2_000
    end

    remaining
  end

  defp assert_delay_in_bounds(attempt, delay) do
    base = resubscribe_base_ms(attempt)
    upper = min(base * 2, 4_000)
    delay >= base - 100 and delay <= upper + 150
  end

  defp resubscribe_base_ms(attempt) do
    min(5_000, 250 * Integer.pow(2, min(attempt - 1, 4)))
  end

  defp virtual_requests_per_minute(delays) do
    length(delays) * 60_000 / Enum.sum(delays)
  end

  defp request_kind_counts(requests) do
    requests
    |> Enum.map(&elem(&1, 0))
    |> Enum.frequencies()
  end

  defp worker_state(worker), do: :sys.get_state(worker)

  defp direct_child_count(parent) do
    Enum.count(Process.list(), fn pid ->
      Process.info(pid, :parent) == {:parent, parent}
    end)
  end

  defp resource_snapshot(nats) do
    %{children: direct_child_count(self()), process_count: :erlang.system_info(:process_count)}
    |> Map.put(:subscriptions, FakeNats.active_subscriptions(nats))
    |> Map.put(:monitors, monitor_count(nats))
  end

  defp monitor_count(pid) do
    case Process.info(pid, :monitors) do
      {:monitors, monitors} -> length(monitors)
      _ -> 0
    end
  end

  defp log_entries(log) do
    log
    |> String.split("\n", trim: true)
    |> Enum.map(fn line ->
      case Regex.run(~r/\[(\w+)\]\s*(.*)$/, line) do
        [_, level, message] -> {level, message}
        _ -> {"unknown", line}
      end
    end)
  end

  defp failure_log?({_level, message}) do
    String.contains?(message, [
      "failed",
      "readiness=degraded",
      "request transport still unavailable",
      "transient failure"
    ])
  end

  defp count_message(log, fragment) do
    log
    |> String.split("\n", trim: true)
    |> Enum.count(&String.contains?(&1, fragment))
  end

  defp wait_until(fun, timeout \\ 5_000) do
    deadline = System.monotonic_time(:millisecond) + timeout
    do_wait_until(fun, deadline)
  end

  defp do_wait_until(fun, deadline) do
    cond do
      fun.() ->
        true

      System.monotonic_time(:millisecond) >= deadline ->
        false

      true ->
        Process.sleep(20)
        do_wait_until(fun, deadline)
    end
  end

  defp safe_stop(pid) do
    if Process.alive?(pid) do
      try do
        GenServer.stop(pid)
      catch
        _, _ -> :ok
      end
    end

    :ok
  end

  defp responder_with(override) do
    fallback = engine_responder(self())

    fn kind, data ->
      case override.(kind, data) do
        :next -> fallback.(kind, data)
        result -> result
      end
    end
  end

  defp capture_task_log(worker, id, request_kinds) do
    capture_log(fn ->
      execute(worker, id, 0)

      for kind <- request_kinds do
        assert_receive {:transport_request, ^kind, _data, _mode, _at_ms}, 10_000
      end

      assert wait_until(fn -> map_size(worker_state(worker).monitors) == 0 end)
    end)
  end

  defp callback_state(worker, overrides) do
    defaults = %{
      request: :unknown,
      delivery: :up,
      request_failure_count: 0,
      request_failure_reason: nil,
      closed_reason: nil,
      probe_timer: make_ref(),
      probe_pid: nil,
      probe_monitor: nil
    }

    worker
    |> worker_state()
    |> Map.merge(defaults)
    |> Map.merge(Map.new(overrides))
  end

  defp capture_callback(message, state) do
    parent = self()

    log =
      capture_log(fn ->
        send(parent, {:callback_result, Worker.handle_info(message, state)})
      end)

    assert_receive {:callback_result, result}
    {log, result}
  end

  defp summary_counts(log) do
    ~r/failures_since_last_summary=(\d+)/
    |> Regex.scan(log)
    |> Enum.map(fn [_match, count] -> String.to_integer(count) end)
  end

  defp listener_client(nats, recorder, engine, origin) do
    transport =
      fn kind, data ->
        case Recorder.record(recorder, kind, data) do
          :down -> {:error, {:request_timeout, 50, kind}}
          :up -> handle_pending_engine(engine, kind, data)
        end
      end

    %Client{
      http_url: "http://unused",
      lazy_nats: nats,
      group: "outage",
      origin: origin,
      transport: transport
    }
  end

  defp listener_address(client, promise_id) do
    task = Task.async(fn -> Handle.result(Handle.new(promise_id, client), 500) end)

    assert_receive {:transport_request, "promise.register_listener",
                    %{"awaited" => ^promise_id, "address" => address}, :up, _at_ms},
                   10_000

    Task.shutdown(task, :brutal_kill)
    address
  end

  defp assert_heartbeat_crash_logged(crash, expected_reason) do
    {:ok, attempts} = Agent.start_link(fn -> 0 end)

    on_exit(fn ->
      if Process.alive?(attempts), do: Agent.stop(attempts)
    end)

    responder =
      fn kind, data ->
        case kind do
          "task.heartbeat" ->
            attempt = Agent.get_and_update(attempts, &{&1, &1 + 1})
            if attempt == 0, do: crash.(), else: {:ok, %{data: %{}}}

          _ ->
            engine_responder(self()).(kind, data)
        end
      end

    %{worker: worker} = start_worker(function: gated_function(self()), responder: responder)

    execute(worker, "heartbeat-crash", 0)
    assert_receive {:handler_started, "heartbeat-crash", _handler}, 10_000
    assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)

    log =
      capture_log(fn ->
        assert_receive {:transport_request, "task.heartbeat", _data, :up, _at_ms}, 10_000
        assert_receive {:transport_request, "task.heartbeat", _data, :up, _at_ms}, 10_000
      end)

    assert Enum.any?(log_entries(log), fn {level, message} ->
             level == "warning" and String.contains?(message, "heartbeat crashed") and
               String.contains?(message, expected_reason)
           end)

    assert Worker.readiness(worker) == %{state: :healthy}
    assert worker_state(worker).request_failure_count == 0
  end
end
