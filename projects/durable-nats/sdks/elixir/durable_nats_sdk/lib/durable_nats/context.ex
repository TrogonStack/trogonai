defmodule DurableNats.Context do
  @moduledoc false

  use Agent

  alias DurableNats.{
    Cancellation,
    ChildRejectedError,
    Client,
    Codec,
    Compensation,
    EngineIncompatibleError,
    EngineInfo,
    EngineUnavailableError,
    ExternalWait,
    InterruptedError,
    Journal,
    NondeterminismError,
    PayloadTooLargeError,
    Race,
    Registry,
    Replay,
    RetryPolicy,
    Signals,
    SignalSuspendError,
    SuspendError,
    Wire
  }

  alias DurableNats.Cancellation.Observer

  @max_i64 9_223_372_036_854_775_807
  @empty_compensation_plan_message "ctx.compensate() requires at least one action; with nothing to undo, raise the original failure instead"

  defstruct [
    :task_id,
    :task_version,
    :seq,
    :journal,
    :journal_size,
    :client,
    :worker_address,
    :cancellation,
    :pid,
    last_child_id: nil,
    compensation_outcome: nil,
    mode: :live,
    aborted: nil,
    versions: %{},
    calls: [],
    retry_attempt: 0,
    retry_attempt_scope: :worker_local,
    replay_tracking: false,
    replayed_steps: 0,
    capabilities: nil
  ]

  @type t :: pid()

  @spec start_link(String.t(), integer(), list(), Client.t(), String.t(), keyword()) ::
          {:ok, t()} | {:error, term()}
  def start_link(task_id, task_version, preload, client, worker_address, opts \\ []) do
    journal = Journal.index(preload)

    Agent.start_link(fn ->
      %__MODULE__{
        task_id: task_id,
        task_version: task_version,
        seq: 0,
        journal: journal,
        journal_size: Journal.size(journal, task_id),
        client: client,
        worker_address: worker_address,
        pid: Keyword.get(opts, :pid, ""),
        cancellation: Keyword.get(opts, :cancellation),
        mode: Keyword.get(opts, :mode, :live),
        retry_attempt: Keyword.get(opts, :retry_attempt, 0),
        retry_attempt_scope: Keyword.get(opts, :retry_attempt_scope, :worker_local),
        replay_tracking: Keyword.get(opts, :replay_tracking, false),
        capabilities: Keyword.get(opts, :capabilities)
      }
    end)
  end

  @doc """
  Wait for the first branch the engine settles.

  Branches are `{:run, function, args}`, `{:run, function, args, opts}`,
  `{:sleep, milliseconds}`, `{:timer_at, timeout_at}`,
  `{:external, id}`, or `{:external, id, opts}`. A child branch may set
  `:timeout_ms` or `:timeout_at`; an external branch accepts the same options
  as `external/3`. Every public race branch must have a finite timeout.

  Returns `{:ok, %DurableNats.Race.Result{}}` with the winning branch index,
  promise ID, and value. A rejected child returns
  `{:error, %DurableNats.ChildRejectedError{}}` and a rejected external wait
  returns `{:error, %DurableNats.ExternalWait.RejectedError{}}`.

  The choice is recorded once. Replay reads it and claims every child branch
  position, so the same winner is returned without depending on observation
  order.
  """
  @spec race(t(), [Race.branch()]) :: {:ok, Race.Result.t()} | {:error, term()}
  def race(ctx, branches) when is_list(branches) do
    ensure_active!(ctx)
    race_with_timeout_policy(ctx, branches, true)
  end

  @doc """
  Wait for a branch or a deadline, whichever the engine settles first.

  `branch` may be an external wait ID, a `DurableNats.ExternalWait`, or any
  branch accepted by `race/2`. Pass exactly one of `:timeout_at` (absolute
  Unix milliseconds) or `:timeout_ms` (relative milliseconds).

  Returns `{:ok, {:resolved, value}}` when the branch settles first and
  `{:ok, :timed_out}` when the timer settles first. The timer wins when both
  are due at the same engine instant. A rejected branch returns the same
  typed error as `race/2`.
  """
  @spec wait_for(t(), String.t() | ExternalWait.t() | Race.branch(), keyword()) ::
          {:ok, {:resolved, term()} | :timed_out} | {:error, term()}
  def wait_for(ctx, branch, opts) when is_list(opts) do
    ensure_active!(ctx)
    state = Agent.get(ctx, & &1)

    with {:ok, timeout_at} <- wait_deadline(opts, Client.now_ms(state.client)),
         {:ok, branch} <- wait_branch(branch) do
      case race_with_timeout_policy(ctx, [branch, {:timer_at, timeout_at}], false) do
        {:ok, %Race.Result{index: 1}} -> {:ok, :timed_out}
        {:ok, %Race.Result{value: value}} -> {:ok, {:resolved, value}}
        {:error, _reason} = error -> error
      end
    end
  end

  @spec calls(t()) :: [map()]
  def calls(ctx), do: ctx |> Agent.get(& &1.calls) |> Enum.reverse()

  @spec run(t(), String.t(), list()) ::
          {:ok, term()}
          | {:error, %ChildRejectedError{} | %InterruptedError{} | %PayloadTooLargeError{}}
  def run(ctx, fn_name, args) when is_binary(fn_name) do
    run(ctx, fn_name, args, [])
  end

  @doc """
  Run a child function with options.

  Pass `version: token` to record `workflow:fn-version` on the child promise
  so only a worker registered for that deployment version can run it.
  """
  @spec run(t(), String.t(), list(), keyword()) ::
          {:ok, term()}
          | {:error, %ChildRejectedError{} | %InterruptedError{} | %PayloadTooLargeError{}}
  def run(ctx, fn_name, args, opts) when is_binary(fn_name) and is_list(opts) do
    ensure_active!(ctx)

    if Registry.reserved?(fn_name) do
      raise ArgumentError, "function names starting with durable-nats: are reserved: #{fn_name}"
    end

    version = child_version!(opts)
    state = Agent.get(ctx, & &1)
    fingerprint_opts = Codec.context_opts(state.client, [])
    digest = Codec.fingerprint(args, fingerprint_opts)
    verification = {args, fingerprint_opts}

    step(
      ctx,
      :run,
      fn_name,
      Journal.fn_identity(fn_name),
      digest,
      verification,
      fn state, child_id ->
        fence_and_suspend(state, child_id, fn_name, args, digest, version, verification)
      end
    )
  end

  @doc "Return the child id the next ordinary operation will use without consuming it."
  @spec next_child_id(t()) :: String.t()
  def next_child_id(ctx) do
    Agent.get(ctx, fn state -> "#{state.task_id}/#{state.seq}" end)
  end

  @doc "Declare and run an engine-visible compensation plan."
  @spec compensate(t(), DurableNats.Compensation.Plan.t() | [map()], keyword() | map()) ::
          {:ok, DurableNats.Compensation.RunResult.t()} | {:error, term()}
  def compensate(ctx, plan, opts) do
    ensure_active!(ctx)
    ensure_compensation_plan!(plan)
    opts = if is_list(opts), do: Map.new(opts), else: opts
    state = Agent.get(ctx, & &1)

    with :ok <- ensure_compensation_capability(state),
         {:ok, actions} <- resolve_compensation_plan(plan, state.task_id),
         {:ok, original_failure} <- compensation_original_failure(state, opts),
         {:ok, begun} <-
           Compensation.begin(
             state.client,
             state.task_id,
             compensation_request_opts(state, opts,
               original_failure: original_failure,
               actions:
                 Enum.map(actions, fn action ->
                   %{
                     action_id: action.action_id,
                     target_child_id: action.target_child_id,
                     order: action.order,
                     group: action.group
                   }
                 end)
             )
           ) do
      run_compensation_batches(ctx, state, begun, actions, opts)
    end
  end

  defp ensure_compensation_plan!(%Compensation.Plan{actions: []}),
    do: refuse_empty_compensation_plan!()

  defp ensure_compensation_plan!(plan) when is_list(plan) and plan == [],
    do: refuse_empty_compensation_plan!()

  defp ensure_compensation_plan!(_plan), do: :ok

  defp refuse_empty_compensation_plan! do
    raise ArgumentError, @empty_compensation_plan_message
  end

  @doc false
  @spec settled_by_compensation?(t()) :: boolean()
  def settled_by_compensation?(ctx), do: not is_nil(Agent.get(ctx, & &1.compensation_outcome))

  @doc false
  @spec compensation_outcome(t()) :: String.t() | nil
  def compensation_outcome(ctx), do: Agent.get(ctx, & &1.compensation_outcome)

  defp child_version!(opts) do
    case Keyword.fetch(opts, :version) do
      :error ->
        nil

      {:ok, nil} ->
        nil

      {:ok, version} ->
        case Wire.validate_function_version(version) do
          :ok ->
            version

          {:error, :invalid_function_version} ->
            raise ArgumentError, "invalid function version: #{inspect(version)}"
        end
    end
  end

  @spec sleep(t(), integer()) :: {:ok, nil}
  def sleep(ctx, ms) when is_integer(ms) do
    ensure_active!(ctx)

    step(ctx, :sleep, nil, Journal.timer_identity(), nil, nil, fn state, child_id ->
      fence_timer_and_suspend(state, child_id, ms)
    end)
  end

  @doc """
  Wait for a one-time external value by ID, creating its promise if needed.

  The ID is application-supplied and does not consume a workflow sequence
  number. A resolved wait returns `{:ok, value}`. A rejected, timed-out, or
  canceled wait returns `{:error, %DurableNats.ExternalWait.RejectedError{}}`.
  An ID already used by an ordinary promise returns
  `{:error, %DurableNats.ExternalWait.NotExternalError{}}`.

  Pass a `DurableNats.ExternalWait` struct to reuse a parsed ID and optional
  `:timeout_at` deadline across calls.
  """
  @spec external(t(), String.t() | ExternalWait.t(), keyword()) ::
          {:ok, term()} | {:error, term()}
  def external(ctx, wait, opts \\ [])

  def external(ctx, %ExternalWait{} = wait, _opts), do: await_external(ctx, wait)

  def external(ctx, id, opts) when is_binary(id) do
    case ExternalWait.new(id, opts) do
      {:ok, wait} -> await_external(ctx, wait)
      {:error, reason} -> {:error, reason}
    end
  end

  def external(_ctx, id, _opts), do: {:error, {:invalid_external_wait_id, id}}

  @doc """
  Bind the current task's lease to a signal inbox generation.

  The task ID comes from the current lease. Bind does not consume a message.
  A generation older than the active one returns `generation_closed`; a
  terminal inbox returns `workflow_finished`.
  """
  @spec signal_bind(t(), String.t(), pos_integer()) ::
          {:ok, map()} | {:error, term()}
  def signal_bind(ctx, inbox, generation)
      when is_binary(inbox) and is_integer(generation) and generation > 0 do
    ensure_active!(ctx)
    state = Agent.get(ctx, & &1)

    call = %{
      seq: state.seq,
      child_id: state.task_id,
      kind: :signal_bind,
      name: "signal.bind",
      inbox: inbox,
      generation: generation
    }

    if state.mode == :replay do
      replay_signal_call(ctx, call)
    else
      ensure_active_state!(state)

      Signals.bind(state.client,
        inbox: inbox,
        generation: generation,
        task_id: state.task_id
      )
    end
  end

  @doc """
  Receive from a signal inbox as the current task.

  The task ID and acquisition version come from the current lease. Pass
  `wait: true` to suspend the task when no message is available. The engine
  suspends the task as part of the receive, so the worker does not send
  `task.suspend` again.

  Signal calls are live effects: a read-only replay stops before sending them.
  """
  @spec signal_receive(t(), String.t(), String.t(), keyword() | map()) ::
          {:ok, map()} | {:error, term()}
  def signal_receive(ctx, inbox, signal, opts \\ [])
      when is_binary(inbox) and is_binary(signal) and (is_list(opts) or is_map(opts)) do
    ensure_active!(ctx)
    state = Agent.get(ctx, & &1)

    call = %{
      seq: state.seq,
      child_id: state.task_id,
      kind: :signal_receive,
      name: "signal.receive",
      inbox: inbox,
      signal: signal
    }

    if state.mode == :replay do
      replay_signal_call(ctx, call)
    else
      ensure_active_state!(state)

      request_opts =
        opts
        |> signal_options()
        |> Map.put(:inbox, inbox)
        |> Map.put(:signal, signal)
        |> Map.put(:task_id, state.task_id)
        |> Map.put(:version, state.task_version)

      case Signals.receive(state.client, request_opts) do
        {:ok, %{waiting: true}} ->
          raise SignalSuspendError,
            task_id: state.task_id,
            inbox: inbox,
            signal: signal

        other ->
          other
      end
    end
  end

  defp signal_options(opts) when is_list(opts), do: Map.new(opts)
  defp signal_options(opts) when is_map(opts), do: opts

  defp replay_signal_call(ctx, call) do
    record(ctx, Map.put(call, :outcome, :new_effect))
    raise Replay.Halt, reason: {:new_effect, call}
  end

  @doc "Current wall-clock time in milliseconds since the Unix epoch, recorded in the journal."
  @spec now(t()) :: integer()
  def now(ctx) do
    client = Agent.get(ctx, & &1.client)
    recorded(ctx, :now, Registry.now_name(), &Client.now_ms/1, [client])
  end

  @doc "A float in [0, 1), recorded in the journal."
  @spec random(t()) :: float()
  def random(ctx), do: recorded(ctx, :random, Registry.random_name(), &:rand.uniform/0, [])

  @doc "An RFC 4122 version 4 UUID string, recorded in the journal."
  @spec uuid(t()) :: String.t()
  def uuid(ctx), do: recorded(ctx, :uuid, Registry.uuid_name(), &generate_uuid/0, [])

  @doc """
  Application failures already charged to this task's retry policy.

  When `retry_attempt_scope/1` is `:run_wide`, this is the retained engine
  count. When it is `:worker_local`, this is the count in this worker process.
  It is `0` on the first execution and increments only when an application
  failure is charged. Transport failures, lease loss, suspension, and replay
  divergence do not increment it.

  Do not branch workflow logic on it: the value is not journaled, so the same
  run can take a different branch after replacement. The determinism lint
  reports reads of it; use it for metrics and logs only.
  """
  @spec retry_attempt(t()) :: non_neg_integer()
  def retry_attempt(ctx), do: Agent.get(ctx, & &1.retry_attempt)

  @doc """
  Where `retry_attempt/1` is accounted for this execution.

  `:run_wide` means the engine retains the count across workers.
  `:worker_local` means this worker owns the count and a replacement starts
  fresh. Do not branch workflow logic on the scope.
  """
  @spec retry_attempt_scope(t()) :: :run_wide | :worker_local
  def retry_attempt_scope(ctx), do: Agent.get(ctx, & &1.retry_attempt_scope)

  @doc """
  Whether the worker has observed cancellation for this execution.

  The flag is read-only. Once it is true, the next durable context operation
  raises `DurableNats.RunCanceledError` before it writes to the engine.
  """
  @spec canceled?(t()) :: boolean()
  def canceled?(ctx), do: ctx |> cancellation_pid() |> Observer.canceled?()

  @doc "Alias for `canceled?/1`."
  @spec canceled(t()) :: boolean()
  def canceled(ctx), do: canceled?(ctx)

  @doc "Alias for `canceled?/1`."
  @spec is_canceled(t()) :: boolean()
  def is_canceled(ctx), do: canceled?(ctx)

  @doc "The cancellation record or heartbeat notice observed for this run."
  @spec cancellation(t()) ::
          DurableNats.Cancellation.Record.t()
          | DurableNats.Cancellation.Notice.t()
          | nil
  def cancellation(ctx), do: ctx |> cancellation_pid() |> Observer.cancellation()

  @doc "The parent run named by a `parent_canceled` refusal, when known."
  @spec cancellation_parent(t()) :: String.t() | nil
  def cancellation_parent(ctx), do: ctx |> cancellation_pid() |> Observer.parent_id()

  @doc """
  Register the single cleanup hook for this execution.

  The hook is a zero-arity function. It starts after the worker observes
  cancellation, runs under the worker's cleanup timeout, and may return
  `{certainty, evidence}` where certainty is `none`, `completed`, or
  `unknown`. A second registration raises
  `DurableNats.CleanupHookAlreadyRegisteredError`.
  """
  @spec register_cleanup_hook(t(), function()) :: :ok
  def register_cleanup_hook(ctx, hook) do
    ensure_active!(ctx)

    case ctx |> cancellation_pid() |> Observer.register_hook(hook) do
      :ok -> :ok
      {:error, error} -> raise error
    end
  end

  @doc "Alias for `register_cleanup_hook/2`."
  @spec on_cancel(t(), function()) :: :ok
  def on_cancel(ctx, hook), do: register_cleanup_hook(ctx, hook)

  @doc "Alias for `register_cleanup_hook/2`."
  @spec on_cleanup(t(), function()) :: :ok
  def on_cleanup(ctx, hook), do: register_cleanup_hook(ctx, hook)

  @doc false
  @spec replayed_steps(t()) :: non_neg_integer()
  def replayed_steps(ctx), do: Agent.get(ctx, & &1.replayed_steps)

  @spec version(t(), String.t(), pos_integer()) :: non_neg_integer()
  def version(ctx, change_id, latest)
      when is_binary(change_id) and is_integer(latest) and latest > 0 do
    ensure_active!(ctx)
    state = Agent.get(ctx, & &1)

    case Map.fetch(state.versions, change_id) do
      {:ok, decided} ->
        decided

      :error ->
        decided = aborting(ctx, fn -> decide_version(state, change_id, latest) end)
        Agent.update(ctx, &%{&1 | versions: Map.put(&1.versions, change_id, decided)})

        record(ctx, %{
          seq: nil,
          child_id: marker_id(state, change_id),
          kind: :version,
          name: change_id,
          outcome: {:resolved, decided}
        })

        decided
    end
  end

  defp ensure_compensation_capability(state) do
    capabilities = state.capabilities || state.client.capabilities

    cond do
      compensation_capability?(capabilities) ->
        :ok

      not is_nil(capabilities) ->
        {:error, missing_compensation_capability(nil)}

      true ->
        case Client.engine_info(state.client) do
          {:ok, info} ->
            if compensation_capability?(info.capabilities) do
              :ok
            else
              {:error, missing_compensation_capability(info)}
            end

          {:error, %EngineIncompatibleError{} = error} ->
            {:error,
             %{
               error
               | missing_capabilities:
                   MapSet.put(
                     error.missing_capabilities,
                     Compensation.capability()
                   )
             }}

          {:error, _reason} ->
            {:error, missing_compensation_capability(nil)}
        end
    end
  end

  defp compensation_capability?(%MapSet{} = capabilities) do
    MapSet.member?(capabilities, Compensation.capability())
  end

  defp compensation_capability?(capabilities) when is_map(capabilities) do
    Map.get(capabilities, Compensation.capability(), false) == true
  end

  defp compensation_capability?(_capabilities), do: false

  defp missing_compensation_capability(engine_info) do
    %EngineIncompatibleError{
      message: "compensation requires engine capability #{Compensation.capability()}",
      missing_capabilities: MapSet.new([Compensation.capability()]),
      engine_info: engine_info,
      status: nil
    }
  end

  defp resolve_compensation_plan(plan, run_id) do
    plan = if is_list(plan), do: Compensation.plan(plan), else: plan
    {:ok, Compensation.resolve(plan, run_id)}
  rescue
    exception -> {:error, exception}
  end

  defp compensation_request_opts(state, opts, values) do
    values
    |> Keyword.merge(pid: state.pid, version: state.task_version)
    |> then(fn request ->
      case Map.fetch(opts, :transport) do
        {:ok, transport} -> Keyword.put(request, :transport, transport)
        :error -> request
      end
    end)
  end

  defp compensation_original_failure(state, opts) do
    case Map.fetch(opts, :original_failure) do
      {:ok, %{value: value} = failure} ->
        {:ok,
         %{
           child_id: Map.get(failure, :child_id),
           value: DurableNats.Wire.normalize_value(value)
         }}

      {:ok, %{"value" => value} = failure} ->
        {:ok,
         %{
           child_id: Map.get(failure, "childId"),
           value: DurableNats.Wire.normalize_value(value)
         }}

      _ ->
        child_id = Map.get(opts, :failure_child_id) || state.last_child_id
        failure = Map.get(opts, :failure)

        case existing_compensation_failure(state, opts) do
          {:ok, original_failure} ->
            {:ok, original_failure}

          {:error, _reason} = error ->
            error

          :none ->
            case fetch_compensation_failure_child(state, child_id) do
              {:ok, promise} ->
                {:ok,
                 %{
                   child_id: child_id,
                   value: compensation_failure_value(state, child_id, promise, failure)
                 }}

              :missing ->
                {:ok,
                 %{
                   child_id: child_id,
                   value: encode_compensation_failure(state, failure)
                 }}

              {:error, _reason} = error ->
                error
            end
        end
    end
  end

  defp existing_compensation_failure(state, opts) do
    # A resumed attempt reuses the stored Value instead of re-sealing with a
    # fresh nonce, which would change the compensation intent.
    if protected?(state) and state.mode == :live and state.task_version > 1 do
      request_opts =
        case Map.fetch(opts, :transport) do
          {:ok, transport} -> [transport: transport, retry: false]
          :error -> [retry: false]
        end

      case Compensation.get(state.client, state.task_id, request_opts) do
        {:ok,
         %DurableNats.Compensation.Result{record: %DurableNats.Compensation.Record{} = record}} ->
          {:ok,
           %{
             child_id: record.original_failure.child_id,
             value: record.original_failure.value
           }}

        {:error, %DurableNats.CompensationNotFoundError{}} ->
          :none

        # Re-sealing after a failed lookup would send a different Value and
        # conflict with a plan that may already exist.
        {:error, _reason} = error ->
          error
      end
    else
      :none
    end
  end

  defp fetch_compensation_failure_child(_state, nil), do: :missing

  defp fetch_compensation_failure_child(state, child_id) do
    case Client.get_promise(state.client, child_id) do
      {:ok, promise} -> {:ok, promise}
      {:error, {404, _, _}} -> :missing
      {:error, reason} -> {:error, reason}
    end
  end

  defp compensation_failure_value(state, child_id, promise, failure) do
    cond do
      not protected?(state) ->
        promise.value

      not rejected_state?(promise.state) ->
        encode_compensation_failure(state, failure)

      Wire.lifecycle_settlement?(promise.state, promise.value) ->
        encode_compensation_failure(state, failure)

      true ->
        decoded =
          Codec.decode(
            promise.value,
            Codec.context_opts(state.client,
              promise_id: child_id,
              field: :value,
              outcome: "rejected"
            )
          )

        Codec.encode_failure(
          decoded,
          Codec.context_opts(state.client,
            promise_id: state.task_id,
            field: :value,
            outcome: "rejected",
            error_kind: compensation_error_kind(promise.value)
          )
        )
    end
  end

  defp rejected_state?(state) when is_binary(state), do: String.starts_with?(state, "rejected")
  defp rejected_state?(_state), do: false

  defp compensation_error_kind(value) when is_map(value) do
    headers = Map.get(value, :headers) || Map.get(value, "headers") || %{}

    Map.get(headers, "workflow:error") || Map.get(headers, :"workflow:error") ||
      "application"
  end

  defp compensation_error_kind(_value), do: "application"

  defp encode_compensation_failure(state, failure) do
    cond do
      not is_nil(state.client.payload_protection) ->
        if is_nil(failure) or opaque_failure_value?(failure) do
          raise DurableNats.UnsupportedEnvelope,
            reason: :forbidden_clear_metadata,
            origin: state.client.origin,
            field: "value",
            promise_id: state.task_id
        else
          Codec.encode_failure(
            failure,
            Codec.context_opts(state.client,
              promise_id: state.task_id,
              field: :value,
              outcome: "rejected",
              error_kind: "application"
            )
          )
        end

      is_map(failure) and
          (Map.has_key?(failure, :data) or Map.has_key?(failure, "data") or
             Map.has_key?(failure, :headers) or Map.has_key?(failure, "headers")) ->
        DurableNats.Wire.normalize_value(failure)

      true ->
        Codec.encode(failure)
    end
  end

  defp opaque_failure_value?(failure) when is_map(failure) and not is_struct(failure) do
    Enum.all?(Map.keys(failure), &(&1 in ["data", "headers", :data, :headers]))
  end

  defp opaque_failure_value?(_failure), do: false

  defp run_compensation_batches(ctx, state, begun, actions, opts) do
    definitions = Map.new(actions, &{&1.action_id, &1})
    batches = compensation_batches(begun.record.actions)

    outcome =
      Enum.reduce_while(batches, {begun.record, begun.promise}, fn batch, {record, promise} ->
        cond do
          record.outcome != nil or record.phase == "interrupted" ->
            {:halt, {:terminal, record, promise}}

          record.intervention && record.intervention.status == "open" ->
            {:halt, {:blocked, record, promise}}

          true ->
            case run_compensation_batch(ctx, state, record, promise, batch, definitions, opts) do
              {:ok, record, promise} -> {:cont, {record, promise}}
              {:halt, record, promise} -> {:halt, {:terminal, record, promise}}
              {:error, _reason} = error -> {:halt, error}
            end
        end
      end)

    case outcome do
      {:error, _reason} = error ->
        error

      {:terminal, record, promise} ->
        finish_compensation(ctx, record, promise)

      {:blocked, record, promise} ->
        finish_compensation(ctx, record, promise)

      {record, promise} ->
        finish_compensation(ctx, record, promise)
    end
  end

  defp run_compensation_batch(_ctx, state, record, promise, batch, definitions, opts) do
    executable =
      Enum.filter(batch, fn action ->
        is_nil(action.outcome) and action.state in ["not_started", "in_progress"]
      end)

    if executable == [] do
      {:ok, record, promise}
    else
      with {:ok, record, promise} <-
             report_started_actions(state, record, promise, executable, opts) do
        {settled, pending} =
          Enum.reduce(executable, {[], []}, fn action, {settled, pending} ->
            definition = Map.fetch!(definitions, action.action_id)

            case ensure_compensation_child(state, action, definition) do
              {:settled, observation} ->
                {[{action, definition, observation} | settled], pending}

              {:pending, child_id} ->
                {settled, [child_id | pending]}
            end
          end)

        settled = Enum.reverse(settled)
        pending = Enum.reverse(pending)

        if pending != [] do
          raise SuspendError, child_ids: pending
        end

        report_action_outcomes(state, record, promise, settled, opts)
      end
    end
  end

  defp report_started_actions(state, record, promise, actions, opts) do
    Enum.reduce_while(actions, {:ok, record, promise}, fn action, {:ok, record, promise} ->
      if action.state == "not_started" do
        case Compensation.report_action(
               state.client,
               state.task_id,
               compensation_request_opts(state, opts,
                 action_id: action.action_id,
                 outcome: nil
               )
             ) do
          {:ok, result} ->
            {:cont, {:ok, result.record, result.promise}}

          {:error, _reason} = error ->
            {:halt, error}
        end
      else
        {:cont, {:ok, record, promise}}
      end
    end)
  end

  defp ensure_compensation_child(state, action, definition) do
    child_id = action.compensation_child_id

    case Client.get_promise(state.client, child_id) do
      {:ok, promise} ->
        compensation_child_status(state, definition, promise)

      {:error, {404, _, _}} ->
        case create_compensation_child(state, action, definition) do
          {:ok, promise} ->
            compensation_child_status(state, definition, promise)

          {:error, reason} ->
            raise DurableNats.RequestError, child_id: child_id, reason: reason
        end

      {:error, reason} ->
        raise DurableNats.RequestError, child_id: child_id, reason: reason
    end
  end

  defp create_compensation_child(state, action, definition) do
    child_id = action.compensation_child_id
    fn_name = definition.fn_name || definition.run
    args = definition.args || []
    codec_opts = Codec.context_opts(state.client, [])
    digest = Codec.fingerprint(args, codec_opts)

    tags =
      %{
        "workflow:fn" => fn_name,
        "workflow:invoke" => fn_name,
        "workflow:target" => state.worker_address,
        "workflow:args" => digest,
        "workflow:parent" => state.task_id,
        "workflow:compensation" => "true",
        "workflow:compensation-action" => action.action_id
      }
      |> maybe_put_compensation_tag(
        "workflow:compensation-idempotent",
        definition.idempotent
      )
      |> maybe_put_retry_tag(definition.retry)

    data = %{
      "timeoutAt" => Client.now_ms(state.client) + 24 * 60 * 60 * 1_000,
      "param" =>
        Codec.encode(
          args,
          Codec.context_opts(state.client, promise_id: child_id, field: :param)
        ),
      "tags" => tags
    }

    case fence_create(state, child_id, data) do
      {:ok, response} ->
        case created_promise(response) do
          nil ->
            Client.get_promise(state.client, child_id)

          promise ->
            {:ok, promise}
        end

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp maybe_put_compensation_tag(tags, _key, nil), do: tags

  defp maybe_put_compensation_tag(tags, key, value) when is_boolean(value) do
    Map.put(tags, key, to_string(value))
  end

  defp maybe_put_compensation_tag(tags, _key, _value), do: tags

  defp maybe_put_retry_tag(tags, %RetryPolicy{} = retry) do
    Map.put(tags, "workflow:compensation-retry", RetryPolicy.to_json(retry))
  end

  defp maybe_put_retry_tag(tags, _retry), do: tags

  defp compensation_child_status(state, definition, promise) do
    if DurableNats.Wire.settled?(promise) do
      {:settled, compensation_observation(state, definition, promise)}
    else
      {:pending, promise.id}
    end
  end

  defp compensation_observation(state, definition, promise) do
    codec_opts =
      Codec.context_opts(state.client,
        promise_id: promise.id,
        field: :value,
        outcome: promise.state
      )

    interrupted = DurableNats.Journal.interrupted?(promise)

    marker_unknown =
      not interrupted and promise.state == "rejected" and
        not empty_compensation_value?(promise.value) and
        Compensation.unknown_value?(promise.value, codec_opts)

    unknown = interrupted or marker_unknown

    outcome =
      cond do
        promise.state == "resolved" -> "completed"
        unknown -> "unknown"
        true -> "failed"
      end

    decoded =
      if is_function(definition.evidence, 1) do
        decode_compensation_observation(state, promise)
      end

    evidence =
      cond do
        is_function(definition.evidence, 1) ->
          definition.evidence.(%{outcome: outcome, value: decoded, error: nil})

        is_binary(definition.evidence) ->
          definition.evidence

        marker_unknown ->
          Compensation.unknown_evidence(promise.value, codec_opts) ||
            "effect outcome is unknown"

        outcome == "unknown" ->
          "effect outcome is unknown"

        true ->
          nil
      end

    %{
      outcome: outcome,
      value: promise.value,
      evidence: evidence
    }
  end

  defp empty_compensation_value?(nil), do: true

  defp empty_compensation_value?(value) when is_map(value) do
    Wire.empty_value?(value)
  end

  defp empty_compensation_value?(_value), do: false

  defp decode_compensation_observation(state, promise) do
    cond do
      not protected?(state) ->
        try do
          decode_value(state, promise.id, :value, promise.value, promise.state)
        rescue
          _exception -> nil
        end

      promise.state in ["rejected_timedout", "rejected_canceled"] ->
        nil

      empty_compensation_value?(promise.value) ->
        nil

      true ->
        decode_value(state, promise.id, :value, promise.value, promise.state)
    end
  end

  defp report_action_outcomes(state, record, promise, settled, opts) do
    ordered =
      Enum.filter(settled, fn {_action, _definition, observation} ->
        observation.outcome == "completed"
      end) ++
        Enum.filter(settled, fn {_action, _definition, observation} ->
          observation.outcome == "unknown"
        end) ++
        Enum.filter(settled, fn {_action, _definition, observation} ->
          observation.outcome == "failed"
        end)

    Enum.reduce_while(ordered, {:ok, record, promise}, fn {action, definition, observation},
                                                          {:ok, _record, _promise} ->
      report_opts =
        [
          action_id: action.action_id,
          outcome: observation.outcome,
          evidence: observation.evidence,
          allowed_resolutions: definition.allowed_resolutions
        ]
        |> then(fn request ->
          if observation.outcome == "completed" do
            request
          else
            Keyword.put(request, :failure, %{
              child_id: action.compensation_child_id,
              value: observation.value
            })
          end
        end)

      case Compensation.report_action(
             state.client,
             state.task_id,
             compensation_request_opts(state, opts, report_opts)
           ) do
        {:ok, result} ->
          if result.record.outcome != nil or result.record.phase == "interrupted" or
               (result.record.intervention && result.record.intervention.status == "open") do
            {:halt, {:halt, result.record, result.promise}}
          else
            {:cont, {:ok, result.record, result.promise}}
          end

        {:error, _reason} = error ->
          {:halt, error}
      end
    end)
    |> case do
      {:ok, _record, _promise} = result -> result
      {:halt, record, promise} -> {:halt, record, promise}
      {:error, _reason} = error -> error
    end
  end

  defp compensation_batches(actions) do
    sorted = Enum.sort_by(actions, &{&1.order, &1.declaration_index})

    {batches, _consumed} =
      Enum.reduce(sorted, {[], MapSet.new()}, fn action, {batches, consumed} ->
        if MapSet.member?(consumed, action.action_id) do
          {batches, consumed}
        else
          batch =
            if action.group do
              Enum.filter(sorted, &(&1.group == action.group))
            else
              [action]
            end

          consumed =
            Enum.reduce(batch, consumed, &MapSet.put(&2, &1.action_id))

          {batches ++ [batch], consumed}
        end
      end)

    batches
  end

  defp finish_compensation(ctx, record, promise) do
    if record.outcome do
      Agent.update(ctx, &%{&1 | compensation_outcome: record.outcome})
    end

    result =
      %DurableNats.Compensation.Result{
        compensation: record,
        promise: promise,
        created: nil,
        record: record,
        root_promise: promise
      }

    {:ok, Compensation.run_result(result)}
  end

  defp recorded(ctx, kind, name, producer, producer_args) do
    ensure_active!(ctx)

    {:ok, value} =
      step(ctx, kind, name, Journal.fn_identity(name), nil, nil, fn state, child_id ->
        value = apply(producer, producer_args)
        record_value(state, child_id, name, value)
      end)

    value
  end

  defp generate_uuid do
    <<prefix::48, _version::4, middle::12, _variant::2, suffix::62>> =
      :crypto.strong_rand_bytes(16)

    <<a::binary-size(8), b::binary-size(4), c::binary-size(4), d::binary-size(4),
      e::binary-size(12)>> =
      Base.encode16(<<prefix::48, 4::4, middle::12, 2::2, suffix::62>>, case: :lower)

    "#{a}-#{b}-#{c}-#{d}-#{e}"
  end

  defp race_with_timeout_policy(ctx, branches, require_finite) do
    ensure_active!(ctx)
    state = Agent.get(ctx, & &1)

    capability_check =
      if state.mode == :replay, do: :ok, else: ensure_settlement_capability(state)

    fingerprint = fn args ->
      Codec.fingerprint(args, Codec.context_opts(state.client, []))
    end

    with :ok <- capability_check,
         {:ok, normalized} <-
           Race.normalize(branches, Client.now_ms(state.client), require_finite,
             fingerprint: fingerprint
           ) do
      execute_race(ctx, normalized)
    end
  end

  defp ensure_settlement_capability(state) do
    case capability_status(state) do
      {:known, true} ->
        :ok

      {:known, false} ->
        {:error, missing_race_capability(nil)}

      :unknown ->
        discover_race_capability(state)
    end
  end

  defp capability_status(state) do
    case state.capabilities do
      nil ->
        case state.client.capabilities do
          nil -> :unknown
          capabilities -> {:known, capability_present?(capabilities)}
        end

      capabilities ->
        {:known, capability_present?(capabilities)}
    end
  end

  defp capability_present?(%MapSet{} = capabilities),
    do: MapSet.member?(capabilities, Race.settlement_capability())

  defp capability_present?(capabilities) when is_map(capabilities),
    do: Map.get(capabilities, Race.settlement_capability()) == true

  defp capability_present?(_capabilities), do: false

  defp discover_race_capability(state) do
    case Client.engine_info(state.client) do
      {:ok, %EngineInfo{} = info} ->
        if capability_present?(info.capabilities) do
          :ok
        else
          {:error, missing_race_capability(info)}
        end

      {:error, %EngineIncompatibleError{} = error} ->
        {:error,
         %{
           error
           | missing_capabilities:
               MapSet.put(error.missing_capabilities, Race.settlement_capability())
         }}

      {:error, %EngineUnavailableError{} = error} ->
        raise DurableNats.TransientError,
          reason: {:engine_capability_discovery, Exception.message(error)}

      {:error, reason} ->
        if Client.infrastructure_error?(reason) do
          raise DurableNats.TransientError, reason: {:engine_capability_discovery, reason}
        else
          {:error, missing_race_capability(nil)}
        end
    end
  end

  defp missing_race_capability(engine_info) do
    %EngineIncompatibleError{
      message: "race requires engine capability #{Race.settlement_capability()}",
      missing_capabilities: MapSet.new([Race.settlement_capability()]),
      engine_info: engine_info,
      status: nil
    }
  end

  defp wait_deadline(opts, now_ms) do
    timeout_at = Keyword.get(opts, :timeout_at, :missing)
    timeout_ms = Keyword.get(opts, :timeout_ms, :missing)

    cond do
      timeout_at != :missing and timeout_ms != :missing ->
        {:error, :timed_wait_requires_exactly_one_deadline}

      timeout_at == :missing and timeout_ms == :missing ->
        {:error, :timed_wait_requires_exactly_one_deadline}

      timeout_at != :missing ->
        if is_integer(timeout_at) and timeout_at >= 0 and
             timeout_at < Race.max_timeout_at() do
          {:ok, timeout_at}
        else
          {:error, {:invalid_timeout_at, timeout_at}}
        end

      is_integer(timeout_ms) and timeout_ms >= 0 ->
        {:ok, min(now_ms + timeout_ms, Race.max_timeout_at() - 1)}

      is_float(timeout_ms) and timeout_ms >= 0 ->
        {:ok, min(now_ms + floor(timeout_ms), Race.max_timeout_at() - 1)}

      true ->
        {:error, {:invalid_timeout_ms, timeout_ms}}
    end
  end

  defp wait_branch(%ExternalWait{} = wait), do: {:ok, {:external, wait}}
  defp wait_branch(id) when is_binary(id), do: {:ok, {:external, id}}
  defp wait_branch(branch) when is_tuple(branch), do: {:ok, branch}
  defp wait_branch(branch), do: {:error, {:invalid_timed_wait_branch, branch}}

  defp execute_race(ctx, branches) do
    ensure_active!(ctx)
    {choice_id, choice_state} = claim_position(ctx)
    choice_identity = Journal.fn_identity(Race.choice_name())

    with {:ok, choice} <-
           claim_race_child(
             ctx,
             choice_state,
             choice_id,
             :race_choice,
             Race.choice_name(),
             choice_identity,
             nil,
             nil,
             choice_create_data(choice_state)
           ),
         {:ok, promises, external_ids} <- claim_race_branches(ctx, branches) do
      state = Agent.get(ctx, & &1)

      case decode_choice(choice_state, choice) do
        {:recorded, record} ->
          finish_recorded_race(ctx, state, choice, branches, promises, record)

        :unrecorded ->
          record_race_winner(ctx, state, choice, branches, promises, external_ids)
      end
    end
  end

  defp claim_position(ctx) do
    Agent.get_and_update(ctx, fn state ->
      child_id = "#{state.task_id}/#{state.seq}"
      {{child_id, state}, %{state | seq: state.seq + 1, last_child_id: child_id}}
    end)
  end

  defp choice_create_data(state) do
    %{
      "timeoutAt" => Race.max_timeout_at(),
      "param" => %{},
      "tags" => %{
        "workflow:scope" => "local",
        "workflow:branch" => state.task_id,
        "workflow:parent" => state.task_id,
        "workflow:fn" => Race.choice_name()
      }
    }
  end

  defp run_create_data(state, branch, child_id) do
    tags = %{
      "workflow:fn" => branch.fn_name,
      "workflow:target" => state.worker_address,
      "workflow:args" => branch.digest
    }

    tags =
      case Map.get(branch, :version) do
        nil -> tags
        version -> Map.put(tags, "workflow:fn-version", version)
      end

    %{
      "timeoutAt" => branch.timeout_at,
      "param" =>
        Codec.encode(
          branch.args,
          Codec.context_opts(state.client,
            promise_id: child_id,
            field: :param
          )
        ),
      "tags" => Map.put(tags, "workflow:parent", state.task_id)
    }
  end

  defp timer_create_data(state, branch) do
    %{
      "timeoutAt" => branch.timeout_at,
      "param" => %{},
      "tags" => %{
        "workflow:timer" => "true",
        "workflow:parent" => state.task_id
      }
    }
  end

  defp claim_race_branches(ctx, branches) do
    branches
    |> Enum.reduce_while({:ok, [], []}, fn branch, {:ok, promises, external_ids} ->
      case claim_race_branch(ctx, branch) do
        {:ok, promise, external_id} ->
          {:cont,
           {:ok, [promise | promises],
            if(external_id, do: [external_id | external_ids], else: external_ids)}}

        {:error, reason} ->
          {:halt, {:error, reason}}
      end
    end)
    |> case do
      {:ok, promises, external_ids} ->
        {:ok, Enum.reverse(promises), Enum.reverse(external_ids)}

      {:error, _reason} = error ->
        error
    end
  end

  defp claim_race_branch(ctx, %{kind: :run} = branch) do
    {child_id, state} = claim_position(ctx)

    {:ok, promise} =
      claim_race_child(
        ctx,
        state,
        child_id,
        :run,
        branch.fn_name,
        Journal.fn_identity(branch.fn_name),
        branch.digest,
        {branch.args, Codec.context_opts(state.client, [])},
        run_create_data(state, branch, child_id)
      )

    {:ok, promise, nil}
  end

  defp claim_race_branch(ctx, %{kind: :timer} = branch) do
    {child_id, state} = claim_position(ctx)

    {:ok, promise} =
      claim_race_child(
        ctx,
        state,
        child_id,
        :sleep,
        nil,
        Journal.timer_identity(),
        nil,
        nil,
        timer_create_data(state, branch)
      )

    {:ok, promise, nil}
  end

  defp claim_race_branch(ctx, %{kind: :external} = branch) do
    state = Agent.get(ctx, & &1)

    case claim_race_external(ctx, state, branch.wait) do
      {:ok, promise} -> {:ok, promise, branch.wait.id}
      {:error, _reason} = error -> error
    end
  end

  defp claim_race_child(
         ctx,
         state,
         child_id,
         kind,
         name,
         identity,
         digest,
         verification,
         create_data
       ) do
    call = %{seq: state.seq, child_id: child_id, kind: kind, name: name}

    case Map.fetch(state.journal, child_id) do
      {:ok, promise} ->
        verify!(child_id, promise, identity, digest, verification)
        record(ctx, Map.put(call, :outcome, record_outcome(state, promise)))
        {:ok, promise}

      :error ->
        record(ctx, Map.put(call, :outcome, :missing))

        if state.mode == :replay do
          raise Replay.Halt, reason: {:new_effect, call}
        end

        case fence_create(state, child_id, create_data) do
          {:ok, resp} ->
            verify_created({:ok, resp}, child_id, identity, digest, verification)

            case created_promise(resp) do
              nil ->
                case Client.get_promise(state.client, child_id) do
                  {:ok, promise} -> {:ok, promise}
                  {:error, reason} -> refused!(reason, child_id, :race_branch_create)
                end

              promise ->
                {:ok, promise}
            end

          {:error, %PayloadTooLargeError{} = error} ->
            {:error, error}

          {:error, reason} ->
            refused!(reason, child_id, :race_branch_create)
        end
    end
  end

  defp claim_race_external(ctx, state, %ExternalWait{} = wait) do
    call = %{seq: state.seq, child_id: wait.id, kind: :external, name: wait.id}

    case Client.get_promise(state.client, wait.id) do
      {:ok, promise} ->
        read_race_external(ctx, state, call, wait, promise)

      {:error, {404, _, _}} ->
        if state.mode == :replay do
          record(ctx, Map.put(call, :outcome, :missing))
          raise Replay.Halt, reason: {:new_effect, call}
        end

        case fence_create(state, wait.id, ExternalWait.create_request(wait)) do
          {:ok, resp} ->
            case created_promise(resp) do
              nil ->
                case Client.get_promise(state.client, wait.id) do
                  {:ok, promise} -> read_race_external(ctx, state, call, wait, promise)
                  {:error, reason} -> refused!(reason, wait.id, :race_external_create)
                end

              promise ->
                read_race_external(ctx, state, call, wait, promise)
            end

          {:error, %PayloadTooLargeError{} = error} ->
            {:error, error}

          {:error, reason} ->
            refused!(reason, wait.id, :race_external_create)
        end

      {:error, reason} ->
        refused!(reason, wait.id, :race_external_read)
    end
  end

  defp read_race_external(ctx, state, call, %ExternalWait{} = wait, promise) do
    if ExternalWait.external?(promise) do
      record(ctx, Map.put(call, :outcome, record_outcome(state, promise)))
      {:ok, promise}
    else
      record(ctx, Map.put(call, :outcome, {:error, :not_external}))
      {:error, %ExternalWait.NotExternalError{id: wait.id}}
    end
  end

  defp record_outcome(state, promise) do
    if Wire.settled?(promise) do
      value = decode_value(state, promise.id, :value, promise.value, promise.state)
      {if(promise.state == "resolved", do: :resolved, else: :rejected), value}
    else
      :pending
    end
  end

  defp decode_choice(state, choice) do
    cond do
      not Wire.settled?(choice) ->
        :unrecorded

      choice.state == "resolved" ->
        {:recorded, decode_race_choice!(state, choice)}

      true ->
        raise NondeterminismError,
          kind: :choice,
          child_id: choice.id,
          expected: "a resolved race choice",
          found: choice.state
    end
  end

  defp decode_race_choice!(state, promise) do
    value = decode_value(state, promise.id, :value, promise.value, promise.state)

    valid? =
      is_map(value) and value["v"] == 1 and is_integer(value["index"]) and
        value["index"] >= 0 and is_binary(value["promiseId"]) and
        value["promiseId"] != "" and is_list(value["externalIds"]) and
        Enum.all?(value["externalIds"], &is_binary/1)

    if valid? do
      %{
        index: value["index"],
        promise_id: value["promiseId"],
        external_ids: value["externalIds"]
      }
    else
      raise NondeterminismError,
        kind: :choice,
        child_id: promise.id,
        expected: "a valid race choice record",
        found: inspect(value)
    end
  end

  defp finish_recorded_race(_ctx, state, choice, branches, promises, record) do
    record = validate_choice_index!(choice, record, length(branches))
    validate_external_ids!(choice, record, external_branch_ids(branches))
    winner = Enum.at(promises, record.index)
    validate_choice_winner!(choice, record, winner)
    cleanup_losing_timers(state, branches, promises, record.index)
    race_outcome(state, Enum.at(branches, record.index), winner)
  end

  defp record_race_winner(ctx, state, choice, branches, promises, external_ids) do
    if state.mode == :replay do
      raise Replay.Halt, reason: {:frontier, choice.id}
    end

    case select_settlement_winner(promises) do
      nil ->
        raise SuspendError,
          child_id: choice.id,
          child_ids: Enum.map(promises, & &1.id)

      {index, winner} ->
        record = %{
          "v" => 1,
          "index" => index,
          "promiseId" => winner.id,
          "externalIds" => external_ids
        }

        stored = settle_race_choice(state, choice.id, record)
        stored_record = decode_race_choice!(state, stored)

        stored_record =
          validate_choice_index!(stored, stored_record, length(branches))

        validate_external_ids!(stored, stored_record, external_ids)
        recorded_winner = Enum.at(promises, stored_record.index)
        validate_choice_winner!(stored, stored_record, recorded_winner)

        cleanup_losing_timers(
          Agent.get(ctx, & &1),
          branches,
          promises,
          stored_record.index
        )

        race_outcome(state, Enum.at(branches, stored_record.index), recorded_winner)
    end
  end

  defp validate_choice_index!(choice, record, branch_count) do
    if record.index < branch_count do
      record
    else
      raise NondeterminismError,
        kind: :choice,
        child_id: choice.id,
        expected: "a branch index below #{branch_count}",
        found: record.index
    end
  end

  defp validate_choice_winner!(choice, record, nil) do
    raise NondeterminismError,
      kind: :choice,
      child_id: choice.id,
      expected: "a recorded winner among the race branches",
      found: record.promise_id
  end

  defp validate_choice_winner!(choice, record, winner) do
    if winner.id == record.promise_id and Wire.settled?(winner) do
      :ok
    else
      raise NondeterminismError,
        kind: :choice,
        child_id: choice.id,
        expected: "#{record.promise_id} to be settled at index #{record.index}",
        found: "#{winner.id} is #{winner.state}"
    end
  end

  defp external_branch_ids(branches) do
    for %{kind: :external, wait: %ExternalWait{id: id}} <- branches, do: id
  end

  defp validate_external_ids!(choice, record, external_ids) do
    if record.external_ids == external_ids do
      :ok
    else
      raise NondeterminismError,
        kind: :choice,
        child_id: choice.id,
        expected: inspect(external_ids),
        found: inspect(record.external_ids)
    end
  end

  defp select_settlement_winner(promises) do
    Enum.with_index(promises)
    |> Enum.reduce({nil, nil}, fn {promise, index}, best ->
      cond do
        not Wire.settled?(promise) ->
          best

        true ->
          case Map.get(promise, :settlementSeq) do
            nil ->
              raise EngineIncompatibleError,
                message: "race requires engine capability #{Race.settlement_capability()}"

            sequence ->
              case best do
                {nil, nil} ->
                  {{index, promise}, sequence}

                {_winner, best_sequence} when sequence < best_sequence ->
                  {{index, promise}, sequence}

                _ ->
                  best
              end
          end
      end
    end)
    |> case do
      {nil, nil} -> nil
      {winner, _sequence} -> winner
    end
  end

  defp settle_race_choice(state, choice_id, record) do
    value =
      Codec.encode(
        record,
        Codec.context_opts(state.client,
          promise_id: choice_id,
          field: :value,
          outcome: "resolved"
        )
      )

    data = %{
      "id" => choice_id,
      "state" => "resolved",
      "value" => value
    }

    case fence(state, "promise.settle", data) do
      {:ok, resp} ->
        case created_promise(resp) do
          nil ->
            case Client.get_promise(state.client, choice_id) do
              {:ok, promise} -> promise
              {:error, reason} -> refused!(reason, choice_id, :race_choice_write)
            end

          promise ->
            promise
        end

      {:error, reason} ->
        refused!(reason, choice_id, :race_choice_write)
    end
  end

  defp cleanup_losing_timers(%{mode: :replay}, _branches, _promises, _winner_index), do: :ok

  defp cleanup_losing_timers(state, branches, promises, winner_index) do
    branches
    |> Enum.zip(promises)
    |> Enum.each(fn {branch, promise} ->
      if branch.kind == :timer and branch.index != winner_index and
           promise.state == "pending" do
        case fence(state, "promise.settle", %{
               "id" => promise.id,
               "state" => "resolved",
               "value" => %{}
             }) do
          {:ok, _resp} -> :ok
          {:error, reason} -> refused!(reason, promise.id, :race_timer_cleanup)
        end
      end
    end)
  end

  defp race_outcome(state, %{kind: :run} = branch, promise) do
    value = decode_value(state, promise.id, :value, promise.value, promise.state)

    cond do
      Journal.interrupted?(promise) ->
        {:error, %InterruptedError{child_id: promise.id}}

      promise.state == "resolved" ->
        {:ok, %Race.Result{index: branch.index, promise_id: promise.id, value: value}}

      true ->
        {:error,
         %ChildRejectedError{
           child_id: promise.id,
           state: promise.state,
           reason: value,
           summary: child_error_summary(state, value)
         }}
    end
  end

  defp race_outcome(state, %{kind: :timer} = branch, promise) do
    if promise.state == "resolved" do
      {:ok, %Race.Result{index: branch.index, promise_id: promise.id, value: nil}}
    else
      reason = decode_value(state, promise.id, :value, promise.value, promise.state)

      {:error,
       %ChildRejectedError{
         child_id: promise.id,
         state: promise.state,
         reason: reason,
         summary: child_error_summary(state, reason)
       }}
    end
  end

  defp race_outcome(state, %{kind: :external} = branch, promise) do
    value = decode_value(state, promise.id, :value, promise.value, promise.state)

    if promise.state == "resolved" do
      {:ok, %Race.Result{index: branch.index, promise_id: promise.id, value: value}}
    else
      {:error,
       %ExternalWait.RejectedError{
         id: promise.id,
         state: promise.state,
         reason: value
       }}
    end
  end

  defp record_value(state, child_id, name, value) do
    param = encode_value(state, child_id, :param, value)

    if protected?(state) do
      with {:ok, resp} <-
             fence_create(state, child_id, %{
               "timeoutAt" => @max_i64,
               "param" => param,
               "tags" => %{
                 "workflow:fn" => name,
                 "workflow:parent" => state.task_id
               }
             }),
           :ok <- verify_created({:ok, resp}, child_id, Journal.fn_identity(name), nil, nil),
           retained <- retained_value(state, child_id, resp, value) do
        settle_retained(
          state,
          child_id,
          encode_value(state, child_id, :value, retained, outcome: "resolved")
        )
      else
        {:error, reason} -> refused!(reason, child_id, :recorded_write)
      end
    else
      with {:ok, resp} <-
             fence_create(state, child_id, %{
               "timeoutAt" => @max_i64,
               "param" => param,
               "tags" => %{
                 "workflow:fn" => name,
                 "workflow:parent" => state.task_id
               }
             }),
           :ok <- verify_created({:ok, resp}, child_id, Journal.fn_identity(name), nil, nil),
           {:ok, retained} <- retained_param(resp, param) do
        settle_retained(state, child_id, retained)
      else
        {:error, reason} -> refused!(reason, child_id, :recorded_write)
      end
    end
  end

  defp retained_param(resp, fallback) do
    case created_promise(resp) do
      nil -> {:ok, fallback}
      promise -> {:ok, promise.param}
    end
  end

  defp retained_value(state, child_id, resp, fallback) do
    case created_promise(resp) do
      nil -> fallback
      promise -> decode_value(state, child_id, :param, promise.param, nil)
    end
  end

  defp settle_retained(state, child_id, encoded) do
    case settle_recorded(state, child_id, encoded) do
      {:ok, resp} -> {:ok, settled_value(state, child_id, resp, encoded)}
      {:error, reason} -> refused!(reason, child_id, :recorded_write)
    end
  end

  defp settled_value(state, child_id, resp, fallback) do
    case created_promise(resp) do
      %{state: value_state, value: value} when value_state in ["resolved", "rejected"] ->
        decode_value(state, child_id, :value, value, value_state)

      _ ->
        decode_value(state, child_id, :value, fallback, "resolved")
    end
  end

  defp settle_recorded(state, child_id, encoded) do
    fence(state, "promise.settle", %{"id" => child_id, "state" => "resolved", "value" => encoded})
  end

  defp finish_recorded(ctx, state, call, promise) do
    fallback = decode_value(state, call.child_id, :param, promise.param, nil)

    value =
      case state.mode do
        :replay ->
          fallback

        :live ->
          {:ok, settled} =
            if protected?(state) do
              encoded =
                encode_value(state, call.child_id, :value, fallback, outcome: "resolved")

              settle_retained(state, call.child_id, encoded)
            else
              settle_retained(state, call.child_id, promise.param)
            end

          settled
      end

    record(ctx, Map.put(call, :outcome, {:resolved, value}))
    {:ok, value}
  end

  @doc false
  @spec aborted(t()) :: Exception.t() | nil
  def aborted(ctx), do: Agent.get(ctx, & &1.aborted)

  defp aborting(ctx, fun) do
    fun.()
  rescue
    e in [DurableNats.TransientError, DurableNats.LeaseLostError] ->
      Agent.update(ctx, &%{&1 | aborted: &1.aborted || e})
      reraise e, __STACKTRACE__
  end

  @doc false
  @spec unconsumed(t()) :: Exception.t() | nil
  def unconsumed(ctx) do
    state = Agent.get(ctx, & &1)

    if state.seq < state.journal_size do
      child_id = "#{state.task_id}/#{state.seq}"

      %NondeterminismError{
        kind: :unconsumed,
        child_id: child_id,
        expected: Journal.identity(state.journal[child_id]),
        found: "returned"
      }
    end
  end

  defp step(ctx, kind, name, identity, digest, verification, create) do
    {child_id, state} =
      Agent.get_and_update(ctx, fn s ->
        child_id = "#{s.task_id}/#{s.seq}"
        replayed = s.replay_tracking and replay_step?(s.journal, child_id, kind)
        next = %{s | seq: s.seq + 1, last_child_id: child_id}
        next = if replayed, do: %{next | replayed_steps: next.replayed_steps + 1}, else: next
        {{child_id, s}, next}
      end)

    seq = state.seq
    call = %{seq: seq, child_id: child_id, kind: kind, name: name}

    case Map.fetch(state.journal, child_id) do
      :error ->
        record(ctx, Map.put(call, :outcome, :missing))
        if state.mode == :replay, do: raise(Replay.Halt, reason: {:new_effect, call})
        aborting(ctx, fn -> create.(state, child_id) end)

      {:ok, promise} ->
        verify!(child_id, promise, identity, digest, verification)
        aborting(ctx, fn -> existing(ctx, state, call, promise) end)
    end
  end

  defp replay_step?(journal, child_id, kind) do
    case Map.fetch(journal, child_id) do
      {:ok, promise} -> kind in [:now, :random, :uuid] or DurableNats.Wire.settled?(promise)
      :error -> false
    end
  end

  defp existing(ctx, state, call, promise) do
    cond do
      call.kind in [:now, :random, :uuid] and not DurableNats.Wire.settled?(promise) ->
        finish_recorded(ctx, state, call, promise)

      not DurableNats.Wire.settled?(promise) ->
        record(ctx, Map.put(call, :outcome, :pending))

        if state.mode == :replay,
          do: raise(Replay.Halt, reason: {:frontier, call.child_id}),
          else: raise(SuspendError, child_id: call.child_id)

      Journal.interrupted?(promise) ->
        record(ctx, Map.put(call, :outcome, :interrupted))
        {:error, %InterruptedError{child_id: call.child_id}}

      true ->
        value = decode_value(state, call.child_id, :value, promise.value, promise.state)

        record(
          ctx,
          Map.put(
            call,
            :outcome,
            {if(promise.state == "resolved", do: :resolved, else: :rejected), value}
          )
        )

        cond do
          call.kind == :sleep ->
            {:ok, nil}

          call.kind == :run and
              promise.state in ["rejected", "rejected_timedout", "rejected_canceled"] ->
            {:error,
             %ChildRejectedError{
               child_id: call.child_id,
               state: promise.state,
               reason: value,
               summary: child_error_summary(state, value)
             }}

          true ->
            {:ok, value}
        end
    end
  end

  defp await_external(ctx, %ExternalWait{} = wait) do
    ensure_active!(ctx)
    state = Agent.get(ctx, & &1)
    call = %{seq: state.seq, child_id: wait.id, kind: :external, name: wait.id}

    case Client.get_promise(state.client, wait.id) do
      {:ok, promise} ->
        read_external(ctx, state, call, wait, promise)

      {:error, {404, _, _}} ->
        create_external(ctx, state, call, wait)

      {:error, reason} ->
        refused!(reason, wait.id, :external_read)
    end
  end

  defp create_external(ctx, state, call, %ExternalWait{} = wait) do
    if state.mode == :replay do
      record(ctx, Map.put(call, :outcome, :missing))
      raise Replay.Halt, reason: {:new_effect, call}
    else
      case fence_create(state, wait.id, ExternalWait.create_request(wait)) do
        {:error, %PayloadTooLargeError{} = error} ->
          {:error, error}

        {:error, reason} ->
          refused!(reason, wait.id, :fence)

        {:ok, resp} ->
          case created_promise(resp) do
            nil ->
              case Client.get_promise(state.client, wait.id) do
                {:ok, promise} -> read_external(ctx, state, call, wait, promise)
                {:error, reason} -> refused!(reason, wait.id, :external_create)
              end

            promise ->
              read_external(ctx, state, call, wait, promise)
          end
      end
    end
  end

  defp created_promise(resp) do
    case get_in(resp, [:data, :action, :data, :promise]) do
      %{tags: _} = promise -> promise
      %{"tags" => _} = promise -> DurableNats.Wire.normalize_promise(promise)
      _ -> nil
    end
  end

  defp read_external(ctx, state, call, %ExternalWait{} = wait, promise) do
    cond do
      not ExternalWait.external?(promise) ->
        record(ctx, Map.put(call, :outcome, {:error, :not_external}))
        {:error, %ExternalWait.NotExternalError{id: wait.id}}

      not DurableNats.Wire.settled?(promise) ->
        record(ctx, Map.put(call, :outcome, :pending))

        if state.mode == :replay do
          raise Replay.Halt, reason: {:frontier, wait.id}
        else
          raise SuspendError, child_id: wait.id
        end

      true ->
        value = decode_value(state, wait.id, :value, promise.value, promise.state)
        outcome = if promise.state == "resolved", do: :resolved, else: :rejected
        record(ctx, Map.put(call, :outcome, {outcome, value}))

        if promise.state == "resolved" do
          {:ok, value}
        else
          {:error,
           %ExternalWait.RejectedError{
             id: wait.id,
             state: promise.state,
             reason: value
           }}
        end
    end
  end

  defp record(ctx, call) do
    Agent.update(ctx, fn s ->
      if s.mode == :replay, do: %{s | calls: [call | s.calls]}, else: s
    end)
  end

  defp verify!(child_id, promise, identity, digest, verification) do
    verify_identity!(child_id, promise, identity)
    verify_args!(child_id, promise, digest, verification)
  end

  defp verify_args!(_child_id, _promise, nil, _verification), do: :ok

  defp verify_args!(child_id, promise, found, verification) do
    case Journal.args_digest(promise) do
      nil ->
        :ok

      recorded ->
        case verify_recorded_args(recorded, found, verification) do
          :ok ->
            :ok

          {:mismatch, actual} ->
            raise NondeterminismError,
              kind: :args,
              child_id: child_id,
              expected: recorded,
              found: actual
        end
    end
  end

  defp verify_recorded_args(recorded, _found, {arguments, opts}) do
    if Codec.verify_fingerprint(recorded, arguments, opts) do
      :ok
    else
      {:mismatch, Codec.fingerprint(arguments, opts)}
    end
  end

  defp verify_recorded_args(recorded, found, nil) do
    if recorded == found, do: :ok, else: {:mismatch, found}
  end

  defp verify_identity!(child_id, promise, found) do
    case Journal.identity(promise) do
      nil -> :ok
      ^found -> :ok
      expected -> raise NondeterminismError, child_id: child_id, expected: expected, found: found
    end
  end

  defp fence_and_suspend(state, child_id, fn_name, args, digest, version, verification) do
    tags = %{
      "workflow:fn" => fn_name,
      "workflow:target" => state.worker_address,
      "workflow:args" => digest,
      "workflow:parent" => state.task_id
    }

    tags =
      case version do
        nil -> tags
        version -> Map.put(tags, "workflow:fn-version", version)
      end

    case fence_create(state, child_id, %{
           "timeoutAt" => Client.now_ms(state.client) + 24 * 60 * 60 * 1_000,
           "param" =>
             Codec.encode(
               args,
               Codec.context_opts(state.client, promise_id: child_id, field: :param)
             ),
           "tags" => tags
         }) do
      {:error, %PayloadTooLargeError{} = error} ->
        {:error, error}

      {:error, reason} ->
        refused!(reason, child_id, :fence)

      {:ok, resp} ->
        verify_created(
          {:ok, resp},
          child_id,
          Journal.fn_identity(fn_name),
          digest,
          verification
        )

        raise SuspendError, child_id: child_id
    end
  end

  defp fence_timer_and_suspend(state, child_id, ms) do
    case fence_create(state, child_id, %{
           "timeoutAt" => Client.now_ms(state.client) + ms,
           "param" => %{},
           "tags" => %{
             "workflow:timer" => "true",
             "workflow:parent" => state.task_id
           }
         }) do
      {:error, %PayloadTooLargeError{} = error} ->
        {:error, error}

      {:error, reason} ->
        refused!(reason, child_id, :fence)

      {:ok, resp} ->
        verify_created({:ok, resp}, child_id, Journal.timer_identity(), nil, nil)
        raise SuspendError, child_id: child_id
    end
  end

  defp refused!(reason, child_id, operation) do
    case reason do
      %DurableNats.RunCanceledError{} ->
        raise reason

      %DurableNats.ParentCanceledError{} ->
        raise reason

      _ ->
        cond do
          Client.infrastructure_error?(reason) ->
            raise DurableNats.TransientError, reason: {operation, child_id, reason}

          Client.lease_lost?(reason) ->
            raise DurableNats.LeaseLostError, child_id: child_id, reason: reason

          true ->
            raise DurableNats.RequestError, child_id: child_id, reason: reason
        end
    end
  end

  defp verify_created({:ok, resp}, child_id, identity, digest, verification) do
    case get_in(resp, [:data, :action, :data, :promise]) do
      %{tags: _} = promise ->
        verify!(child_id, promise, identity, digest, verification)

      %{"tags" => _} = promise ->
        verify!(
          child_id,
          DurableNats.Wire.normalize_promise(promise),
          identity,
          digest,
          verification
        )

      _ ->
        :ok
    end
  end

  defp fence_create(state, child_id, data) do
    fence(state, "promise.create", Map.put(data, "id", child_id))
  end

  defp fence(state, kind, data) do
    ensure_active_state!(state)

    validate_action_tags!(state, kind, data)

    result =
      state.client
      |> Client.raw_request("task.fence", %{
        "id" => state.task_id,
        "version" => state.task_version,
        "action" => %{"kind" => kind, "data" => data}
      })
      |> refuse_inner(kind)

    case result do
      {:error, reason} ->
        if Client.lease_lost?(reason) do
          Observer.discover(Map.get(state, :cancellation))
        end

        case Cancellation.Error.parent_canceled(reason, data) do
          %DurableNats.ParentCanceledError{} = error ->
            Observer.observe_parent(Map.get(state, :cancellation), error.parent_id)
            {:error, error}

          _ ->
            {:error, reason}
        end

      other ->
        other
    end
  end

  defp validate_action_tags!(state, "promise.create", data) do
    Codec.validate_tags(
      Map.get(data, "tags", Map.get(data, :tags)),
      Codec.context_opts(state.client, [])
    )
  end

  defp validate_action_tags!(_state, _kind, _data), do: :ok

  defp refuse_inner({:ok, resp}, kind) do
    case get_in(resp, [:data, :action, :head, :status]) do
      status when is_integer(status) and status >= 400 -> {:error, {status, kind, resp.data}}
      _ -> {:ok, resp}
    end
  end

  defp refuse_inner(error, _kind), do: error

  defp marker_id(state, change_id), do: "#{state.task_id}/version/#{change_id}"

  defp decide_version(state, change_id, latest) do
    marker = marker_id(state, change_id)

    case read_marker(state, marker) do
      {:resolved, stored} ->
        stored

      {:pending, stored} ->
        if state.mode == :live, do: settle_version(state, marker, stored)
        stored

      :absent ->
        decided = if state.seq < state.journal_size, do: 0, else: latest
        if state.mode == :live, do: persist_version(state, change_id, marker, decided)
        decided
    end
  end

  defp read_marker(state, marker) do
    case Map.fetch(state.journal, marker) do
      {:ok, promise} -> resolved_marker(state, promise)
      :error -> fetch_marker(state, marker)
    end
  end

  defp fetch_marker(state, marker) do
    case Client.get_promise(state.client, marker) do
      {:ok, promise} ->
        resolved_marker(state, promise)

      {:error, {404, _, _}} ->
        :absent

      {:error, reason} ->
        refused!(reason, marker, :version_marker_read)
    end
  end

  defp resolved_marker(state, %{id: id, state: "resolved", value: value}) do
    case decode_value(state, id, :value, value, "resolved") do
      stored when is_integer(stored) -> {:resolved, stored}
      _ -> :absent
    end
  end

  defp resolved_marker(state, %{id: id, state: "pending", param: param}) do
    case decode_value(state, id, :param, param, nil) do
      stored when is_integer(stored) -> {:pending, stored}
      _ -> :absent
    end
  end

  defp resolved_marker(_state, _), do: :absent

  defp persist_version(state, change_id, marker, decided) do
    with {:ok, _} <-
           fence(state, "promise.create", %{
             "id" => marker,
             "timeoutAt" => @max_i64,
             "param" =>
               Codec.encode(
                 decided,
                 Codec.context_opts(state.client, promise_id: marker, field: :param)
               ),
             "tags" => %{"workflow:version" => change_id}
           }) do
      settle_version(state, marker, decided)
    else
      {:error, reason} -> refused!(reason, marker, :version_marker_write)
    end
  end

  defp encode_value(state, promise_id, field, value, extra \\ []) do
    Codec.encode(
      value,
      Codec.context_opts(
        state.client,
        Keyword.merge([promise_id: promise_id, field: field], extra)
      )
    )
  end

  defp decode_value(state, promise_id, field, value, outcome) do
    if protected?(state) and field in [:value, "value"] and
         Wire.lifecycle_settlement?(outcome, value) do
      nil
    else
      Codec.decode(
        value,
        Codec.context_opts(state.client,
          promise_id: promise_id,
          field: field,
          outcome: outcome
        )
      )
    end
  end

  defp protected?(state), do: not is_nil(state.client.payload_protection)

  defp child_error_summary(state, reason) do
    if protected?(state), do: ChildRejectedError.summary(reason), else: nil
  end

  defp settle_version(state, marker, decided) do
    case fence(state, "promise.settle", %{
           "id" => marker,
           "state" => "resolved",
           "value" =>
             Codec.encode(
               decided,
               Codec.context_opts(state.client,
                 promise_id: marker,
                 field: :value,
                 outcome: "resolved"
               )
             )
         }) do
      {:ok, _} ->
        :ok

      {:error, reason} ->
        refused!(reason, marker, :version_marker_write)
    end
  end

  defp cancellation_pid(ctx), do: Agent.get(ctx, & &1.cancellation)

  defp ensure_active!(ctx) do
    ctx
    |> cancellation_pid()
    |> Observer.ensure_active!()
  end

  defp ensure_active_state!(state) do
    Observer.ensure_active!(Map.get(state, :cancellation))
  end
end
