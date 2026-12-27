defmodule DurableNats.Local.UnsupportedOperationError do
  @moduledoc "An operation that the in-process backend does not implement."

  defexception [:operation, :capability]

  @type t :: %__MODULE__{operation: String.t(), capability: atom()}

  @impl true
  def message(%{operation: operation, capability: capability}) do
    "local backend does not support #{operation}; capability #{inspect(capability)} is false"
  end
end

defmodule DurableNats.Local.CapacityError do
  @moduledoc "A configured local backend resource bound was reached."

  defexception [:resource, :limit]

  @type t :: %__MODULE__{resource: atom(), limit: pos_integer()}

  @impl true
  def message(%{resource: resource, limit: limit}) do
    "local backend #{resource} bound of #{limit} reached"
  end
end

defmodule DurableNats.Local.RunLimitError do
  @moduledoc "A local run stopped at its configured execution bound."

  defexception [:limit]

  @type t :: %__MODULE__{limit: pos_integer()}

  @impl true
  def message(%{limit: limit}) do
    "local backend run did not become idle within #{limit} task executions"
  end
end

defmodule DurableNats.Local do
  @moduledoc """
  Bounded in-process backend for local workflow tests.

  The backend stores promises, tasks, callbacks, and an operation log in an
  agent. It is not a network client and does not start a worker subscription.
  Use `client/2` with the ordinary client and replay APIs, then drive task
  execution with `run_until_idle/3` or `run_once/3`.

  The clock is explicit. `advance/2` moves it forward, settles due promises,
  and expires acquired task leases. Timers are durable promise records, so a
  replacement local runner observes the same timer state.

  Unsupported operations return a typed
  `DurableNats.Local.UnsupportedOperationError`. `capabilities/0` reports the
  corresponding operation flags and feature flags. The signal inbox is not
  implemented, so `signal.*` operations report `capability: :signal_inbox`.
  No unsupported operation succeeds with an empty response.
  """

  alias DurableNats.{
    Attempts,
    Client,
    Compensation,
    Local,
    PayloadTooLargeError,
    Registry,
    StopExit,
    Wire,
    Worker
  }

  @max_timestamp_ms 253_402_300_799_999
  @default_payload_limit 1_048_320
  @default_max_promises 10_000
  @default_max_tasks 10_000
  @default_max_callbacks 1_000
  @default_max_operation_log 1_000
  @default_max_runs 1_000
  @journal_limit 32
  @journal_reply_bytes 128 * 1024

  @operation_capabilities %{
    "object.get" => :object_state,
    "object.commit" => :object_state,
    "object.turn" => :object_turn,
    "object.turn.commit" => :object_turn,
    "object.invoke" => :object_invoke,
    "promise.get" => :promise_get,
    "promise.search" => :promise_search,
    "promise.create" => :promise_create,
    "promise.settle" => :promise_settle,
    "promise.register_callback" => :promise_register_callback,
    "promise.register_listener" => :push_delivery,
    "task.get" => :task_get,
    "task.create" => :task_create,
    "task.acquire" => :task_acquire,
    "task.release" => :task_release,
    "task.suspend" => :task_suspend,
    "task.fulfill" => :task_fulfill,
    "task.heartbeat" => :task_heartbeat,
    "task.fence" => :task_fence,
    "task.halt" => :task_halt,
    "task.continue" => :task_continue,
    "task.search" => :task_search,
    "schedule.create" => :schedules,
    "schedule.get" => :schedules,
    "schedule.delete" => :schedules,
    "schedule.search" => :schedules,
    "signal.send" => :signal_inbox,
    "signal.receive" => :signal_inbox,
    "signal.bind" => :signal_inbox,
    "signal.receipt" => :signal_inbox,
    "signal.close" => :signal_inbox,
    "engine.info" => :engine_discovery,
    "run.inspect" => :run_inspection,
    "compensation.begin" => :compensation,
    "compensation.action_report" => :compensation,
    "compensation.intervention_open" => :compensation,
    "compensation.resolve" => :compensation,
    "compensation.get" => :compensation,
    "cancel.request" => :cancellation,
    "worker.announce" => :worker_announce,
    "debug.start" => :debug_control,
    "debug.stop" => :debug_control,
    "debug.reset" => :debug_control,
    "debug.tick" => :debug_control,
    "debug.snap" => :debug_control
  }

  @feature_capabilities %{
    object_state: true,
    object_turn: true,
    object_turn_fifo: true,
    object_invoke: true,
    object_coordination: true,
    durable_timers: true,
    controllable_clock: true,
    payload_limit: true,
    external_waits: true,
    nested_workflows: true,
    replay_read_only: true,
    promise_get: true,
    promise_search: true,
    promise_create: true,
    promise_settle: true,
    promise_register_callback: true,
    push_delivery: false,
    task_get: true,
    task_create: true,
    task_acquire: true,
    task_release: true,
    task_suspend: true,
    task_fulfill: true,
    task_heartbeat: true,
    task_fence: true,
    task_halt: false,
    task_continue: false,
    task_search: false,
    schedules: false,
    signal_inbox: false,
    engine_discovery: false,
    compensation: true,
    cancellation: true,
    worker_announce: true,
    task_retry_accounting: false,
    run_inspection: true,
    debug_control: false,
    task_fence_action: false,
    task_fulfill_action: false,
    task_suspend_action: false,
    unknown_operation: false
  }

  @record_capabilities %{
    "object.state.v1" => true,
    "object.turn.v1" => true,
    "object.turn.fifo.v1" => true,
    "object.invoke.v1" => true,
    "object.coordination.v1" => true,
    "promise.settlement_sequence.v1" => true,
    "task.attempt.v1" => true,
    "task.retry_accounting.v1" => false,
    "signal.inbox.v1" => false,
    "run.compensation.v1" => true
  }

  @type t :: %__MODULE__{
          agent: pid(),
          payload_limit: pos_integer() | :infinity,
          max_promises: pos_integer(),
          max_tasks: pos_integer(),
          max_callbacks: pos_integer(),
          max_operation_log: pos_integer()
        }

  defstruct [
    :agent,
    :payload_limit,
    :max_promises,
    :max_tasks,
    :max_callbacks,
    :max_operation_log
  ]

  @doc "Start a local backend."
  @spec start_link(keyword()) :: {:ok, t()} | {:error, term()}
  def start_link(opts \\ []) do
    with {:ok, config} <- config(opts) do
      {now, config} = Map.pop!(config, :now)

      case Agent.start_link(fn -> initial_state(config, now) end) do
        {:ok, agent} -> {:ok, struct!(__MODULE__, Map.put(config, :agent, agent))}
        {:error, _reason} = error -> error
      end
    end
  end

  @doc "Start a local backend without linking it to the caller."
  @spec start(keyword()) :: {:ok, t()} | {:error, term()}
  def start(opts \\ []) do
    with {:ok, config} <- config(opts) do
      {now, config} = Map.pop!(config, :now)

      case Agent.start(fn -> initial_state(config, now) end) do
        {:ok, agent} -> {:ok, struct!(__MODULE__, Map.put(config, :agent, agent))}
        {:error, _reason} = error -> error
      end
    end
  end

  @doc """
  Stop the local backend.

  Stopping is idempotent. It returns `:ok` when the backend has already
  stopped, is stopping, or is stopped concurrently by its linked owner or
  another caller. Any other exit reason from the backend propagates.
  """
  @spec stop(t()) :: :ok
  def stop(%__MODULE__{agent: agent}), do: StopExit.guard(fn -> Agent.stop(agent) end)

  @doc "Return the operation and feature capability flags."
  @spec capabilities() :: %{optional(atom() | String.t()) => boolean()}
  def capabilities do
    operation_flags =
      Map.new(@operation_capabilities, fn {operation, capability} ->
        {operation, Map.get(@feature_capabilities, capability, false)}
      end)

    @feature_capabilities
    |> Map.merge(operation_flags)
    |> Map.merge(@record_capabilities)
  end

  @doc "Return whether an operation or feature is supported."
  @spec capability?(atom() | String.t()) :: boolean()
  def capability?(name), do: Map.get(capabilities(), name, false)

  @doc "Return the capability flag that governs an operation."
  @spec operation_capability(String.t()) :: atom()
  def operation_capability(operation),
    do: Map.get(@operation_capabilities, operation, :unknown_operation)

  @doc "Build an ordinary client whose transport is this local backend."
  @spec client(t(), keyword()) :: Client.t()
  def client(%__MODULE__{} = local, opts \\ []) do
    group = Keyword.get(opts, :group, "local")
    protection = Keyword.get(opts, :payload_protection)

    %Client{
      http_url: nil,
      lazy_nats: nil,
      group: group,
      origin: group,
      request_timeout_ms: Keyword.get(opts, :request_timeout_ms, 30_000),
      transport: fn
        kind, data
        when kind in [
               "object.get",
               "object.commit",
               "object.turn",
               "object.turn.commit",
               "object.invoke"
             ] ->
          request(local, kind, Map.put(data, :object_origin, group))

        kind, data ->
          request(local, kind, data)
      end,
      nats_ownership: :external,
      clock_ms: fn -> now(local) end,
      capabilities: capabilities(),
      payload_protection:
        if(is_nil(protection), do: nil, else: DurableNats.PayloadProtection.new(protection))
    }
  end

  @doc "Return the current controllable clock in Unix milliseconds."
  @spec now(t()) :: integer()
  def now(%__MODULE__{agent: agent}), do: Agent.get(agent, & &1.now)

  @doc "Return the configured payload limit in bytes, or `:infinity`."
  @spec payload_limit(t()) :: pos_integer() | :infinity
  def payload_limit(%__MODULE__{payload_limit: limit}), do: limit

  @doc "Return the current local snapshot size in bytes."
  @spec payload_size(t()) :: non_neg_integer()
  def payload_size(%__MODULE__{agent: agent}), do: Agent.get(agent, &encoded_size/1)

  @doc "Return retained promises, tasks, and clock state."
  @spec snapshot(t()) :: map()
  def snapshot(%__MODULE__{agent: agent}) do
    Agent.get(agent, fn state ->
      %{
        now: state.now,
        objects: state.objects,
        promises: state.promises,
        tasks: Map.new(state.tasks, fn {id, task} -> {id, public_task(task)} end),
        callbacks: state.callbacks,
        compensations: state.compensations,
        actor_messages: state.actor_messages
      }
    end)
  end

  @doc "Return the bounded provider operation log, oldest first."
  @spec operation_log(t()) :: [map()]
  def operation_log(%__MODULE__{agent: agent}) do
    Agent.get(agent, &Enum.reverse(&1.operations))
  end

  @doc "Clear the provider operation log."
  @spec clear_operation_log(t()) :: :ok
  def clear_operation_log(%__MODULE__{agent: agent}) do
    Agent.update(agent, &%{&1 | operations: []})
  end

  @doc "Send one provider operation through the local transport."
  @spec request(t(), String.t(), map()) :: {:ok, map()} | {:error, term()}
  def request(%__MODULE__{agent: agent} = local, kind, data)
      when is_binary(kind) and is_map(data) do
    Agent.get_and_update(agent, fn state ->
      case dispatch(state, kind, data) do
        {:ok, reply, updated} ->
          case enforce_payload(local, updated, kind) do
            :ok ->
              {{:ok, transport_reply(kind, reply)}, record_operation(updated, kind, :ok)}

            {:error, reason} ->
              {{:error, reason}, record_operation(state, kind, :error)}
          end

        {:error, reason, updated} ->
          {{:error, reason}, record_operation(updated, kind, :error)}
      end
    end)
  end

  @doc "Advance the controllable clock and return promises settled by time."
  @spec advance(t(), non_neg_integer()) :: {:ok, [String.t()]}
  def advance(%__MODULE__{agent: agent}, milliseconds) do
    unless is_integer(milliseconds) and milliseconds >= 0 do
      raise ArgumentError, "milliseconds must be a non-negative integer"
    end

    Agent.get_and_update(agent, fn state ->
      state = %{state | now: state.now + milliseconds}
      {state, expired_promises} = expire_promises(state)
      state = expire_leases(state)
      {{:ok, expired_promises}, DurableNats.Object.Local.expire(state)}
    end)
  end

  @doc "Run one pending task with a fresh local worker identity."
  @spec run_once(t(), map(), keyword()) :: {:ok, :idle | map()} | {:error, term()}
  def run_once(%__MODULE__{} = local, functions, opts \\ []) when is_map(functions) do
    case Registry.plan(functions) do
      {:ok, plan} ->
        local
        |> worker_state(functions, plan, opts)
        |> then(&run_next(local, &1))

      {:error, _reason} = error ->
        error
    end
  end

  @doc "Run pending local tasks until none can make progress."
  @spec run_until_idle(t(), map(), keyword()) :: {:ok, :idle} | {:error, term()}
  def run_until_idle(%__MODULE__{} = local, functions, opts \\ []) when is_map(functions) do
    case Registry.plan(functions) do
      {:ok, plan} ->
        state = worker_state(local, functions, plan, opts)
        limit = Keyword.get(opts, :max_runs, @default_max_runs)

        unless is_integer(limit) and limit > 0 do
          raise ArgumentError, "max_runs must be a positive integer"
        end

        do_run_until_idle(local, state, limit, 0)

      {:error, _reason} = error ->
        error
    end
  end

  defp do_run_until_idle(local, state, limit, count) do
    case run_next(local, state) do
      {:ok, :idle} ->
        {:ok, :idle}

      {:ok, _ran} when count + 1 >= limit ->
        {:error, %Local.RunLimitError{limit: limit}}

      {:ok, _ran} ->
        yield_event_loop()
        do_run_until_idle(local, state, limit, count + 1)

      {:error, _reason} = error ->
        error
    end
  end

  defp run_next(local, state) do
    case next_pending_task(local) do
      nil ->
        {:ok, :idle}

      {task_id, version} ->
        acquire_data =
          %{
            "id" => task_id,
            "version" => version,
            "pid" => Map.get(state, :pid, "local-runner"),
            "ttl" => 30_000
          }
          |> put_declaration(state.declaration)

        with {:ok, acquired} <- request(local, "task.acquire", acquire_data),
             task when not is_nil(task) <- acquired.data[:task],
             promise when not is_nil(promise) <- acquired.data[:promise] do
          preload = acquired.data[:preload] || []

          result =
            Worker.run_function(task.id, task.version, promise, preload, state)

          {:ok, %{task_id: task.id, task: task, result: result}}
        else
          nil -> {:error, {:malformed_local_reply, task_id}}
          {:error, _reason} = error -> error
        end
    end
  end

  defp next_pending_task(%__MODULE__{agent: agent}) do
    Agent.get(agent, fn state ->
      state.tasks
      |> Enum.filter(fn {_id, task} -> task.state == "pending" end)
      |> Enum.sort_by(fn {id, _task} -> id end)
      |> case do
        [] -> nil
        [{id, task} | _] -> {id, task.version}
      end
    end)
  end

  defp worker_state(local, functions, plan, opts) do
    group = Keyword.get(opts, :group, "local")

    %{
      pid: Keyword.get(opts, :pid, "local-#{System.unique_integer([:positive])}"),
      client:
        client(local,
          group: group,
          payload_protection: Keyword.get(opts, :payload_protection)
        ),
      functions: functions,
      declaration: plan.declaration,
      attempts: Attempts.new(),
      worker_address: Client.worker_address(group)
    }
  end

  defp put_declaration(data, []), do: data
  defp put_declaration(data, declaration), do: Map.put(data, "declaration", declaration)

  defp config(opts) do
    config =
      %{
        payload_limit: Keyword.get(opts, :payload_limit, @default_payload_limit),
        max_promises: Keyword.get(opts, :max_promises, @default_max_promises),
        max_tasks: Keyword.get(opts, :max_tasks, @default_max_tasks),
        max_callbacks: Keyword.get(opts, :max_callbacks, @default_max_callbacks),
        max_operation_log: Keyword.get(opts, :max_operation_log, @default_max_operation_log)
      }

    with :ok <- validate_limit(:payload_limit, config.payload_limit),
         :ok <- validate_bound(:max_promises, config.max_promises),
         :ok <- validate_bound(:max_tasks, config.max_tasks),
         :ok <- validate_bound(:max_callbacks, config.max_callbacks),
         :ok <- validate_bound(:max_operation_log, config.max_operation_log) do
      {:ok, Map.put(config, :now, Keyword.get(opts, :now_ms, System.system_time(:millisecond)))}
    end
  end

  defp validate_limit(:payload_limit, :infinity), do: :ok
  defp validate_limit(:payload_limit, value) when is_integer(value) and value > 0, do: :ok
  defp validate_limit(name, value), do: {:error, {:invalid_option, name, value}}

  defp validate_bound(_name, value) when is_integer(value) and value > 0, do: :ok
  defp validate_bound(name, value), do: {:error, {:invalid_option, name, value}}

  defp initial_state(config, now) do
    %{
      now: now,
      config: config,
      objects: %{},
      object_turns: %{},
      object_waiters: %{},
      actor_inboxes: %{},
      actor_messages: %{},
      promises: %{},
      tasks: %{},
      callbacks: %{},
      compensations: %{},
      last_settlement_seq: 0,
      operations: []
    }
  end

  defp dispatch(state, "object.invoke", data) do
    state = DurableNats.Object.Inbox.dispatch_messages(state)

    case DurableNats.Object.Inbox.dispatch(state, data) do
      {:ok, reply, updated} ->
        {:ok, reply, DurableNats.Object.Inbox.dispatch_messages(updated)}

      {:error, reason, updated} ->
        {:error, reason, DurableNats.Object.Inbox.dispatch_messages(updated)}
    end
  end

  defp dispatch(state, kind, data)
       when kind in ["object.get", "object.commit", "object.turn", "object.turn.commit"],
       do: DurableNats.Object.Local.dispatch(state, kind, data)

  defp dispatch(state, "promise.get", data) do
    with {:ok, id} <- required_id(data, "promise.get") do
      case Map.fetch(state.promises, id) do
        {:ok, promise} -> journal_reply(state, id, promise, value(data, "journalLimit") || 0)
        :error -> {:error, {404, "promise.get", "not found"}, state}
      end
    else
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "promise.search", data) do
    limit = data |> value("limit") |> clamp_limit()
    cursor = value(data, "cursor")
    tags = value(data, "tags") || %{}
    wanted_state = value(data, "state")

    ids =
      state.promises
      |> Map.values()
      |> Enum.filter(&(is_nil(wanted_state) or &1.state == wanted_state))
      |> Enum.filter(fn promise ->
        Enum.all?(tags, fn {key, val} -> promise.tags[key] == val end)
      end)
      |> Enum.map(& &1.id)
      |> Enum.sort()

    visible = if is_binary(cursor), do: Enum.filter(ids, &(&1 > cursor)), else: ids
    page = Enum.take(visible, limit)
    next_cursor = if length(page) < length(visible), do: List.last(page), else: nil

    reply = %{promises: Enum.map(page, &state.promises[&1])}

    reply =
      if next_cursor do
        Map.put(reply, :cursor, next_cursor)
      else
        reply
      end

    reply =
      Map.merge(reply, %{
        inventory_token: "local-v1",
        inventory_revision: 0,
        inventory_count: length(ids),
        inventory_complete: is_nil(next_cursor)
      })

    {:ok, reply, state}
  end

  defp dispatch(state, "promise.create", data) do
    case apply_promise_create(state, data, state.now) do
      {:ok, promise, updated} -> {:ok, %{promise: promise}, updated}
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "promise.settle", data) do
    case apply_promise_settle(state, data, state.now) do
      {:ok, promise, updated} -> {:ok, %{promise: promise}, updated}
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "promise.register_callback", data) do
    with {:ok, awaiter, awaited} <- callback_ids(data),
         :ok <- require_promise(state, awaited, "promise.register_callback"),
         :ok <- require_promise(state, awaiter, "promise.register_callback"),
         :ok <- require_external(state, awaited, "promise.register_callback") do
      awaited_promise = state.promises[awaited]

      if Wire.settled?(awaited_promise) do
        {:ok, %{promise: awaited_promise}, wake_awaiter(state, awaiter)}
      else
        case add_callback(state, awaited, awaiter) do
          {:ok, updated} -> {:ok, %{promise: awaited_promise}, updated}
          {:error, reason} -> {:error, reason, state}
        end
      end
    else
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "task.get", data) do
    with {:ok, id} <- required_id(data, "task.get") do
      case Map.fetch(state.tasks, id) do
        {:ok, task} -> {:ok, %{task: public_task(task)}, state}
        :error -> {:error, {404, "task.get", "not found"}, state}
      end
    else
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "task.create", data) do
    case apply_task_create(state, data) do
      {:ok, reply, updated} -> {:ok, reply, updated}
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "task.acquire", data) do
    with {:ok, id} <- required_id(data, "task.acquire"),
         version = data |> value("version") |> integer_value(-1),
         ttl = data |> value("ttl") |> integer_value(30_000),
         pid = data |> value("pid") |> string_value("local"),
         {:ok, updated, reply} <- acquire_task(state, id, version, pid, ttl) do
      {:ok, reply, updated}
    else
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "task.release", data) do
    with {:ok, id} <- required_id(data, "task.release"),
         :ok <- reject_retry_decision(data),
         version = data |> value("version") |> integer_value(-1),
         {:ok, task} <- fetch_task(state, id, "task.release"),
         :ok <- require_live_task(state, task, "task.release"),
         :ok <- require_acquired(task, version, "task.release") do
      task = %{
        task
        | state: "pending",
          ttl: nil,
          pid: nil,
          lease_expires_at: nil,
          attempt_ended: true
      }

      {:ok, %{}, put_task(state, task)}
    else
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "task.suspend", data) do
    with {:ok, id} <- required_id(data, "task.suspend"),
         version = data |> value("version") |> integer_value(-1),
         {:ok, task} <- fetch_task(state, id, "task.suspend"),
         :ok <- require_live_task(state, task, "task.suspend"),
         :ok <- require_acquired(task, version, "task.suspend"),
         actions = value(data, "actions") || [],
         {:ok, awaited_ids} <- suspend_awaited_ids(actions),
         :ok <- validate_awaited(state, awaited_ids) do
      if Enum.any?(awaited_ids, &Wire.settled?(state.promises[&1])) do
        task = %{task | resumes: []}

        {:ok, %{head: %{status: 300}, data: %{preload: preload(state, id)}},
         put_task(state, task)}
      else
        case register_callbacks(state, awaited_ids, id) do
          {:ok, updated} ->
            task = %{
              task
              | state: "suspended",
                ttl: nil,
                pid: nil,
                lease_expires_at: nil,
                resumes: []
            }

            {:ok, %{head: %{status: 200}, data: %{}}, put_task(updated, task)}

          {:error, reason} ->
            {:error, reason, state}
        end
      end
    else
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "task.fulfill", data) do
    with {:ok, id} <- required_id(data, "task.fulfill"),
         version = data |> value("version") |> integer_value(-1),
         {:ok, task} <- fetch_task(state, id, "task.fulfill"),
         :ok <- require_live_task(state, task, "task.fulfill"),
         :ok <- require_acquired(task, version, "task.fulfill"),
         :ok <- reject_open_compensation(state, id, "task.fulfill"),
         action = value(data, "action"),
         {:ok, settle_data} <- fulfill_action(action),
         {:ok, promise, updated} <- apply_promise_settle(state, settle_data, state.now) do
      task = %{task | state: "fulfilled", ttl: nil, pid: nil, lease_expires_at: nil, resumes: []}
      {:ok, %{promise: promise}, put_task(updated, task)}
    else
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "task.fence", data) do
    with {:ok, id} <- required_id(data, "task.fence"),
         version = data |> value("version") |> integer_value(-1),
         {:ok, task} <- fetch_task(state, id, "task.fence"),
         :ok <- require_live_task(state, task, "task.fence"),
         :ok <- require_acquired(task, version, "task.fence"),
         action = value(data, "action"),
         {:ok, kind, action_data} <- fence_action(action) do
      case apply_fenced_action(state, kind, action_data) do
        {:ok, action_status, promise, updated} ->
          action_data =
            if action_status >= 400 do
              promise || %{}
            else
              %{promise: promise}
            end

          reply = %{
            action: %{kind: kind, head: %{status: action_status}, data: action_data},
            preload: preload(updated, id)
          }

          {:ok, reply, updated}

        {:error, reason} ->
          {:error, reason, state}
      end
    else
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "task.heartbeat", data) do
    tasks = value(data, "tasks") || []
    state = renew_heartbeats(state, tasks)
    {:ok, %{}, state}
  end

  defp dispatch(state, "run.inspect", data) do
    with {:ok, id} <- required_id(data, "run.inspect") do
      case Compensation.Model.inspect(state, id) do
        {:ok, reply} -> {:ok, reply, state}
        {:error, reason} -> {:error, reason, state}
      end
    else
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp dispatch(state, "cancel.request", data) do
    case Compensation.Model.cancel(state, data, state.now) do
      {:ok, reply, updated} -> {:ok, reply, updated}
      {:error, reason, updated} -> {:error, reason, updated}
    end
  end

  defp dispatch(state, "compensation." <> _operation = kind, data) do
    case Compensation.Model.apply(state, kind, data) do
      {:ok, reply, updated} -> {:ok, reply, updated}
      {:error, reason, updated} -> {:error, reason, updated}
    end
  end

  defp dispatch(state, "worker.announce", data) do
    case value(data, "group") do
      group when is_binary(group) and group != "" ->
        {:ok, %{head: %{status: 200}, data: %{}}, state}

      _ ->
        {:error, {400, "worker.announce", "worker announce group must not be empty"}, state}
    end
  end

  defp dispatch(state, kind, _data) do
    capability = operation_capability(kind)
    {:error, %Local.UnsupportedOperationError{operation: kind, capability: capability}, state}
  end

  defp reject_retry_decision(data) do
    retry =
      cond do
        Map.has_key?(data, "retry") -> data["retry"]
        Map.has_key?(data, :retry) -> data[:retry]
        true -> nil
      end

    if is_nil(retry) do
      :ok
    else
      {:error,
       %Local.UnsupportedOperationError{
         operation: "task.release",
         capability: :task_retry_accounting
       }}
    end
  end

  defp apply_promise_create(state, data, now) do
    with {:ok, id} <- required_id(data, "promise.create"),
         tags = data |> value("tags") |> map_value(),
         :ok <- reject_timer_target(tags, "promise.create") do
      case Map.fetch(state.promises, id) do
        {:ok, existing} ->
          {:ok, existing, state}

        :error ->
          with :ok <- ensure_promise_capacity(state),
               :ok <- ensure_task_capacity_for(state, id, tags) do
            timeout_at = data |> value("timeoutAt") |> integer_value(0) |> min(@max_timestamp_ms)
            param = data |> value("param") |> Wire.normalize_value()
            promise = new_promise(id, param, tags, timeout_at, now)
            {promise, state} = assign_settlement_seq(state, promise)
            updated = put_in(state.promises[id], promise)
            updated = maybe_create_task_for_promise(updated, promise)
            {:ok, promise, updated}
          end
      end
    end
  end

  defp apply_task_create(state, data) do
    with {:ok, action} <- task_create_action(data),
         {:ok, id} <- required_id(action, "task.create"),
         tags = action |> value("tags") |> map_value(),
         :ok <- require_task_create_target(tags) do
      ttl = data |> value("ttl") |> integer_value(30_000)
      pid = data |> value("pid") |> string_value("local")

      case Map.fetch(state.promises, id) do
        {:ok, promise} ->
          if has_target?(promise) do
            reacquire_task(state, promise, pid, ttl)
          else
            {:error, {422, "task.create", "promise has no target"}}
          end

        :error ->
          create_and_acquire_task(state, action, pid, ttl)
      end
    else
      {:error, reason} -> {:error, reason}
    end
  end

  defp task_create_action(data) do
    case value(data, "action") do
      action when is_map(action) ->
        case value(action, "kind") do
          "promise.create" ->
            action_data = value(action, "data") || action

            if is_map(action_data) do
              {:ok, action_data}
            else
              {:error, {400, "task.create", "bad request"}}
            end

          _ ->
            {:error, {400, "task.create", "bad request"}}
        end

      _ ->
        {:error, {400, "task.create", "bad request"}}
    end
  end

  defp require_task_create_target(tags) do
    cond do
      timer_targeted?(tags) -> {:error, {400, "task.create", "bad request"}}
      has_target?(%{tags: tags}) -> :ok
      true -> {:error, {400, "task.create", "bad request"}}
    end
  end

  defp reacquire_task(state, promise, pid, ttl) do
    case Map.fetch(state.tasks, promise.id) do
      {:ok, %{state: "pending"} = task} ->
        acquired =
          begin_attempt(%{
            task
            | state: "acquired",
              version: task.version + 1,
              ttl: ttl,
              pid: pid,
              lease_expires_at: state.now + ttl,
              resumes: []
          })

        updated = put_task(state, acquired)
        {:ok, task_create_reply(updated, acquired, promise), updated}

      {:ok, %{state: "fulfilled"} = task} ->
        {:ok, task_create_reply(state, task, promise), state}

      _ ->
        {:error, {409, "task.create", "conflict"}}
    end
  end

  defp create_and_acquire_task(state, action, pid, ttl) do
    case apply_promise_create(state, action, state.now) do
      {:ok, promise, updated} ->
        if promise.state == "pending" do
          task = Map.fetch!(updated.tasks, promise.id)

          acquired =
            begin_attempt(%{
              task
              | state: "acquired",
                version: 1,
                ttl: ttl,
                pid: pid,
                lease_expires_at: state.now + ttl,
                resumes: []
            })

          updated = put_task(updated, acquired)
          {:ok, task_create_reply(updated, acquired, promise), updated}
        else
          task = Map.fetch!(updated.tasks, promise.id)
          {:ok, task_create_reply(updated, task, promise), updated}
        end

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp task_create_reply(state, task, promise) do
    %{task: public_task(task), promise: promise, preload: preload(state, promise.id)}
  end

  defp new_promise(id, param, tags, timeout_at, now) do
    timer? = tags["workflow:timer"] == "true"

    if now < timeout_at do
      %{
        id: id,
        state: "pending",
        param: param,
        value: %{},
        tags: tags,
        timeoutAt: timeout_at,
        createdAt: now
      }
    else
      state = if timer?, do: "resolved", else: "rejected_timedout"

      %{
        id: id,
        state: state,
        param: param,
        value: %{},
        tags: tags,
        timeoutAt: timeout_at,
        createdAt: min(now, timeout_at),
        settledAt: timeout_at
      }
    end
  end

  defp maybe_create_task_for_promise(state, promise) do
    if has_target?(promise) do
      task_state = if promise.state == "pending", do: "pending", else: "fulfilled"

      task = %{
        id: promise.id,
        state: task_state,
        version: 0,
        resumes: [],
        ttl: nil,
        pid: nil,
        lease_expires_at: nil,
        attempt_ended: false
      }

      put_task(state, task)
    else
      state
    end
  end

  defp apply_promise_settle(state, data, now) do
    with {:ok, id} <- required_id(data, "promise.settle"),
         requested_state = value(data, "state"),
         {:ok, promise} <- fetch_promise(state, id, "promise.settle"),
         :ok <- reject_open_compensation(state, id, "promise.settle") do
      cond do
        requested_state not in ["resolved", "rejected", "rejected_canceled"] ->
          {:error, {400, "promise.settle", "bad request"}}

        Wire.settled?(promise) ->
          {:ok, promise, state}

        true ->
          settled =
            Map.merge(promise, %{
              state: requested_state,
              value: data |> value("value") |> Wire.normalize_value(),
              settledAt: now
            })

          {settled, state} = assign_settlement_seq(state, settled)

          updated =
            state
            |> put_promise(settled)
            |> fulfill_own_task(id)
            |> wake_callbacks(id)

          {:ok, settled, updated}
      end
    else
      {:error, reason} -> {:error, reason}
    end
  end

  defp reject_open_compensation(state, id, kind) do
    case Compensation.Model.open_record(state, id) do
      nil ->
        :ok

      record ->
        {:error, {409, kind, %{"code" => "compensation_open", "compensation" => record}}}
    end
  end

  defp acquire_task(state, id, version, pid, ttl) do
    with {:ok, task} <- fetch_task(state, id, "task.acquire"),
         :ok <- require_live_task(state, task, "task.acquire") do
      if task.state != "pending" or task.version != version do
        {:error, {409, "task.acquire", "conflict"}}
      else
        acquired =
          begin_attempt(%{
            task
            | state: "acquired",
              version: task.version + 1,
              ttl: ttl,
              pid: pid,
              lease_expires_at: state.now + ttl,
              resumes: []
          })

        promise = state.promises[id]

        reply = %{
          task: public_task(acquired),
          promise: promise,
          preload: preload(state, id)
        }

        {:ok, put_task(state, acquired), reply}
      end
    end
  end

  defp apply_fenced_action(state, "promise.create", action_data) do
    tags = action_data |> value("tags") |> map_value()

    if timer_targeted?(tags) do
      {:ok, 400, nil, state}
    else
      case apply_promise_create(state, action_data, state.now) do
        {:ok, promise, updated} -> {:ok, 200, promise, updated}
        {:error, {400, _kind, _reason}} -> {:ok, 400, nil, state}
        {:error, reason} -> {:error, reason}
      end
    end
  end

  defp apply_fenced_action(state, "promise.settle", action_data) do
    case apply_promise_settle(state, action_data, state.now) do
      {:ok, promise, updated} -> {:ok, 200, promise, updated}
      {:error, {404, _kind, _reason}} -> {:ok, 404, %{}, state}
      {:error, {400, _kind, _reason}} -> {:ok, 400, %{}, state}
      {:error, {status, _kind, data}} -> {:ok, status, data, state}
    end
  end

  defp apply_fenced_action(_state, kind, _action_data) do
    {:error, %Local.UnsupportedOperationError{operation: kind, capability: :task_fence_action}}
  end

  defp fulfill_action(action) when is_map(action) do
    case value(action, "kind") do
      "promise.settle" ->
        case value(action, "data") do
          data when is_map(data) -> {:ok, data}
          _ -> {:error, {400, "task.fulfill", "bad request"}}
        end

      kind ->
        {:error,
         %Local.UnsupportedOperationError{operation: kind, capability: :task_fulfill_action}}
    end
  end

  defp fulfill_action(_action), do: {:error, {400, "task.fulfill", "bad request"}}

  defp fence_action(action) when is_map(action) do
    case {value(action, "kind"), value(action, "data")} do
      {kind, data} when is_binary(kind) and is_map(data) -> {:ok, kind, data}
      _ -> {:error, {400, "task.fence", "bad request"}}
    end
  end

  defp fence_action(_action), do: {:error, {400, "task.fence", "bad request"}}

  defp suspend_awaited_ids(actions) when is_list(actions) do
    Enum.reduce_while(actions, {:ok, []}, fn action, {:ok, acc} ->
      case {value(action, "kind"), value(action, "data")} do
        {"promise.register_callback", data} when is_map(data) ->
          case value(data, "awaited") do
            awaited when is_binary(awaited) -> {:cont, {:ok, [awaited | acc]}}
            _ -> {:halt, {:error, {400, "task.suspend", "bad request"}}}
          end

        {kind, _data} ->
          {:halt,
           {:error,
            %Local.UnsupportedOperationError{
              operation: kind,
              capability: :task_suspend_action
            }}}
      end
    end)
    |> case do
      {:ok, ids} -> {:ok, Enum.reverse(ids)}
      error -> error
    end
  end

  defp suspend_awaited_ids(_actions), do: {:error, {400, "task.suspend", "bad request"}}

  defp validate_awaited(state, awaited_ids) do
    Enum.reduce_while(awaited_ids, :ok, fn id, :ok ->
      case Map.fetch(state.promises, id) do
        :error ->
          {:halt, {:error, {422, "task.suspend", "awaited promise not found"}}}

        {:ok, promise} ->
          if external_promise?(promise) do
            {:cont, :ok}
          else
            {:halt, {:error, {422, "task.suspend", "awaited promise is not external"}}}
          end
      end
    end)
  end

  defp register_callbacks(state, awaited_ids, awaiter) do
    Enum.reduce_while(awaited_ids, {:ok, state}, fn awaited, {:ok, acc} ->
      case add_callback(acc, awaited, awaiter) do
        {:ok, updated} -> {:cont, {:ok, updated}}
        {:error, reason} -> {:halt, {:error, reason}}
      end
    end)
  end

  defp add_callback(state, awaited, awaiter) do
    callbacks = Map.get(state.callbacks, awaited, MapSet.new())

    cond do
      MapSet.member?(callbacks, awaiter) ->
        {:ok, state}

      MapSet.size(callbacks) >= state.config.max_callbacks ->
        {:error, %Local.CapacityError{resource: :callbacks, limit: state.config.max_callbacks}}

      true ->
        {:ok,
         %{state | callbacks: Map.put(state.callbacks, awaited, MapSet.put(callbacks, awaiter))}}
    end
  end

  defp wake_callbacks(state, awaited) do
    state.callbacks
    |> Map.get(awaited, MapSet.new())
    |> Enum.reduce(state, fn awaiter, acc ->
      yield_event_loop()
      wake_awaiter(acc, awaiter)
    end)
  end

  defp wake_awaiter(state, awaiter) do
    case Map.fetch(state.tasks, awaiter) do
      {:ok, %{state: "suspended"} = task} ->
        put_task(state, %{task | state: "pending"})

      _ ->
        state
    end
  end

  defp renew_heartbeats(state, tasks) when is_list(tasks) do
    Enum.reduce(tasks, state, fn item, acc ->
      yield_event_loop()
      id = value(item, "id")
      version = item |> value("version") |> integer_value(-1)

      case Map.fetch(acc.tasks, id) do
        {:ok, %{state: "acquired", version: ^version, ttl: ttl} = task} when is_integer(ttl) ->
          put_task(acc, %{task | lease_expires_at: acc.now + ttl})

        _ ->
          acc
      end
    end)
  end

  defp renew_heartbeats(state, _tasks), do: state

  defp expire_promises(state) do
    expired =
      state.promises
      |> Map.values()
      |> Enum.filter(&(&1.state == "pending" and &1.timeoutAt <= state.now))
      |> Enum.sort_by(&{&1.timeoutAt, &1.id})

    Enum.reduce(expired, {state, []}, fn promise, {acc, ids} ->
      yield_event_loop()

      settled_state =
        if promise.tags["workflow:timer"] == "true", do: "resolved", else: "rejected_timedout"

      settled =
        Map.merge(promise, %{
          state: settled_state,
          value: %{},
          settledAt: promise.timeoutAt
        })

      {settled, acc} = assign_settlement_seq(acc, settled)

      {interrupted, acc} = Compensation.Model.interrupt(acc, promise.id, acc.now)

      acc =
        case interrupted do
          nil ->
            acc

          record ->
            put_in(acc.compensations[promise.id], %{
              record
              | root_state: settled_state,
                settled_at: settled.settledAt
            })
        end

      updated =
        acc
        |> put_promise(settled)
        |> fulfill_own_task(promise.id)
        |> wake_callbacks(promise.id)

      {updated, [promise.id | ids]}
    end)
    |> then(fn {updated, ids} -> {updated, Enum.reverse(ids)} end)
  end

  defp expire_leases(state) do
    Enum.reduce(state.tasks, state, fn {_id, task}, acc ->
      yield_event_loop()

      if task.state == "acquired" and is_integer(task.lease_expires_at) and
           task.lease_expires_at <= acc.now do
        expired = %{
          task
          | state: "pending",
            ttl: nil,
            pid: nil,
            lease_expires_at: nil,
            attempt_ended: true
        }

        put_task(acc, expired)
      else
        acc
      end
    end)
  end

  defp fetch_promise(state, id, kind) do
    case Map.fetch(state.promises, id) do
      {:ok, promise} -> {:ok, promise}
      :error -> {:error, {404, kind, "not found"}}
    end
  end

  defp fetch_task(state, id, kind) do
    case Map.fetch(state.tasks, id) do
      {:ok, task} -> {:ok, task}
      :error -> {:error, {404, kind, "not found"}}
    end
  end

  defp require_promise(state, id, kind) do
    case Map.fetch(state.promises, id) do
      {:ok, _} -> :ok
      :error -> {:error, {404, kind, "not found"}}
    end
  end

  defp require_external(state, id, kind) do
    if external_promise?(state.promises[id]) do
      :ok
    else
      {:error, {422, kind, "awaited promise is not external"}}
    end
  end

  defp require_live_task(state, task, kind) do
    if promise_live?(state, task.id) do
      :ok
    else
      {:error, {409, kind, "conflict"}}
    end
  end

  defp require_acquired(%{state: "acquired", version: version}, version, _kind), do: :ok
  defp require_acquired(_task, _version, kind), do: {:error, {409, kind, "conflict"}}

  defp promise_live?(state, id) do
    case Map.fetch(state.promises, id) do
      {:ok, promise} -> promise.state == "pending"
      :error -> false
    end
  end

  defp ensure_promise_capacity(state) do
    if map_size(state.promises) >= state.config.max_promises do
      {:error, %Local.CapacityError{resource: :promises, limit: state.config.max_promises}}
    else
      :ok
    end
  end

  defp ensure_task_capacity(state) do
    if map_size(state.tasks) >= state.config.max_tasks do
      {:error, %Local.CapacityError{resource: :tasks, limit: state.config.max_tasks}}
    else
      :ok
    end
  end

  defp ensure_task_capacity_for(state, id, tags) do
    target? = is_binary(tags["workflow:target"]) and tags["workflow:target"] != ""

    case {target?, Map.has_key?(state.tasks, id)} do
      {true, false} -> ensure_task_capacity(state)
      _ -> :ok
    end
  end

  defp put_promise(state, promise),
    do: %{state | promises: Map.put(state.promises, promise.id, promise)}

  defp put_task(state, task), do: %{state | tasks: Map.put(state.tasks, task.id, task)}

  defp public_task(task) do
    base = Map.take(task, [:id, :state, :version, :resumes, :ttl, :pid])

    case Map.get(task, :attempt) do
      attempt when is_integer(attempt) -> Map.put(base, :attempt, attempt)
      _ -> base
    end
  end

  defp assign_settlement_seq(state, promise) do
    cond do
      promise.state == "pending" ->
        {promise, state}

      Map.has_key?(promise, :settlementSeq) ->
        {promise, state}

      true ->
        sequence = state.last_settlement_seq + 1
        {Map.put(promise, :settlementSeq, sequence), %{state | last_settlement_seq: sequence}}
    end
  end

  defp begin_attempt(task) do
    attempt =
      case Map.get(task, :attempt) do
        nil ->
          1

        current when is_integer(current) ->
          if Map.get(task, :attempt_ended, false), do: current + 1, else: current

        _ ->
          1
      end

    task
    |> Map.put(:attempt, attempt)
    |> Map.put(:attempt_ended, false)
  end

  defp fulfill_own_task(state, id) do
    case Map.fetch(state.tasks, id) do
      {:ok, task} when task.state != "fulfilled" ->
        put_task(state, %{task | state: "fulfilled", ttl: nil, pid: nil, lease_expires_at: nil})

      _ ->
        state
    end
  end

  defp preload(state, task_id) do
    branch =
      state.promises
      |> Map.get(task_id, %{})
      |> Map.get(:tags, %{})
      |> Map.get("workflow:branch", "")

    if branch == "" do
      []
    else
      state.promises
      |> Map.values()
      |> Enum.filter(&(&1.id != task_id and &1.tags["workflow:branch"] == branch))
      |> Enum.sort_by(& &1.id)
    end
  end

  defp reject_timer_target(tags, kind) do
    if timer_targeted?(tags) do
      {:error, {400, kind, "bad request"}}
    else
      :ok
    end
  end

  defp timer_targeted?(tags) do
    tags["workflow:timer"] == "true" and is_binary(tags["workflow:target"]) and
      tags["workflow:target"] != ""
  end

  defp has_target?(promise) do
    is_binary(promise.tags["workflow:target"]) and promise.tags["workflow:target"] != ""
  end

  defp external_promise?(promise) do
    has_target?(promise) or promise.tags["workflow:timer"] == "true" or
      promise.tags["workflow:external"] == "true" or promise.tags["workflow:scope"] == "global"
  end

  defp callback_ids(data) do
    case {value(data, "awaiter"), value(data, "awaited")} do
      {awaiter, awaited} when is_binary(awaiter) and is_binary(awaited) ->
        {:ok, awaiter, awaited}

      _ ->
        {:error, {400, "promise.register_callback", "bad request"}}
    end
  end

  defp required_id(data, kind) do
    case value(data, "id") do
      id when is_binary(id) and id != "" -> {:ok, id}
      _ -> {:error, {400, kind, "id is required"}}
    end
  end

  defp enforce_payload(%{payload_limit: :infinity}, _state, _kind), do: :ok

  defp enforce_payload(%{payload_limit: limit}, state, kind) do
    size = encoded_size(state)

    if size > limit do
      {:error,
       %PayloadTooLargeError{
         operation: kind,
         size: size,
         limit: limit,
         kind: :state
       }}
    else
      :ok
    end
  end

  defp record_operation(state, kind, outcome) do
    entry = %{kind: kind, outcome: outcome, at_ms: state.now}
    operations = Enum.take([entry | state.operations], state.config.max_operation_log)
    %{state | operations: operations}
  end

  defp transport_reply(kind, reply) when kind in ["task.suspend", "worker.announce"], do: reply
  defp transport_reply(_kind, reply), do: %{data: reply}

  defp encoded_size(state) do
    state
    |> Map.take([
      :promises,
      :tasks,
      :objects,
      :object_turns,
      :object_waiters,
      :actor_inboxes,
      :actor_messages
    ])
    |> Map.reject(fn {k, v} ->
      k in [:objects, :object_turns, :object_waiters, :actor_inboxes, :actor_messages] and
        v == %{}
    end)
    |> Jason.encode!()
    |> byte_size()
  end

  defp clamp_limit(value) when is_integer(value) and value > 0, do: min(value, 1_000)
  defp clamp_limit(_value), do: 100

  defp journal_reply(state, id, promise, limit)
       when is_integer(limit) and limit >= 0 and limit <= @journal_limit do
    reply = %{promise: promise}

    case journal_tail(state, id, limit, reply) do
      [] -> {:ok, reply, state}
      tail -> {:ok, Map.put(reply, :journal_tail, tail), state}
    end
  end

  defp journal_reply(state, _id, _promise, _limit),
    do: {:error, {400, "promise.get", "invalid journal limit"}, state}

  defp journal_tail(state, id, limit, reply) do
    with [_, parent, suffix] <- Regex.run(~r/\A(.+)\/(0|[1-9][0-9]*)\z/s, id),
         true <- limit > 1 do
      start = String.to_integer(suffix)

      wrapper_bytes = byte_size(Jason.encode!(%{journal_tail: []})) + 1

      (start + 1)..(start + limit - 1)
      |> Enum.reduce_while({[], byte_size(Jason.encode!(reply)) + wrapper_bytes}, fn seq,
                                                                                     {tail, size} ->
        with {:ok, child} <- Map.fetch(state.promises, "#{parent}/#{seq}"),
             size = size + byte_size(Jason.encode!(child)) + 1,
             true <- size <= @journal_reply_bytes do
          {:cont, {[child | tail], size}}
        else
          _ -> {:halt, {tail, size}}
        end
      end)
      |> elem(0)
      |> Enum.reverse()
    else
      _ -> []
    end
  end

  defp value(map, key) when is_map(map) do
    Map.get(map, key, Map.get(map, String.to_atom(key), nil))
  rescue
    ArgumentError -> Map.get(map, key)
  end

  defp value(_map, _key), do: nil

  defp map_value(value) when is_map(value), do: value
  defp map_value(_value), do: %{}

  defp integer_value(value, _default) when is_integer(value), do: value
  defp integer_value(_value, default), do: default

  defp string_value(value, _default) when is_binary(value), do: value
  defp string_value(_value, default), do: default

  defp yield_event_loop do
    receive do
    after
      0 -> :ok
    end
  end
end
