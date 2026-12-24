defmodule DurableNats.Worker do
  @moduledoc false

  use GenServer
  require Logger

  alias DurableNats.{
    Attempts,
    Cancellation,
    Client,
    Codec,
    Compensation,
    Context,
    EngineDiscovery,
    EngineIncompatibleError,
    EngineInfo,
    Journal,
    LazyNats,
    LeaseLostError,
    NondeterminismError,
    OperationalEvents,
    PayloadLimit,
    PayloadTooLargeError,
    Registry,
    RequestError,
    RetryAccounting,
    RetryPolicy,
    RetryPolicyMismatchError,
    SuspendError,
    TaskDelivery,
    WorkerProcessOwner
  }

  alias DurableNats.Cancellation.Observer

  require OperationalEvents

  @task_ttl_ms 30_000
  @readiness_probe_id "durable-nats-sdk-readiness-probe"
  @resubscribe_base_ms 250
  @resubscribe_max_ms 5_000
  @version_mismatch_log_capacity 1_024

  @typedoc "Transport whose health is being reported."
  @type transport :: :delivery | :request

  @typedoc "Terminal reason for a closed worker."
  @type closed_reason :: :connection_closed

  @typedoc "A point-in-time readiness snapshot for a worker."
  @type readiness ::
          %{state: :startup}
          | %{state: :healthy}
          | %{state: :degraded, transport: transport()}
          | %{state: :draining, active: non_neg_integer()}
          | %{state: :closed, reason: closed_reason()}

  @typedoc "Worker state"
  @type state :: %{
          client: Client.t(),
          functions: Registry.t(),
          group: String.t(),
          pid: String.t(),
          worker_pid: pid(),
          process_owner: pid(),
          supervisor: pid(),
          ttl: non_neg_integer(),
          worker_address: String.t(),
          subscription_id: term(),
          subscriptions: %{term() => term()},
          subscription_specs: [map()],
          declaration: [map()],
          version_aware?: boolean(),
          version_mismatch_log: MapSet.t({String.t(), non_neg_integer()}),
          version_mismatch_order: :queue.queue({String.t(), non_neg_integer()}),
          held: MapSet.t(TaskDelivery.t()),
          monitors: %{reference() => TaskDelivery.t()},
          pending: :queue.queue(TaskDelivery.t()),
          running: non_neg_integer(),
          max_concurrency: pos_integer() | :infinity,
          attempts: Attempts.t(),
          retry_accounting: :unknown | :run_wide | :worker_local,
          protection_parked: MapSet.t(String.t()),
          discovery_transport: :connect | :nats,
          stopping_from: GenServer.from() | nil,
          engine_info: EngineInfo.t() | nil,
          delivery: :up | :down,
          request: :unknown | :up | :down,
          connection_pid: pid() | nil,
          connection_monitor: reference() | nil,
          lazy_nats_monitor: reference() | nil,
          closed_reason: closed_reason() | nil,
          probe_interval_ms: pos_integer(),
          probe_timer: reference() | nil,
          probe_pid: pid() | nil,
          probe_monitor: reference() | nil,
          request_failure_count: non_neg_integer(),
          request_failure_reason: String.t() | nil,
          resubscribe_timer: reference() | nil,
          resubscribe_attempt: non_neg_integer(),
          own_connection: boolean(),
          events: OperationalEvents.dispatcher() | nil,
          cleanup_timeout_ms: non_neg_integer(),
          cancellation: Observer.t() | nil
        }

  @spec start_link(Client.t(), Registry.t(), keyword()) ::
          GenServer.on_start()
  def start_link(%Client{} = client, functions_map, opts \\ []) do
    with {:ok, client} <- apply_payload_protection(client, opts),
         {:ok, plan} <- Registry.plan(functions_map),
         {:ok, _own_connection} <-
           validate_own_connection(Keyword.get(opts, :own_connection, false), client),
         {:ok, required} <- normalize_capabilities(Keyword.get(opts, :required_capabilities)),
         {:ok, optional} <- normalize_capabilities(Keyword.get(opts, :optional_capabilities)),
         {:ok, observers} <-
           OperationalEvents.normalize_observers(Keyword.get(opts, :operational_events)),
         {:ok, engine_info} <- admit(client, required, optional, opts) do
      do_start_link(client, functions_map, plan, opts, engine_info, observers)
    end
  end

  defp apply_payload_protection(client, opts) do
    case Keyword.fetch(opts, :payload_protection) do
      :error ->
        {:ok, client}

      {:ok, nil} ->
        {:ok, %{client | payload_protection: nil}}

      {:ok, protection} ->
        {:ok, %{client | payload_protection: DurableNats.PayloadProtection.new(protection)}}
    end
  rescue
    exception -> {:error, exception}
  end

  @doc """
  Reject registration after the worker has started.

  Registrations are the function map passed to `start_link/3` and are fixed
  for the life of the worker. Start another worker to serve a different set.
  """
  @spec register(GenServer.server(), String.t(), Registry.entry()) ::
          {:error, :registration_closed}
  def register(_worker, _name, _entry), do: {:error, :registration_closed}

  @doc false
  @spec register(GenServer.server(), String.t(), Registry.fun(), keyword()) ::
          {:error, :registration_closed}
  def register(_worker, _name, _fun, _opts), do: {:error, :registration_closed}

  defp do_start_link(client, functions_map, plan, opts, engine_info, observers) do
    GenServer.start_link(
      __MODULE__,
      {client, functions_map, plan, opts, engine_info, observers}
    )
  end

  @impl GenServer
  def init({client, functions_map, plan, opts, engine_info, observers}) do
    group = Keyword.get(opts, :group, client.group)
    pid_str = Keyword.get(opts, :pid, new_pid())
    ttl = Keyword.get(opts, :ttl, @task_ttl_ms)
    max_concurrency = Keyword.get(opts, :max_concurrency, :infinity)
    own_connection = Keyword.get(opts, :own_connection, false)

    cleanup_timeout_ms =
      Keyword.get(opts, :cleanup_timeout_ms, Keyword.get(opts, :cleanup_timeout, 10_000))

    worker_address = Client.worker_address(group)
    subscription_specs = subscription_specs(group, plan)

    with {:ok, max_concurrency} <- validate_max_concurrency(max_concurrency),
         {:ok, own_connection} <- validate_own_connection(own_connection, client),
         {:ok, cleanup_timeout_ms} <- validate_cleanup_timeout(cleanup_timeout_ms),
         {:ok, process_owner, supervisor} <- start_task_supervisor() do
      init_with_subscription(
        client,
        functions_map,
        group,
        pid_str,
        ttl,
        max_concurrency,
        worker_address,
        plan,
        subscription_specs,
        engine_info,
        supervisor,
        process_owner,
        own_connection,
        observers,
        Keyword.get(opts, :discovery_transport, :connect),
        cleanup_timeout_ms
      )
    else
      {:error, reason} -> {:stop, reason}
    end
  end

  defp init_with_subscription(
         client,
         functions_map,
         group,
         pid_str,
         ttl,
         max_concurrency,
         worker_address,
         plan,
         subscription_specs,
         engine_info,
         supervisor,
         process_owner,
         own_connection,
         observers,
         discovery_transport,
         cleanup_timeout_ms
       ) do
    case subscribe_all(client.lazy_nats, subscription_specs) do
      {:ok, subscriptions} ->
        client = %{client | request_observer: self()}
        subscription_id = Map.get(subscriptions, :legacy) || first_subscription(subscriptions)

        state = %{
          client: client,
          functions: functions_map,
          group: group,
          pid: pid_str,
          worker_pid: self(),
          process_owner: process_owner,
          supervisor: supervisor,
          ttl: ttl,
          worker_address: worker_address,
          subscription_id: subscription_id,
          subscriptions: subscriptions,
          subscription_specs: subscription_specs,
          declaration: plan.declaration,
          version_aware?: plan.version_aware?,
          version_mismatch_log: MapSet.new(),
          version_mismatch_order: :queue.new(),
          held: MapSet.new(),
          monitors: %{},
          pending: :queue.new(),
          running: 0,
          max_concurrency: max_concurrency,
          attempts: Attempts.new(),
          protection_parked: MapSet.new(),
          retry_accounting: initial_retry_accounting(engine_info),
          discovery_transport: discovery_transport,
          stopping_from: nil,
          engine_info: engine_info,
          delivery: :up,
          request: :unknown,
          connection_pid: nil,
          connection_monitor: nil,
          lazy_nats_monitor: nil,
          closed_reason: nil,
          probe_interval_ms: max(1_000, div(ttl, 2)),
          probe_timer: nil,
          probe_pid: nil,
          probe_monitor: nil,
          request_failure_count: 0,
          request_failure_reason: nil,
          resubscribe_timer: nil,
          resubscribe_attempt: 0,
          own_connection: own_connection,
          events: start_event_dispatcher(observers),
          cleanup_timeout_ms: cleanup_timeout_ms,
          cancellation: nil
        }

        state = monitor_nats(state)
        state = if state.delivery == :down, do: schedule_resubscribe(state, 0), else: state

        Enum.each(subscription_specs, fn spec ->
          Logger.info("worker subscribing to subject=#{spec.subject} pid=#{pid_str}")
        end)

        state = announce(state)
        {:ok, state}

      {:error, reason, _subscriptions} ->
        nats_url = get_nats_url(client)
        {:stop, "NATS connect to #{nats_url} failed: #{inspect(reason)}"}
    end
  end

  defp subscription_specs(group, plan) do
    versioned =
      for {function, version} <- plan.versioned do
        %{
          key: {:version, function, version},
          subject: Client.worker_subject(group, version),
          queue_group: Client.worker_queue_group(function, version)
        }
      end

    legacy =
      if not plan.version_aware? or plan.legacy != [] do
        [
          %{
            key: :legacy,
            subject: Client.worker_subject(group),
            queue_group: "workflow-consumers"
          }
        ]
      else
        []
      end

    legacy ++ versioned
  end

  defp subscribe_all(nats, specs) do
    try do
      Enum.reduce_while(specs, {:ok, %{}}, fn spec, {:ok, subscriptions} ->
        case LazyNats.subscribe(nats, spec.subject, spec.queue_group) do
          {:ok, sid} ->
            {:cont, {:ok, Map.put(subscriptions, spec.key, sid)}}

          {:error, reason} ->
            Enum.each(Map.values(subscriptions), &LazyNats.unsubscribe(nats, &1))
            {:halt, {:error, reason, subscriptions}}
        end
      end)
    catch
      :exit, reason -> {:error, {:connection_closed, reason}, %{}}
    end
  end

  defp first_subscription(subscriptions) do
    case Map.values(subscriptions) do
      [] -> nil
      [sid | _] -> sid
    end
  end

  defp announce(%{version_aware?: false} = state), do: state

  defp announce(state) do
    data = %{"group" => state.group, "declaration" => state.declaration}

    result =
      try do
        Client.raw_request(state.client, "worker.announce", data)
      catch
        kind, reason -> {:error, {kind, reason}}
      end

    case result do
      {:ok, _response} ->
        Logger.debug("worker: announced group=#{state.group}")

      {:error, reason} ->
        Logger.warning("worker: announce failed group=#{state.group} reason=#{inspect(reason)}")
    end

    state
  end

  defp start_event_dispatcher(nil), do: nil

  defp start_event_dispatcher(observers) do
    counters = OperationalEvents.new_counters()
    suspensions = OperationalEvents.new_suspension_table()
    capacity = OperationalEvents.default_queue_capacity()
    dispatcher = OperationalEvents.start_dispatcher(observers, counters, capacity)
    monitor = Process.monitor(dispatcher)
    _watchdog = OperationalEvents.start_watchdog(self(), dispatcher)
    dispatcher_table = OperationalEvents.new_dispatcher_table(dispatcher)

    %{
      pid: dispatcher,
      dispatcher_table: dispatcher_table,
      monitor: monitor,
      counters: counters,
      capacity: capacity,
      observers: observers,
      suspensions: suspensions
    }
  end

  defp start_task_supervisor do
    with {:ok, process_owner} <- WorkerProcessOwner.start(self()),
         {:ok, supervisor} <- WorkerProcessOwner.task_supervisor(process_owner) do
      {:ok, process_owner, supervisor}
    end
  end

  defp validate_max_concurrency(:infinity), do: {:ok, :infinity}
  defp validate_max_concurrency(value) when is_integer(value) and value > 0, do: {:ok, value}
  defp validate_max_concurrency(value), do: {:error, {:invalid_max_concurrency, value}}

  defp validate_cleanup_timeout(value) when is_integer(value) and value >= 0,
    do: {:ok, value}

  defp validate_cleanup_timeout(value), do: {:error, {:invalid_cleanup_timeout_ms, value}}

  defp validate_own_connection(value, _client) when not is_boolean(value),
    do: {:error, {:invalid_own_connection, value}}

  defp validate_own_connection(true, %Client{nats_ownership: :external}),
    do: {:error, {:invalid_connection_ownership, :external}}

  defp validate_own_connection(value, _client), do: {:ok, value}

  defp monitor_nats(state) do
    lazy_nats_monitor =
      if Process.alive?(state.client.lazy_nats) do
        Process.monitor(state.client.lazy_nats)
      end

    state
    |> Map.put(:lazy_nats_monitor, lazy_nats_monitor)
    |> refresh_connection_monitor()
  end

  defp refresh_connection_monitor(state) do
    state = clear_connection_monitor(state)

    case nats_connection_pid(state.client.lazy_nats) do
      pid when is_pid(pid) ->
        if Process.alive?(pid) do
          %{state | connection_pid: pid, connection_monitor: Process.monitor(pid)}
        else
          %{state | delivery: :down}
        end

      _ ->
        state
    end
  end

  defp clear_connection_monitor(state) do
    if state.connection_monitor do
      Process.demonitor(state.connection_monitor, [:flush])
    end

    %{state | connection_pid: nil, connection_monitor: nil}
  end

  defp nats_connection_pid(lazy_nats) do
    lazy_nats
    |> :sys.get_state()
    |> Map.get(:conn)
  catch
    _, _ -> nil
  end

  @impl GenServer
  def handle_call(:graceful_stop, from, %{stopping_from: nil} = state) do
    state =
      state
      |> cancel_probe()
      |> cancel_resubscribe()
      |> Map.put(:pending, :queue.new())
      |> Map.put(:delivery, :down)

    _ = safe_unsubscribe(state)

    if map_size(state.monitors) == 0 do
      finalize_stop(state, :reply)
    else
      {:noreply, %{state | stopping_from: from}}
    end
  end

  def handle_call(:graceful_stop, _from, state), do: {:reply, {:error, :stopping}, state}

  def handle_call(:readiness, _from, state), do: {:reply, readiness_value(state), state}

  def handle_call(:operational_event_stats, _from, state) do
    stats =
      case state.events do
        nil -> %{dropped: 0, failed: 0}
        events -> OperationalEvents.stats(events.counters)
      end

    {:reply, stats, state}
  end

  def handle_call(:resource_counts_for_test, _from, state) do
    {:reply, resource_counts(state), state}
  end

  def handle_call(:engine_info, _from, state), do: {:reply, state.engine_info, state}

  def handle_call(:retry_accounting_mode, _from, state) do
    {:reply, public_retry_accounting_mode(state.retry_accounting), state}
  end

  def handle_call(:resolve_retry_accounting, _from, state) do
    {state, mode} = resolve_retry_accounting(state)
    {:reply, mode, state}
  end

  def handle_call({:retry_attempt, task_id}, _from, state),
    do: {:reply, Attempts.count(state.attempts, task_id), state}

  def handle_call({:note_version_mismatch, key}, _from, state) do
    if MapSet.member?(state.version_mismatch_log, key) do
      {:reply, false, state}
    else
      log = MapSet.put(state.version_mismatch_log, key)
      order = :queue.in(key, state.version_mismatch_order)
      {log, order} = bound_version_mismatch_log(log, order)

      {:reply, true, %{state | version_mismatch_log: log, version_mismatch_order: order}}
    end
  end

  @impl GenServer
  def handle_info({:msg, _message}, %{stopping_from: from} = state) when not is_nil(from),
    do: {:noreply, state}

  def handle_info({:msg, _message}, %{closed_reason: reason} = state) when not is_nil(reason),
    do: {:noreply, state}

  def handle_info({:msg, %{body: body}}, state), do: {:noreply, dispatch(body, state)}

  def handle_info({:request_transport_result, status}, state) do
    {:noreply, record_request_result(state, status, nil)}
  end

  def handle_info({:request_transport_result, status, reason}, state) do
    {:noreply, record_request_result(state, status, reason)}
  end

  def handle_info({:protection_parked, task_id}, state) do
    {:noreply, %{state | protection_parked: MapSet.put(state.protection_parked, task_id)}}
  end

  def handle_info(:run_request_probe, state) do
    state = %{state | probe_timer: nil}

    cond do
      state.closed_reason != nil or state.stopping_from != nil ->
        {:noreply, state}

      state.probe_pid != nil ->
        {:noreply, ensure_probe_timer(state)}

      true ->
        {:noreply, start_probe(state)}
    end
  end

  def handle_info({:request_probe_result, status}, state) do
    handle_probe_result(state, status, nil)
  end

  def handle_info({:request_probe_result, status, reason}, state) do
    handle_probe_result(state, status, reason)
  end

  def handle_info(:resubscribe, state) do
    {:noreply, resubscribe(%{state | resubscribe_timer: nil})}
  end

  def handle_info({:DOWN, ref, :process, _pid, reason}, state) do
    cond do
      ref == state.connection_monitor ->
        {:noreply, handle_connection_down(state, reason)}

      ref == state.lazy_nats_monitor ->
        {:noreply, handle_lazy_nats_down(state)}

      ref == state.probe_monitor ->
        {:noreply, handle_probe_down(state)}

      ref == event_monitor(state) ->
        handle_event_dispatcher_down(state)

      Map.has_key?(state.monitors, ref) ->
        handle_task_down(ref, state)

      true ->
        {:noreply, state}
    end
  end

  def handle_info(_msg, state), do: {:noreply, state}

  defp handle_probe_result(state, status, reason) do
    was_down = state.request == :down

    state =
      state
      |> clear_probe_monitor()
      |> record_request_result(status, reason)

    state =
      if was_down and status != :ok do
        if state.request_failure_count > 0 do
          reason = Client.request_failure_reason(state.request_failure_reason) || "other"

          Logger.warning(
            "worker: request transport still unavailable failures_since_last_summary=#{state.request_failure_count} reason=#{reason}"
          )
        end

        %{state | request_failure_count: 0, request_failure_reason: nil}
      else
        state
      end

    {:noreply, state}
  end

  defp handle_task_down(ref, state) do
    {delivery, monitors} = Map.pop(state.monitors, ref)

    next = %{
      state
      | held: MapSet.delete(state.held, delivery),
        monitors: monitors,
        running: state.running - 1
    }

    next = start_pending(next)

    if next.stopping_from && map_size(next.monitors) == 0 do
      GenServer.reply(next.stopping_from, :ok)
      finalize_stop(%{next | stopping_from: nil})
    else
      {:noreply, next}
    end
  end

  defp finalize_stop(state, reply \\ nil) do
    shutdown_events(state)

    if state.own_connection do
      LazyNats.stop(state.client.lazy_nats)
    end

    WorkerProcessOwner.shutdown(state.process_owner)

    if reply == :reply do
      {:stop, :normal, :ok, state}
    else
      {:stop, :normal, state}
    end
  end

  defp event_monitor(%{events: nil}), do: nil
  defp event_monitor(%{events: events}), do: events.monitor

  defp shutdown_events(%{events: nil}), do: :ok

  defp shutdown_events(%{events: events}) do
    OperationalEvents.shutdown(events)
    :ok
  end

  defp resource_counts(state) do
    events = state.events

    %{
      worker: process_counts(self()),
      process_owner: process_counts(state.process_owner),
      task_supervisor: process_counts(state.supervisor),
      task_children: task_children(state.supervisor),
      held: MapSet.size(state.held),
      monitors: map_size(state.monitors),
      pending: :queue.len(state.pending),
      running: state.running,
      attempts: table_size(state.attempts),
      suspensions: table_size(events && events.suspensions),
      dispatcher_table: table_size(events && events.dispatcher_table),
      event_pending: event_pending(events),
      probe_timer: timer_active?(state.probe_timer),
      probe_child: is_pid(state.probe_pid),
      resubscribe_timer: timer_active?(state.resubscribe_timer),
      connection_monitor: is_reference(state.connection_monitor),
      lazy_nats_monitor: is_reference(state.lazy_nats_monitor),
      ets_tables: owned_ets_tables(self())
    }
  end

  defp process_counts(pid) do
    case Process.info(pid, [:monitors, :links, :message_queue_len]) do
      nil ->
        %{alive: false, monitors: 0, links: 0, message_queue_len: 0}

      info ->
        %{
          alive: true,
          monitors: length(info[:monitors]),
          links: length(info[:links]),
          message_queue_len: info[:message_queue_len]
        }
    end
  end

  defp task_children(supervisor) do
    length(Task.Supervisor.children(supervisor))
  catch
    :exit, _ -> 0
  end

  defp table_size(nil), do: 0
  defp table_size(table), do: :ets.info(table, :size)

  defp event_pending(nil), do: 0
  defp event_pending(events), do: OperationalEvents.pending(events.counters)

  defp timer_active?(nil), do: false
  defp timer_active?(timer), do: is_integer(Process.read_timer(timer))

  defp owned_ets_tables(pid) do
    for table <- :ets.all(), :ets.info(table, :owner) == pid do
      %{name: :ets.info(table, :name), size: :ets.info(table, :size)}
    end
    |> Enum.sort_by(&{&1.name, &1.size})
  end

  defp handle_event_dispatcher_down(state) do
    case state.events do
      nil ->
        {:noreply, state}

      events ->
        if OperationalEvents.in_flight?(events.counters) do
          OperationalEvents.record_failures(events.counters, 1)
        end

        if state.stopping_from != nil or state.closed_reason != nil do
          {:noreply, %{state | events: nil}}
        else
          OperationalEvents.reset_counters(events.counters)

          dispatcher =
            OperationalEvents.start_dispatcher(events.observers, events.counters, events.capacity)

          monitor = Process.monitor(dispatcher)
          _watchdog = OperationalEvents.start_watchdog(self(), dispatcher)
          :ok = OperationalEvents.update_dispatcher(events.dispatcher_table, dispatcher)

          {:noreply, %{state | events: %{events | pid: dispatcher, monitor: monitor}}}
        end
    end
  end

  @doc "Stop intake and wait for active handler tasks to finish."
  @spec stop(pid(), timeout()) :: :ok | {:error, :stopping}
  def stop(pid, timeout \\ 5_000) do
    monitor = Process.monitor(pid)
    started = System.monotonic_time(:millisecond)

    result =
      try do
        GenServer.call(pid, :graceful_stop, timeout)
      catch
        kind, reason ->
          Process.demonitor(monitor, [:flush])
          :erlang.raise(kind, reason, __STACKTRACE__)
      end

    # The reply is sent before the worker finishes tearing down, so wait for it to
    # exit; the wait shares the caller's budget so a deadline-aware stop stays
    # within its deadline.
    if result == :ok do
      receive do
        {:DOWN, ^monitor, :process, ^pid, _reason} -> :ok
      after
        remaining(timeout, started) -> Process.demonitor(monitor, [:flush])
      end
    else
      Process.demonitor(monitor, [:flush])
    end

    result
  end

  defp remaining(:infinity, _started), do: :infinity

  defp remaining(timeout, started) do
    max(0, timeout - (System.monotonic_time(:millisecond) - started))
  end

  @typedoc "Result of a deadline-aware worker stop."
  @type stop_result ::
          {:drained, %{active: 0}}
          | {:deadline, %{active: non_neg_integer(), outcome: :unknown}}

  @doc "Stop intake with a caller-owned deadline and preserve uncertain outcomes."
  @spec stop_with_deadline(pid(), timeout()) :: stop_result()
  def stop_with_deadline(pid, timeout \\ 5_000) when is_integer(timeout) and timeout >= 0 do
    try do
      case stop(pid, timeout) do
        :ok -> {:drained, %{active: 0}}
        {:error, :stopping} -> deadline_result(pid)
      end
    catch
      :exit, {:timeout, _} -> deadline_result(pid)
    end
  end

  @doc "Return the discovery metadata observed during worker admission."
  @spec engine_info(pid()) :: EngineInfo.t() | nil
  def engine_info(pid) do
    GenServer.call(pid, :engine_info)
  end

  @doc """
  Return the worker's current readiness snapshot.

  The result is one of:

    * `%{state: :startup}` - the delivery subscription is not active yet, or no
      request-transport result has arrived yet.
    * `%{state: :healthy}` - the delivery subscription is active and the last
      request-transport check succeeded.
    * `%{state: :degraded, transport: :delivery | :request}` - one transport is
      unavailable and the worker is trying to recover. Delivery is reported
      when both transports are unavailable.
    * `%{state: :draining, active: count}` - stop was requested and `count`
      admitted attempts are still finishing.
    * `%{state: :closed, reason: :connection_closed}` - the worker cannot
      recover on its own. The application-owned connection process exited, or
      the connection holder exited.
  """
  @spec readiness(pid()) :: readiness()
  def readiness(pid) do
    GenServer.call(pid, :readiness)
  end

  @doc """
  Return the worker's operational-event delivery counters.

  `dropped` counts events not delivered because the bounded observer queue
  was full or the worker stopped with events queued. `failed` counts observer
  calls that raised, threw, exited, or killed their dispatcher. The counters
  are process-local and reset when the worker starts again.
  """
  @spec operational_event_stats(pid()) :: %{
          dropped: non_neg_integer(),
          failed: non_neg_integer()
        }
  def operational_event_stats(pid) do
    GenServer.call(pid, :operational_event_stats)
  end

  @doc false
  @spec resource_counts_for_test(pid()) :: map()
  def resource_counts_for_test(pid) do
    GenServer.call(pid, :resource_counts_for_test)
  end

  @doc """
  Return application failures charged to `task_id`.

  In `:worker_local` accounting mode this is the worker-process counter and a
  replacement worker starts at `0`. In `:run_wide` mode it is the retained
  engine count cached for telemetry. Transport failures, lease loss,
  suspension, and replay divergence do not increment it. Use
  `retry_accounting_mode/1` to label the value; never branch workflow logic on
  it.
  """
  @spec retry_attempt(pid(), String.t()) :: non_neg_integer()
  def retry_attempt(pid, task_id) do
    GenServer.call(pid, {:retry_attempt, task_id})
  end

  @doc """
  Return where the application retry budget is accounted.

  `:run_wide` means the engine advertises `task.retry_accounting.v1` and the
  worker has observed it. `:worker_local` is the fallback, including before
  capability discovery completes; it never claims durability.
  """
  @spec retry_accounting_mode(pid()) :: :run_wide | :worker_local
  def retry_accounting_mode(pid) do
    GenServer.call(pid, :retry_accounting_mode)
  end

  defp normalize_capabilities(nil), do: {:ok, MapSet.new()}
  defp normalize_capabilities(%MapSet{} = capabilities), do: {:ok, capabilities}

  defp normalize_capabilities(capabilities) when is_list(capabilities) do
    if Enum.all?(capabilities, &is_binary/1) do
      {:ok, MapSet.new(capabilities)}
    else
      {:error, {:invalid_capabilities, capabilities}}
    end
  end

  defp normalize_capabilities(capabilities), do: {:error, {:invalid_capabilities, capabilities}}

  defp admit(client, required, optional, opts) do
    if MapSet.size(required) == 0 and MapSet.size(optional) == 0 do
      {:ok, nil}
    else
      transport = Keyword.get(opts, :discovery_transport, :connect)

      case EngineDiscovery.discover(client, transport: transport) do
        {:ok, info} ->
          verify_capabilities(info, required, optional)

        {:error, reason} ->
          if MapSet.size(required) == 0 and EngineDiscovery.discovery_error?(reason) do
            Logger.warning("worker: optional engine discovery unavailable: #{inspect(reason)}")
            {:ok, nil}
          else
            {:error, reason}
          end
      end
    end
  end

  defp verify_capabilities(info, required, optional) do
    missing_required = MapSet.difference(required, info.capabilities)

    if MapSet.size(missing_required) > 0 do
      missing = missing_required |> MapSet.to_list() |> Enum.sort()

      {:error,
       %EngineIncompatibleError{
         message: "engine is missing required capabilities: #{Enum.join(missing, ", ")}",
         missing_capabilities: missing_required,
         engine_info: info,
         status: nil
       }}
    else
      missing_optional = MapSet.difference(optional, info.capabilities)

      if MapSet.size(missing_optional) > 0 do
        missing = missing_optional |> MapSet.to_list() |> Enum.sort()

        Logger.warning(
          "worker: optional engine capabilities unavailable: #{Enum.join(missing, ", ")}"
        )
      end

      {:ok, info}
    end
  end

  defp initial_retry_accounting(nil), do: :unknown

  defp initial_retry_accounting(%EngineInfo{capabilities: capabilities}) do
    retry_accounting_mode_from_capability(
      MapSet.member?(capabilities, RetryAccounting.capability())
    )
  end

  defp resolve_retry_accounting(%{retry_accounting: mode} = state)
       when mode in [:run_wide, :worker_local],
       do: {state, mode}

  defp resolve_retry_accounting(%{retry_accounting: :unknown} = state) do
    mode =
      discover_retry_accounting(
        state.client,
        Map.get(state, :discovery_transport, :connect)
      )

    {%{state | retry_accounting: mode}, mode}
  end

  defp discover_retry_accounting(%Client{capabilities: %MapSet{} = capabilities}, _transport) do
    retry_accounting_mode_from_capability(
      MapSet.member?(capabilities, RetryAccounting.capability())
    )
  end

  defp discover_retry_accounting(%Client{capabilities: capabilities}, _transport)
       when is_map(capabilities) do
    retry_accounting_mode_from_capability(
      Map.get(capabilities, RetryAccounting.capability(), false) == true
    )
  end

  defp discover_retry_accounting(%Client{transport: transport}, _transport)
       when is_function(transport, 2),
       do: :worker_local

  defp discover_retry_accounting(client, transport) do
    try do
      case EngineDiscovery.discover(client, transport: transport) do
        {:ok, %EngineInfo{capabilities: capabilities}} ->
          retry_accounting_mode_from_capability(
            MapSet.member?(capabilities, RetryAccounting.capability())
          )

        {:error, _reason} ->
          :worker_local
      end
    rescue
      _exception -> :worker_local
    catch
      _kind, _reason -> :worker_local
    end
  end

  defp retry_accounting_mode_from_capability(true), do: :run_wide
  defp retry_accounting_mode_from_capability(false), do: :worker_local

  defp public_retry_accounting_mode(:run_wide), do: :run_wide
  defp public_retry_accounting_mode(_mode), do: :worker_local

  defp deadline_result(pid) do
    {:deadline, %{active: active_handlers(pid), outcome: :unknown}}
  end

  defp active_handlers(pid) do
    if Process.alive?(pid) do
      try do
        pid
        |> :sys.get_state()
        |> Map.get(:monitors, %{})
        |> map_size()
      catch
        _, _ -> 0
      end
    else
      0
    end
  end

  defp dispatch(body, state) do
    case Jason.decode(body) do
      {:ok, %{"kind" => "execute"} = msg} ->
        task_id = get_in(msg, ["data", "task", "id"])
        task_version = get_in(msg, ["data", "task", "version"]) || 0

        if task_id,
          do: start_delivery(TaskDelivery.new(task_id, task_version), state),
          else: state

      {:ok, msg} ->
        Logger.debug("worker: ignoring message kind=#{msg["kind"]}")
        state

      {:error, _} ->
        Logger.warning("worker: invalid JSON in message, ignoring")
        state
    end
  end

  defp start_delivery(%TaskDelivery{} = delivery, state) do
    cond do
      MapSet.member?(Map.get(state, :protection_parked, MapSet.new()), delivery.task_id) ->
        state

      MapSet.member?(state.held, delivery) ->
        Logger.debug(
          "worker: duplicate delivery dropped task_id=#{delivery.task_id} version=#{delivery.version}"
        )

        state

      true ->
        state = %{state | held: MapSet.put(state.held, delivery)}

        if capacity_available?(state) do
          start_task(delivery, state)
        else
          %{state | pending: :queue.in(delivery, state.pending)}
        end
    end
  end

  defp capacity_available?(%{max_concurrency: :infinity}), do: true
  defp capacity_available?(%{max_concurrency: max, running: running}), do: running < max

  defp start_task(delivery, state) do
    {:ok, pid} =
      Task.Supervisor.start_child(state.supervisor, fn ->
        execute_task(delivery.task_id, delivery.version, state)
      end)

    ref = Process.monitor(pid)
    %{state | monitors: Map.put(state.monitors, ref, delivery), running: state.running + 1}
  end

  defp start_pending(%{stopping_from: from} = state) when not is_nil(from), do: state

  defp start_pending(state) do
    if capacity_available?(state) do
      case :queue.out(state.pending) do
        {{:value, delivery}, pending} ->
          start_pending(start_task(delivery, %{state | pending: pending}))

        {:empty, _pending} ->
          state
      end
    else
      state
    end
  end

  defp execute_task(task_id, task_version, state) do
    acquire_data =
      %{
        "id" => task_id,
        "version" => task_version,
        "pid" => state.pid,
        "ttl" => state.ttl
      }
      |> put_declaration(state.declaration)

    case Client.raw_request(state.client, "task.acquire", acquire_data) do
      {:error, {409, "task.acquire", data}} ->
        if version_mismatch?(data) do
          note_version_mismatch(state, task_id, task_version)
        else
          clear_rejected_acquisition(state, task_id, 409)
        end

      {:error, {status, _, _}} when status in [409, 404] ->
        clear_rejected_acquisition(state, task_id, status)

      {:error, reason} ->
        clear_suspension(state, task_id)

        log_request_failure(
          :error,
          "worker: acquire failed task_id=#{task_id} reason=#{inspect(reason)}",
          reason
        )

      {:ok, resp} ->
        case resp.data[:task] do
          %{version: acquired_version} = acquired_task ->
            retry_scope = resolve_retry_accounting_mode(state)
            retained_attempt = retained_retry_attempt(state, retry_scope, task_id, acquired_task)

            state =
              state
              |> Map.put(:retry_scope, retry_scope)
              |> Map.put(:retry_attempt, retained_attempt)
              |> Map.put(:retry_policy_id, Map.get(acquired_task, :policyId))
              |> prepare_run_state()

            acquired_promise = resp.data[:promise]
            preload = resp.data[:preload] || []

            OperationalEvents.emit(
              event_state(state),
              OperationalEvents.handler_admitted()
            )

            emit_wait_latency(state, task_id, task_version)

            cancellation = start_cancellation_observer(state, task_id, acquired_version)
            state = Map.put(state, :cancellation, cancellation)
            heartbeat_pid = start_heartbeat(state, task_id, acquired_version)
            state = Map.put(state, :heartbeat_pid, heartbeat_pid)
            begin_run(state)

            try do
              run_function(task_id, acquired_version, acquired_promise, preload, state)
            after
              stop_heartbeat(heartbeat_pid)
              Observer.finish(cancellation)
              finish_run(state)
            end

          _ ->
            Logger.error("worker: acquire returned an invalid task record task_id=#{task_id}")
            put_outcome_unless_lost(state, :abandoned)
        end
    end
  end

  defp start_cancellation_observer(state, task_id, task_version) do
    opts = [
      run_id: task_id,
      lease_pid: state.pid,
      lease_version: task_version,
      client: state.client,
      supervisor: state.supervisor,
      cleanup_timeout_ms: Map.get(state, :cleanup_timeout_ms, 10_000),
      transport: state.client.transport || :connect,
      owner: self()
    ]

    case Observer.start(opts) do
      {:ok, pid} ->
        pid

      {:error, reason} ->
        Logger.error(
          "worker: cancellation observer failed to start task_id=#{task_id} reason=#{inspect(reason)}"
        )

        nil
    end
  end

  defp put_declaration(data, []), do: data

  defp put_declaration(data, declaration) do
    Map.put(data, "declaration", declaration)
  end

  defp clear_rejected_acquisition(state, task_id, status) do
    Attempts.clear(state.attempts, task_id)
    clear_suspension(state, task_id)

    Logger.debug("worker: task already acquired or not found task_id=#{task_id} status=#{status}")
  end

  defp version_mismatch?(data) when is_map(data) do
    data["reason"] == "version_mismatch" or data[:reason] == "version_mismatch" or
      data["code"] == "version_mismatch" or data[:code] == "version_mismatch"
  end

  defp version_mismatch?(data) when is_binary(data) do
    data == "version_mismatch" or
      String.starts_with?(data, "task.acquire failed: version_mismatch: ")
  end

  defp version_mismatch?(_data), do: false

  defp note_version_mismatch(state, task_id, task_version) do
    first? =
      try do
        GenServer.call(state.worker_pid, {:note_version_mismatch, {task_id, task_version}})
      catch
        :exit, _reason -> false
      end

    if first? do
      Logger.debug(
        "worker: task is not mine task_id=#{task_id} version=#{task_version} reason=version_mismatch"
      )
    end

    :ok
  end

  defp bound_version_mismatch_log(log, order) do
    if MapSet.size(log) > @version_mismatch_log_capacity do
      {{:value, oldest}, order} = :queue.out(order)
      bound_version_mismatch_log(MapSet.delete(log, oldest), order)
    else
      {log, order}
    end
  end

  defp resolve_retry_accounting_mode(state) do
    case GenServer.call(state.worker_pid, :resolve_retry_accounting) do
      mode when mode in [:run_wide, :worker_local] -> mode
    end
  end

  defp retained_retry_attempt(state, :run_wide, task_id, acquired_task) do
    count = Map.get(acquired_task, :attemptCount, 0)
    count = if is_integer(count) and count >= 0, do: count, else: 0

    if count > 0 do
      Attempts.put(state.attempts, task_id, count)
    else
      Attempts.clear(state.attempts, task_id)
    end

    count
  end

  defp retained_retry_attempt(state, :worker_local, task_id, _acquired_task),
    do: Attempts.count(state.attempts, task_id)

  defp event_state(state), do: Map.get(state, :events)

  defp engine_capabilities(%{engine_info: %EngineInfo{capabilities: capabilities}}),
    do: capabilities

  defp engine_capabilities(_state), do: nil

  defp prepare_run_state(state) do
    if event_state(state) do
      Map.put(state, :run_flags, OperationalEvents.new_run_flags())
    else
      state
    end
  end

  defp clear_suspension(state, task_id) do
    if events = event_state(state) do
      OperationalEvents.delete_suspension(events.suspensions, task_id)
    end

    :ok
  end

  defp emit_wait_latency(state, task_id, delivery_version) do
    if events = event_state(state) do
      case OperationalEvents.take_suspension(events.suspensions, task_id, delivery_version) do
        nil ->
          :ok

        suspended_at ->
          OperationalEvents.emit_event(
            events,
            OperationalEvents.wait_latency(elapsed_ms(suspended_at), :redelivery)
          )
      end
    end
  end

  defp elapsed_ms(started_at) do
    max(0, System.monotonic_time(:millisecond) - started_at)
  end

  @run_key {__MODULE__, :operational_run}

  defp begin_run(state) do
    if event_state(state) do
      Process.put(@run_key, {:abandoned, 0, true})
    end

    :ok
  end

  defp put_outcome(state, outcome) do
    if event_state(state) do
      case Process.get(@run_key) do
        nil -> :ok
        {_current, steps, matched} -> Process.put(@run_key, {outcome, steps, matched})
      end
    end

    :ok
  end

  defp put_outcome_unless_lost(state, outcome) do
    if event_state(state) do
      case Process.get(@run_key) do
        nil -> :ok
        {:lost_ownership, _steps, _matched} -> :ok
        {_current, steps, matched} -> Process.put(@run_key, {outcome, steps, matched})
      end
    end

    :ok
  end

  defp mark_replay_unmatched(state) do
    if event_state(state) do
      case Process.get(@run_key) do
        nil -> :ok
        {outcome, steps, _matched} -> Process.put(@run_key, {outcome, steps, false})
      end
    end

    :ok
  end

  defp add_replayed_steps(state, count) when is_integer(count) and count > 0 do
    if event_state(state) do
      case Process.get(@run_key) do
        nil -> :ok
        {outcome, steps, matched} -> Process.put(@run_key, {outcome, steps + count, matched})
      end
    end

    :ok
  end

  defp add_replayed_steps(_state, _count), do: :ok

  defp finish_run(state) do
    case Process.get(@run_key) do
      nil ->
        :ok

      {outcome, steps, matched} ->
        outcome =
          if run_flags = Map.get(state, :run_flags) do
            if OperationalEvents.ownership_loss_claimed?(run_flags) do
              :lost_ownership
            else
              outcome
            end
          else
            outcome
          end

        events = Map.fetch!(state, :events)

        if steps > 0 or not matched do
          OperationalEvents.emit_event(
            events,
            OperationalEvents.replay_performed(steps, matched)
          )
        end

        OperationalEvents.emit_event(events, OperationalEvents.handler_finished(outcome))

        Process.delete(@run_key)
        :ok
    end
  end

  @doc false
  def run_function(task_id, task_version, promise, preload, state) do
    fn_name = get_fn_name(promise)
    fn_version = get_fn_version(promise)

    case validate_promise_tags(state, task_id, promise) do
      {:error, exception} ->
        park_protection(task_id, exception, state)

      :ok ->
        run_validated_function(
          task_id,
          task_version,
          promise,
          preload,
          state,
          fn_name,
          fn_version
        )
    end
  end

  defp run_validated_function(task_id, task_version, promise, preload, state, fn_name, fn_version) do
    case Registry.fetch(state.functions, fn_name, fn_version) do
      :error ->
        Logger.error(
          "worker: no function registered for name=#{fn_name} version=#{inspect(fn_version)}"
        )

        result =
          fulfill_reject(state, task_id, task_version, "function not found: #{fn_name}")

        note_settlement(state, result, :failed)
        result

      {:ok, fn_ref, registered_idempotent} ->
        case Codec.decode_args_safe(
               promise.param,
               codec_opts(state, task_id, :param)
             ) do
          {:ok, args} ->
            idempotent =
              compensation_idempotent(promise.tags, registered_idempotent)

            retry =
              compensation_retry_policy(promise.tags) ||
                Registry.retry_policy(state.functions, fn_name, fn_version)

            case verify_retry_policy(state, task_id, task_version, retry) do
              :ok ->
                do_run_loop(
                  task_id,
                  task_version,
                  {fn_ref, idempotent, retry},
                  args,
                  preload,
                  state
                )

              {:error, error} ->
                reject_retry_policy_mismatch(state, task_id, task_version, error)
            end

          {:error, exception} ->
            case protection_error(exception) do
              nil ->
                reason = "failed to decode function arguments: #{Exception.message(exception)}"
                Logger.error("worker: #{reason} task_id=#{task_id}")
                result = fulfill_reject(state, task_id, task_version, reason)
                note_settlement(state, result, :failed)
                result

              protection ->
                park_protection(task_id, protection, state)
            end
        end
    end
  end

  defp validate_promise_tags(state, task_id, promise) do
    Codec.validate_tags(promise.tags, codec_opts(state, task_id, :param))
    :ok
  rescue
    exception -> {:error, exception}
  end

  defp do_run_loop(task_id, task_version, {fn_ref, idempotent, _} = fn_spec, args, preload, state) do
    with {:ok, journal} <- Journal.load(state.client, task_id),
         {:ok, marker} <- open_inflight(task_id, idempotent, state) do
      case marker do
        {:interrupted, marker_id} ->
          Attempts.clear(state.attempts, task_id)

          result = fulfill_interrupted(state, task_id, task_version)
          note_settlement(state, result, :failed)
          close_if_committed(result, marker_id, state)

        _ ->
          result = attempt(task_id, task_version, fn_ref, args, journal ++ preload, state)
          settle_attempt(result, task_id, task_version, fn_spec, args, state, marker)
      end
    else
      {:error, reason} ->
        load_failed(task_id, task_version, reason, fn_spec, state)
    end
  end

  defp load_failed(task_id, task_version, reason, fn_spec, state) do
    if match?(%DurableNats.ParentCanceledError{}, reason) do
      Observer.observe_parent(Map.get(state, :cancellation), reason.parent_id)
      :ok
    else
      do_load_failed(task_id, task_version, reason, fn_spec, state)
    end
  end

  defp do_load_failed(task_id, task_version, reason, fn_spec, state) do
    if Client.infrastructure_error?(reason) do
      log_request_failure(
        :error,
        "worker: journal or marker access failed, releasing task_id=#{task_id} reason=#{inspect(reason)}",
        reason
      )

      release_task(state, task_id, task_version)
    else
      exception = %RequestError{child_id: task_id, reason: reason}
      fail_attempt(task_id, task_version, exception, fn_spec, state)
    end
  end

  defp attempt(task_id, task_version, fn_ref, args, preload, state) do
    {:ok, ctx} =
      Context.start_link(task_id, task_version, preload, state.client, state.worker_address,
        retry_attempt: Map.get(state, :retry_attempt, Attempts.count(state.attempts, task_id)),
        retry_attempt_scope: Map.get(state, :retry_scope, :worker_local),
        replay_tracking: event_state(state) != nil,
        capabilities: engine_capabilities(state),
        cancellation: Map.get(state, :cancellation),
        pid: Map.get(state, :pid, "")
      )

    task =
      Task.async(fn ->
        try do
          result = fn_ref.(ctx, args)
          check_consumed(ctx, {:done, result})
        rescue
          e in SuspendError ->
            {:suspended, SuspendError.awaited(e)}

          e in DurableNats.SignalSuspendError ->
            {:already_suspended, e}

          e in NondeterminismError ->
            {:diverged, e}

          e in DurableNats.TransientError ->
            {:transient, e}

          e in LeaseLostError ->
            {:abandoned, e}

          e in DurableNats.RunCanceledError ->
            {:canceled, e}

          e in DurableNats.ParentCanceledError ->
            {:canceled, e}

          e ->
            if Client.unrecognized_reply?(request_reason(e)) do
              {:error, e}
            else
              check_consumed(ctx, {:error, e})
            end
        end
      end)

    try do
      task
      |> Task.await(:infinity)
      |> then(&aborted_or(ctx, &1))
    after
      record_replay(state, ctx)
      Agent.stop(ctx)
    end
  end

  defp record_replay(state, ctx) do
    if event_state(state) != nil do
      add_replayed_steps(state, Context.replayed_steps(ctx))
    end

    :ok
  end

  defp aborted_or(ctx, result) do
    case Context.aborted(ctx) do
      nil -> result
      %LeaseLostError{} = e -> {:abandoned, e}
      e -> {:transient, e}
    end
  end

  defp check_consumed(ctx, result) do
    case Context.unconsumed(ctx) do
      nil -> tag_compensation(ctx, result)
      error -> {:diverged, error}
    end
  end

  defp tag_compensation(ctx, result) do
    case Context.compensation_outcome(ctx) do
      nil -> result
      outcome -> {:compensation_settled, result, outcome}
    end
  end

  defp settle_attempt(result, task_id, task_version, fn_spec, args, state, marker) do
    case result do
      {:compensation_settled, {:done, value}, outcome} ->
        Attempts.clear(state.attempts, task_id)
        put_outcome(state, if(outcome == "completed", do: :completed, else: :failed))
        close_if_committed({:ok, value}, marker, state)
        {:ok, {:compensation_settled, outcome, value}}

      {:compensation_settled, {:error, exception}, outcome} ->
        Attempts.clear(state.attempts, task_id)
        put_outcome(state, if(outcome == "completed", do: :completed, else: :failed))
        close_if_committed({:ok, nil}, marker, state)
        {:error, exception}

      {:done, {:error, %PayloadTooLargeError{} = error}} ->
        Attempts.clear(state.attempts, task_id)

        result = reject_payload_too_large(state, task_id, task_version, error)
        note_settlement(state, result, :failed)
        close_if_committed(result, marker, state)

      {:done, value} ->
        Attempts.clear(state.attempts, task_id)

        result = fulfill_resolve(state, task_id, task_version, value)
        note_settlement(state, result, :completed)
        close_if_committed(result, marker, state)

      {:suspended, child_ids} ->
        handle_suspend(task_id, task_version, child_ids, fn_spec, args, state, marker)

      {:already_suspended, _error} ->
        record_suspension(state, task_id, task_version)
        put_outcome(state, :suspended)
        close_inflight(marker, state)

      {:transient, e} ->
        log_request_failure(
          :error,
          "worker: transient failure, releasing task_id=#{task_id} reason=#{inspect(e.reason)}",
          e.reason
        )

        release_task(state, task_id, task_version)

      {:abandoned, e} ->
        abandon(task_id, e, state)

      {:canceled, _e} ->
        stop_heartbeat(Map.get(state, :heartbeat_pid))
        Attempts.clear(state.attempts, task_id)
        put_outcome(state, :abandoned)
        :ok

      {:diverged, e} ->
        mark_replay_unmatched(state)

        Logger.error(
          "worker: nondeterminism, releasing task task_id=#{task_id} kind=#{e.kind} child_id=#{e.child_id} expected=#{e.expected} found=#{e.found}"
        )

        release_task(state, task_id, task_version)

      {:error, exception} ->
        fail_attempt(task_id, task_version, exception, fn_spec, state, marker)
    end
  end

  defp fail_attempt(task_id, task_version, exception, fn_spec, state, marker \\ nil) do
    cond do
      protection_error(exception) != nil ->
        park_protection(task_id, protection_error(exception), state)

      Client.unrecognized_reply?(request_reason(exception)) ->
        park_unrecognized(task_id, exception, state)

      true ->
        do_fail_attempt(task_id, task_version, exception, fn_spec, state, marker)
    end
  end

  defp request_reason(%RequestError{reason: reason}), do: reason
  defp request_reason(_exception), do: nil

  defp payload_too_large_error(%PayloadTooLargeError{} = error), do: error

  defp payload_too_large_error(%RequestError{reason: %PayloadTooLargeError{} = error}),
    do: error

  defp payload_too_large_error(_exception), do: nil

  defp park_unrecognized(task_id, exception, state) do
    Attempts.clear(state.attempts, task_id)
    put_outcome(state, :abandoned)

    Logger.error(
      "worker: unrecognized engine reply, leaving task for reconciliation task_id=#{task_id} error=#{Exception.message(exception)}"
    )

    :ok
  end

  defp do_fail_attempt(
         task_id,
         task_version,
         %DurableNats.CompensationActionUnknownError{} = exception,
         {_fn_ref, _idempotent, _retry},
         state,
         marker
       ) do
    Attempts.clear(state.attempts, task_id)
    result = fulfill_reject_exception(state, task_id, task_version, exception)
    note_settlement(state, result, :failed)
    close_if_committed(result, marker, state)
  end

  defp do_fail_attempt(task_id, task_version, exception, {_, _, retry}, state, marker) do
    case payload_too_large_error(exception) do
      %PayloadTooLargeError{} = error ->
        Attempts.clear(state.attempts, task_id)

        Logger.error(
          "worker: payload too large, rejecting task_id=#{task_id} error=#{Exception.message(error)}"
        )

        result = reject_payload_too_large(state, task_id, task_version, error)
        note_settlement(state, result, :failed)
        close_if_committed(result, marker, state)

      nil ->
        retry_application_failure(
          task_id,
          task_version,
          exception,
          retry,
          state,
          marker
        )
    end
  end

  defp retry_application_failure(task_id, task_version, exception, retry, state, marker) do
    {failures, retry_scope} = charge_application_failure(state, task_id)

    case RetryPolicy.next_delay_ms(retry, failures) do
      nil ->
        Logger.error(
          "worker: attempt #{failures} failed, rejecting task_id=#{task_id} error=#{safe_exception_label(exception, state)}"
        )

        Attempts.clear(state.attempts, task_id)

        result = fulfill_reject_exception(state, task_id, task_version, exception)
        note_settlement(state, result, :failed)
        close_if_committed(result, marker, state)

      delay ->
        close_inflight(marker, state)

        case retry_scope do
          :run_wide ->
            Logger.warning(
              "worker: attempt #{failures} failed, committing retry in #{delay}ms task_id=#{task_id} error=#{safe_exception_label(exception, state)}"
            )

            decision = RetryAccounting.decision(retry, exception, delay)
            release_retry_decision(state, task_id, task_version, decision)

          :worker_local ->
            Logger.warning(
              "worker: attempt #{failures} failed, releasing in #{delay}ms task_id=#{task_id} error=#{safe_exception_label(exception, state)}"
            )

            Process.sleep(delay)
            release_task(state, task_id, task_version)
        end
    end
  end

  defp charge_application_failure(state, task_id) do
    case Map.get(state, :retry_scope, :worker_local) do
      :run_wide ->
        failures = Map.get(state, :retry_attempt, 0) + 1
        Attempts.put(state.attempts, task_id, failures)
        {failures, :run_wide}

      :worker_local ->
        {Attempts.record_failure(state.attempts, task_id), :worker_local}
    end
  end

  defp release_retry_decision(state, task_id, task_version, decision) do
    case release_task(state, task_id, task_version, decision) do
      :ok ->
        :ok

      {:error, %RetryPolicyMismatchError{} = error} ->
        reject_retry_policy_mismatch(state, task_id, task_version, error)
    end
  end

  defp verify_retry_policy(state, task_id, task_version, retry) do
    case Map.get(state, :retry_scope, :worker_local) do
      :run_wide ->
        case Map.get(state, :retry_policy_id) do
          retained when is_binary(retained) ->
            provided = RetryPolicy.policy_id(retry)

            if retained == provided do
              :ok
            else
              {:error,
               RetryPolicyMismatchError.new(
                 task_id,
                 task_version,
                 retained,
                 provided,
                 :retained_policy_mismatch
               )}
            end

          _ ->
            :ok
        end

      :worker_local ->
        :ok
    end
  end

  defp reject_retry_policy_mismatch(state, task_id, task_version, error) do
    Attempts.clear(state.attempts, task_id)

    log_error =
      if protected?(state), do: safe_exception_label(error, state), else: Exception.message(error)

    Logger.error("worker: #{log_error}, rejecting task task_id=#{task_id}")

    value =
      if protected?(state) do
        encode_failure_value(state, task_id, error, "retry_policy_mismatch")
      else
        RetryPolicyMismatchError.to_value(error)
      end

    result =
      fulfill_value(
        state,
        task_id,
        task_version,
        "rejected",
        value
      )

    note_settlement(state, result, :failed)
    result
  end

  defp open_inflight(_task_id, true, _state), do: {:ok, nil}

  defp open_inflight(task_id, false, state) do
    case Journal.probe_markers(state.client, task_id) do
      {:ok, next, last} ->
        cond do
          last != nil and not DurableNats.Wire.settled?(last) ->
            {:ok, {:interrupted, last.id}}

          true ->
            create_marker(state, "#{task_id}/inflight/#{next}")
        end

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp observe_marker_parent(state, reason) do
    case reason do
      %DurableNats.ParentCanceledError{} = error ->
        Observer.observe_parent(Map.get(state, :cancellation), error.parent_id)

      _ ->
        :ok
    end

    reason
  end

  defp create_marker(state, marker_id) do
    case Client.create_promise(state.client, marker_id,
           tags: %{"workflow:marker" => "inflight"},
           timeout_ms: :infinity
         ) do
      {:ok, _} -> {:ok, marker_id}
      {:error, reason} -> {:error, observe_marker_parent(state, reason)}
    end
  end

  defp close_if_committed({:ok, _}, marker, state), do: close_inflight(marker, state)
  defp close_if_committed({:error, _}, _marker, _state), do: :ok

  defp close_inflight(nil, _state), do: :ok

  defp close_inflight(marker_id, state) do
    case Client.resolve_promise(state.client, marker_id) do
      {:ok, _} ->
        :ok

      {:error, reason} ->
        log_request_failure(
          :warning,
          "worker: inflight marker not resolved id=#{marker_id} reason=#{inspect(reason)}",
          reason
        )
    end
  end

  defp release_task(state, task_id, task_version, retry_decision \\ nil) do
    data =
      %{
        "id" => task_id,
        "version" => task_version
      }
      |> put_retry_decision(retry_decision)

    case Client.raw_request(state.client, "task.release", data) do
      {:ok, _} ->
        put_outcome_unless_lost(state, :released)
        :ok

      {:error, reason} ->
        case RetryPolicyMismatchError.from_reason(task_id, task_version, reason) do
          %RetryPolicyMismatchError{} = error ->
            {:error, error}

          nil ->
            if Client.lease_lost?(reason) do
              ownership_lost(state, task_id, task_version, reason)
            else
              log_request_failure(
                :warning,
                "worker: task.release failed task_id=#{task_id} reason=#{inspect(reason)}",
                reason
              )
            end

            put_outcome_unless_lost(state, :released)
            :ok
        end
    end
  end

  defp put_retry_decision(data, nil), do: data
  defp put_retry_decision(data, decision), do: Map.put(data, "retry", decision)

  defp note_settlement(state, {:ok, :payload_too_large_rejected}, _success_outcome) do
    put_outcome(state, :failed)
  end

  defp note_settlement(state, {:ok, _}, success_outcome) do
    put_outcome(state, success_outcome)
  end

  defp note_settlement(state, {:error, reason}, _success_outcome) do
    if Client.unrecognized_reply?(reason) do
      put_outcome_unless_lost(state, :abandoned)
    else
      put_outcome_unless_lost(state, :failed)
    end
  end

  defp fulfill_interrupted(state, task_id, task_version) do
    value =
      if protected?(state) do
        encode_failure_value(
          state,
          task_id,
          %{"name" => "Interrupted", "message" => "interrupted"},
          "interrupted"
        )
      else
        Map.put(Codec.encode("interrupted"), :headers, %{"workflow:error" => "interrupted"})
      end

    fulfill_value(state, task_id, task_version, "rejected", value)
  end

  defp handle_suspend(task_id, task_version, child_ids, fn_spec, args, state, marker) do
    child_ids = List.wrap(child_ids)

    suspend_data = %{
      "id" => task_id,
      "version" => task_version,
      "actions" =>
        Enum.map(child_ids, fn child_id ->
          %{
            "kind" => "promise.register_callback",
            "data" => %{"awaiter" => task_id, "awaited" => child_id}
          }
        end)
    }

    started_at =
      if event_state(state) != nil, do: System.monotonic_time(:millisecond), else: nil

    case Client.raw_request(state.client, "task.suspend", suspend_data) do
      {:ok, %{head: %{status: 300}} = resp} ->
        if started_at do
          OperationalEvents.emit(
            event_state(state),
            OperationalEvents.wait_latency(elapsed_ms(started_at), :immediate)
          )
        end

        close_inflight(marker, state)
        refreshed_preload = resp.data[:preload] || []
        do_run_loop(task_id, task_version, fn_spec, args, refreshed_preload, state)

      {:ok, _} ->
        record_suspension(state, task_id, task_version)
        put_outcome(state, :suspended)
        close_inflight(marker, state)

      {:error, reason} ->
        suspend_failed(task_id, task_version, child_ids, reason, fn_spec, state, marker)
    end
  end

  defp record_suspension(state, task_id, version) do
    if events = event_state(state) do
      OperationalEvents.record_suspension(
        events.suspensions,
        task_id,
        version,
        System.monotonic_time(:millisecond)
      )
    end

    :ok
  end

  defp suspend_failed(task_id, task_version, child_ids, reason, fn_spec, state, marker) do
    child_id = List.first(List.wrap(child_ids))

    cond do
      Client.infrastructure_error?(reason) ->
        log_request_failure(
          :error,
          "worker: task.suspend failed, releasing task_id=#{task_id} reason=#{inspect(reason)}",
          reason
        )

        release_task(state, task_id, task_version)

      Client.lease_lost?(reason) ->
        Observer.discover(Map.get(state, :cancellation))
        abandon(task_id, %LeaseLostError{child_id: child_id, reason: reason}, state)

      true ->
        exception = %RequestError{child_id: child_id, reason: reason}
        fail_attempt(task_id, task_version, exception, fn_spec, state, marker)
    end
  end

  defp abandon(task_id, exception, state) do
    stop_heartbeat(Map.get(state, :heartbeat_pid))
    Attempts.clear(state.attempts, task_id)
    note_ownership_lost(state)

    Logger.warning(
      "worker: task owned by another worker, abandoning task_id=#{task_id} reason=#{Exception.message(exception)}"
    )
  end

  defp codec_opts(state, promise_id, field, extra \\ []) do
    Codec.context_opts(
      state.client,
      Keyword.merge([promise_id: promise_id, field: field], extra)
    )
  end

  defp encode_value(state, promise_id, field, value, extra) do
    Codec.encode(value, codec_opts(state, promise_id, field, extra))
  end

  defp encode_failure_value(state, promise_id, failure, error_kind \\ "application") do
    Codec.encode_failure(
      failure,
      codec_opts(state, promise_id, :value,
        outcome: "rejected",
        error_kind: error_kind
      )
    )
  end

  defp protected?(state), do: not is_nil(state.client.payload_protection)

  defp encode_application_value(state, promise_id, value) do
    {:ok, encode_value(state, promise_id, :value, value, outcome: "resolved")}
  rescue
    exception -> {:error, exception}
  end

  defp protection_error(%DurableNats.KeyNotFound{} = error), do: error
  defp protection_error(%DurableNats.AuthenticationFailed{} = error), do: error
  defp protection_error(%DurableNats.UnsupportedEnvelope{} = error), do: error
  defp protection_error(%DurableNats.RequestError{reason: reason}), do: protection_error(reason)
  defp protection_error(_exception), do: nil

  defp safe_exception_label(exception, state) do
    if protected?(state) do
      case exception do
        %{__struct__: module} -> module |> Module.split() |> Enum.join(".")
        _ -> "error"
      end
    else
      inspect(exception)
    end
  end

  defp park_protection(task_id, exception, state) do
    Attempts.clear(state.attempts, task_id)
    put_outcome(state, :abandoned)

    if worker_pid = Map.get(state, :worker_pid) do
      send(worker_pid, {:protection_parked, task_id})
    end

    Logger.error(
      "worker: protected payload unusable, leaving task for reconciliation " <>
        "task_id=#{task_id} type=#{safe_exception_label(exception, state)}"
    )

    :ok
  end

  defp fulfill_resolve(state, task_id, task_version, value) do
    if protected?(state) do
      case encode_application_value(state, task_id, value) do
        {:ok, encoded} -> fulfill_value(state, task_id, task_version, "resolved", encoded)
        {:error, exception} -> park_protection(task_id, exception, state)
      end
    else
      fulfill_value(state, task_id, task_version, "resolved", Codec.encode(value))
    end
  end

  defp fulfill_value(
         state,
         task_id,
         task_version,
         state_name,
         value,
         allow_payload_fallback \\ true
       ) do
    data = %{
      "id" => task_id,
      "version" => task_version,
      "action" => %{
        "kind" => "promise.settle",
        "data" => %{"id" => task_id, "state" => state_name, "value" => value}
      }
    }

    case Client.raw_request(state.client, "task.fulfill", data) do
      {:ok, _} = result ->
        Logger.info("worker: #{state_name} task_id=#{task_id}")
        result

      {:error, %PayloadTooLargeError{} = error} when allow_payload_fallback ->
        Logger.error(
          "worker: #{state_name} value too large task_id=#{task_id} operation=#{error.operation} size=#{inspect(error.size)} limit=#{inspect(error.limit)} kind=#{error.kind}"
        )

        reject_payload_too_large(state, task_id, task_version, error)

      {:error, reason} ->
        mapped =
          case Compensation.Error.from_reason(reason, data, "task.fulfill") do
            %DurableNats.CompensationOpenError{} = error -> error
            _ -> reason
          end

        cond do
          mapped != reason ->
            log_request_failure(
              :warning,
              "worker: task.fulfill refused task_id=#{task_id} reason=#{inspect(mapped)}",
              mapped
            )

          Client.lease_lost?(reason) ->
            Observer.discover(Map.get(state, :cancellation))
            ownership_lost(state, task_id, task_version, reason)

          true ->
            log_request_failure(
              :error,
              "worker: task.fulfill failed task_id=#{task_id} reason=#{inspect(reason)}",
              reason
            )
        end

        {:error, mapped}
    end
  end

  defp reject_payload_too_large(state, task_id, task_version, %PayloadTooLargeError{} = error) do
    value =
      if protected?(state) do
        encode_failure_value(state, task_id, error, "payload_too_large")
      else
        PayloadLimit.failure_value(error)
      end

    case fulfill_value(state, task_id, task_version, "rejected", value, false) do
      {:ok, _} -> {:ok, :payload_too_large_rejected}
      {:error, _reason} = error -> error
    end
  end

  defp fulfill_reject(state, task_id, task_version, reason) do
    value =
      if protected?(state) do
        encode_failure_value(state, task_id, reason)
      else
        Codec.encode(reason)
      end

    fulfill_value(state, task_id, task_version, "rejected", value)
  end

  defp fulfill_reject_exception(state, task_id, task_version, exception) do
    case exception do
      %DurableNats.CompensationActionUnknownError{} ->
        value = encode_unknown_compensation_value(state, task_id, exception)
        fulfill_value(state, task_id, task_version, "rejected", value)

      _ ->
        fulfill_known_exception(state, task_id, task_version, exception)
    end
  end

  defp fulfill_known_exception(state, task_id, task_version, exception) do
    if protected?(state) do
      value = encode_failure_value(state, task_id, exception)
      fulfill_value(state, task_id, task_version, "rejected", value)
    else
      fulfill_value(
        state,
        task_id,
        task_version,
        "rejected",
        Codec.encode(Exception.message(exception))
      )
    end
  end

  defp encode_unknown_compensation_value(state, task_id, exception) do
    :ok = Compensation.validate_unknown_evidence!(exception.evidence)

    if protected?(state) do
      detail =
        case exception.evidence do
          nil -> %{"compensationOutcome" => "unknown"}
          evidence -> %{"compensationOutcome" => "unknown", "evidence" => evidence}
        end

      encode_failure_value(
        state,
        task_id,
        %{
          "name" => "CompensationActionUnknownError",
          "message" => Exception.message(exception),
          "detail" => detail
        },
        "application"
      )
    else
      value =
        Codec.encode(%{
          "message" => Exception.message(exception),
          "evidence" => exception.evidence
        })

      headers =
        if is_binary(exception.evidence) do
          %{
            "workflow:compensation-outcome" => "unknown",
            "workflow:compensation-evidence" => exception.evidence
          }
        else
          %{"workflow:compensation-outcome" => "unknown"}
        end

      Map.put(value, :headers, headers)
    end
  end

  defp compensation_idempotent(tags, default) when is_map(tags) do
    case Map.get(tags, "workflow:compensation-idempotent") do
      "true" -> true
      "false" -> false
      _ -> default
    end
  end

  defp compensation_idempotent(_tags, default), do: default

  defp compensation_retry_policy(tags) when is_map(tags) do
    case Map.get(tags, "workflow:compensation-retry") do
      nil ->
        nil

      json ->
        RetryPolicy.from_json(json)
    end
  rescue
    _exception -> nil
  end

  defp compensation_retry_policy(_tags), do: nil

  defp ownership_lost(state, task_id, task_version, reason) do
    stop_heartbeat(Map.get(state, :heartbeat_pid))
    Attempts.clear(state.attempts, task_id)
    note_ownership_lost(state)

    Logger.warning(
      "worker: task owned by another worker, abandoning task_id=#{task_id} version=#{task_version} reason=#{inspect(reason)}"
    )

    :ok
  end

  defp note_ownership_lost(state) do
    put_outcome(state, :lost_ownership)

    if events = event_state(state) do
      if run_flags = Map.get(state, :run_flags) do
        if OperationalEvents.claim_ownership_loss(run_flags) do
          OperationalEvents.emit_event(
            events,
            OperationalEvents.ownership_lost(:lease_conflict)
          )
        end
      end
    end

    :ok
  end

  defp note_heartbeat_ownership_lost(nil, _run_flags), do: :ok
  defp note_heartbeat_ownership_lost(_events, nil), do: :ok

  defp note_heartbeat_ownership_lost(events, run_flags) do
    if OperationalEvents.claim_ownership_loss(run_flags) do
      OperationalEvents.emit_event(events, OperationalEvents.ownership_lost(:lease_conflict))
    end

    :ok
  end

  defp start_heartbeat(state, task_id, task_version) do
    interval = max(1_000, div(state.ttl, 2))

    {:ok, pid} =
      Task.Supervisor.start_child(state.supervisor, fn ->
        heartbeat_loop(state, state.worker_pid, task_id, task_version, interval)
      end)

    pid
  end

  defp heartbeat_loop(state, worker_pid, task_id, task_version, interval) do
    worker_monitor = Process.monitor(worker_pid)
    heartbeat_wait(state, worker_pid, worker_monitor, task_id, task_version, interval)
  end

  defp heartbeat_wait(
         state,
         worker_pid,
         worker_monitor,
         task_id,
         task_version,
         interval
       ) do
    receive do
      {:DOWN, ^worker_monitor, :process, ^worker_pid, _reason} ->
        :ok
    after
      interval ->
        send_heartbeat(state, worker_pid, task_id, task_version)

        heartbeat_wait(
          state,
          worker_pid,
          worker_monitor,
          task_id,
          task_version,
          interval
        )
    end
  end

  defp send_heartbeat(state, worker_pid, task_id, task_version) do
    data = %{
      "pid" => state.pid,
      "tasks" => [%{"id" => task_id, "version" => task_version}]
    }

    result =
      try do
        Client.raw_request(state.client, "task.heartbeat", data)
      rescue
        exception -> {:local_exception, Exception.message(exception)}
      catch
        kind, reason -> {:local_crash, kind, reason}
      end

    case result do
      {:ok, response} ->
        response
        |> response_data()
        |> Cancellation.notices()
        |> Enum.each(&Observer.observe_notice(Map.get(state, :cancellation), &1))

        Logger.debug("worker: heartbeat sent task_id=#{task_id}")

      {:local_exception, message} ->
        # A crash is a defect in this process, not a transport outage, so it
        # must remain visible and must not enter outage accounting.
        Logger.warning("worker: heartbeat crashed task_id=#{task_id} reason=#{message}")

      {:local_crash, kind, reason} ->
        Logger.warning(
          "worker: heartbeat crashed task_id=#{task_id} reason=#{inspect({kind, reason})}"
        )

      {:error, reason} ->
        if heartbeat_lease_lost?(reason) do
          note_heartbeat_ownership_lost(event_state(state), Map.get(state, :run_flags))
        end

        # A failure while the worker is alive can cost the lease, so it stays
        # visible. After the worker is gone the heartbeat is only winding down.
        if Process.alive?(worker_pid) do
          log_request_failure(
            :warning,
            "worker: heartbeat failed task_id=#{task_id} reason=#{inspect(reason)}",
            reason
          )
        else
          Logger.debug("worker: heartbeat stopped task_id=#{task_id} reason=#{inspect(reason)}")
        end
    end
  end

  defp response_data(response) when is_map(response) do
    Map.get(response, :data) || Map.get(response, "data")
  end

  defp response_data(_response), do: nil

  defp heartbeat_lease_lost?({409, "task.heartbeat", _data}), do: true
  defp heartbeat_lease_lost?(_reason), do: false

  defp stop_heartbeat(pid) when is_pid(pid) do
    monitor = Process.monitor(pid)
    Process.exit(pid, :kill)

    receive do
      {:DOWN, ^monitor, :process, ^pid, _reason} -> :ok
    end

    Process.demonitor(monitor, [:flush])
  end

  defp stop_heartbeat(_pid), do: :ok

  defp readiness_value(state) do
    cond do
      state.closed_reason != nil ->
        %{state: :closed, reason: state.closed_reason}

      state.stopping_from != nil ->
        %{state: :draining, active: map_size(state.monitors)}

      state.delivery == :down ->
        %{state: :degraded, transport: :delivery}

      state.request == :down ->
        %{state: :degraded, transport: :request}

      state.request == :unknown ->
        %{state: :startup}

      true ->
        %{state: :healthy}
    end
  end

  defp transition(old_state, new_state) do
    old_readiness = readiness_value(old_state)
    new_readiness = readiness_value(new_state)

    if old_readiness != new_readiness do
      case new_readiness do
        %{state: :healthy} ->
          if match?(%{state: :degraded}, old_readiness) do
            Logger.info("worker: readiness=healthy")
          end

        %{state: :degraded, transport: :request} ->
          reason =
            Client.request_failure_reason(Map.get(new_state, :request_failure_reason)) ||
              "other"

          Logger.warning("worker: readiness=degraded transport=request reason=#{reason}")

        %{state: :degraded, transport: transport} ->
          Logger.warning("worker: readiness=degraded transport=#{transport}")

        %{state: :closed, reason: reason} ->
          Logger.warning("worker: readiness=closed reason=#{reason}")

        _ ->
          :ok
      end
    end

    new_state
  end

  defp record_request_result(%{closed_reason: reason} = state, _status, _reason)
       when not is_nil(reason),
       do: state

  defp record_request_result(state, status, reason) do
    previous_request = state.request
    request = if status == :ok, do: :up, else: :down

    failure_reason =
      if request == :down do
        Client.request_failure_reason(reason) || "other"
      end

    state =
      transition(state, %{state | request: request, request_failure_reason: failure_reason})

    state =
      if request == :down do
        %{state | request_failure_count: state.request_failure_count + 1}
      else
        %{state | request_failure_count: 0}
      end

    if previous_request == :down and request == :up and state.delivery == :down do
      Logger.info("worker: request transport restored")
    end

    ensure_probe_timer(state)
  end

  defp ensure_probe_timer(state) do
    cond do
      state.probe_timer != nil ->
        state

      state.closed_reason != nil ->
        state

      state.stopping_from != nil ->
        state

      state.request == :unknown ->
        state

      true ->
        timer =
          Process.send_after(
            self(),
            :run_request_probe,
            probe_delay_ms(state.probe_interval_ms)
          )

        %{state | probe_timer: timer}
    end
  end

  defp probe_delay_ms(interval) do
    jitter_between(interval, interval * 2)
  end

  defp jitter_between(minimum, maximum) when minimum >= maximum, do: minimum

  defp jitter_between(minimum, maximum) do
    minimum + :rand.uniform(maximum - minimum + 1) - 1
  end

  defp start_probe(state) do
    parent = self()
    client = state.client

    child =
      fn ->
        result =
          try do
            Client.raw_request(%{client | request_observer: nil}, "promise.get", %{
              "id" => @readiness_probe_id
            })
          rescue
            exception -> {:error, exception}
          catch
            kind, reason -> {:error, {kind, reason}}
          end

        status = if Client.request_transport_ok?(result), do: :ok, else: :error
        reason = Client.request_failure_reason(result)
        send(parent, {:request_probe_result, status, reason})
      end

    result =
      try do
        Task.Supervisor.start_child(state.supervisor, child)
      catch
        _kind, _reason -> {:error, :task_supervisor_unavailable}
      end

    case result do
      {:ok, pid} ->
        %{state | probe_pid: pid, probe_monitor: Process.monitor(pid)}

      {:error, _reason} ->
        record_request_result(state, :error, nil)
    end
  end

  defp clear_probe_monitor(state) do
    if state.probe_monitor do
      Process.demonitor(state.probe_monitor, [:flush])
    end

    %{state | probe_pid: nil, probe_monitor: nil}
  end

  defp cancel_probe(state) do
    if state.probe_timer do
      Process.cancel_timer(state.probe_timer)
    end

    %{state | probe_timer: nil}
  end

  defp handle_probe_down(state) do
    state =
      state
      |> Map.put(:probe_pid, nil)
      |> Map.put(:probe_monitor, nil)
      |> record_request_result(:error, nil)

    ensure_probe_timer(state)
  end

  defp handle_connection_down(state, _reason) do
    state = %{state | connection_monitor: nil, connection_pid: nil}

    cond do
      state.stopping_from != nil ->
        state

      state.closed_reason != nil ->
        state

      state.client.nats_ownership == :external ->
        enter_closed(state, :connection_closed)

      true ->
        old_state = state
        state = transition(old_state, %{state | delivery: :down})
        schedule_resubscribe(state, 0)
    end
  end

  defp handle_lazy_nats_down(state) do
    state = %{state | lazy_nats_monitor: nil}

    if state.stopping_from != nil or state.closed_reason != nil do
      state
    else
      enter_closed(state, :connection_closed)
    end
  end

  defp enter_closed(state, reason) do
    if state.closed_reason != nil do
      state
    else
      state =
        state
        |> Map.put(:closed_reason, reason)
        |> Map.put(:delivery, :down)
        |> cancel_probe()
        |> cancel_resubscribe()

      _ = safe_unsubscribe(state)
      Logger.warning("worker: readiness=closed reason=#{reason}")
      state
    end
  end

  defp schedule_resubscribe(state, delay) do
    state = cancel_resubscribe(state)

    cond do
      state.stopping_from != nil ->
        state

      state.closed_reason != nil ->
        state

      state.delivery == :up ->
        state

      true ->
        timer = Process.send_after(self(), :resubscribe, delay)
        %{state | resubscribe_timer: timer}
    end
  end

  defp cancel_resubscribe(state) do
    if state.resubscribe_timer do
      Process.cancel_timer(state.resubscribe_timer)
    end

    %{state | resubscribe_timer: nil}
  end

  defp resubscribe(state) do
    cond do
      state.stopping_from != nil or state.closed_reason != nil or state.delivery == :up ->
        state

      true ->
        case safe_subscribe(state) do
          {:ok, subscriptions} ->
            old_state = state
            subscription_id = Map.get(subscriptions, :legacy) || first_subscription(subscriptions)

            state =
              state
              |> Map.put(:subscription_id, subscription_id)
              |> Map.put(:subscriptions, subscriptions)
              |> Map.put(:delivery, :up)
              |> Map.put(:resubscribe_attempt, 0)
              |> refresh_connection_monitor()

            state = transition(old_state, state)
            Logger.info("worker: delivery subscription restored")
            state = announce(state)

            if state.delivery == :down do
              schedule_resubscribe(state, 0)
            else
              state
            end

          {:error, _reason} ->
            attempt = state.resubscribe_attempt + 1

            state
            |> Map.put(:resubscribe_attempt, attempt)
            |> schedule_resubscribe(resubscribe_delay_ms(attempt))
        end
    end
  end

  defp resubscribe_delay_ms(attempt) do
    base =
      min(
        @resubscribe_max_ms,
        @resubscribe_base_ms * Integer.pow(2, min(attempt - 1, 4))
      )

    jitter_cap = @resubscribe_base_ms * Integer.pow(2, 4)
    jitter_between(base, min(base * 2, jitter_cap))
  end

  defp log_request_failure(level, message, reason) do
    unless Client.infrastructure_error?(reason) do
      Logger.log(level, message)
    end
  end

  defp safe_subscribe(state) do
    try do
      case subscribe_all(state.client.lazy_nats, state.subscription_specs) do
        {:ok, subscriptions} -> {:ok, subscriptions}
        {:error, reason, _subscriptions} -> {:error, reason}
      end
    catch
      :exit, reason -> {:error, {:connection_closed, reason}}
    end
  end

  defp safe_unsubscribe(state) do
    subscriptions =
      case Map.get(state, :subscriptions) do
        subscriptions when is_map(subscriptions) and map_size(subscriptions) > 0 ->
          Map.values(subscriptions)

        _ ->
          [state.subscription_id]
      end

    Enum.each(subscriptions, fn subscription_id ->
      try do
        LazyNats.unsubscribe(state.client.lazy_nats, subscription_id)
      catch
        :exit, _reason -> :ok
      end
    end)
  end

  defp get_fn_name(promise) do
    tags = promise.tags || %{}
    tags["workflow:fn"] || promise.id
  end

  defp get_fn_version(promise) do
    tags = promise.tags || %{}
    tags["workflow:fn-version"]
  end

  defp get_nats_url(client) do
    :sys.get_state(client.lazy_nats).nats_url
  rescue
    _ -> "unknown"
  end

  defp new_pid do
    :crypto.strong_rand_bytes(16) |> Base.encode16(case: :lower)
  end
end
