defmodule DurableNats.Cancellation.Observer do
  @moduledoc false

  use GenServer

  require Logger

  alias DurableNats.{
    AckConflictError,
    Cancellation,
    CleanupHookAlreadyRegisteredError,
    RunCanceledError
  }

  @unknown_effect_evidence "worker could not determine the effect"

  defstruct [
    :run_id,
    :lease_pid,
    :lease_version,
    :client,
    :supervisor,
    :cleanup_timeout_ms,
    :transport,
    :owner,
    :owner_monitor,
    :notice,
    :record,
    :parent_id,
    :hook,
    canceled: false,
    cleanup_started: false,
    cleanup_done: false,
    ack_started: false,
    ack_done: false,
    late_discovery_started: false,
    finished: false
  ]

  @type t :: pid()

  @spec start_link(keyword()) :: GenServer.on_start()
  def start_link(opts) when is_list(opts) do
    GenServer.start_link(__MODULE__, opts)
  end

  @spec start(keyword()) :: GenServer.on_start()
  def start(opts) when is_list(opts) do
    GenServer.start(__MODULE__, opts)
  end

  @spec snapshot(t() | nil) :: map()
  def snapshot(nil), do: %{canceled: false, notice: nil, record: nil, parent_id: nil}

  def snapshot(pid) when is_pid(pid) do
    GenServer.call(pid, :snapshot)
  catch
    :exit, _reason -> %{canceled: false, notice: nil, record: nil, parent_id: nil}
  end

  @spec canceled?(t() | nil) :: boolean()
  def canceled?(nil), do: false
  def canceled?(pid) when is_pid(pid), do: snapshot(pid).canceled

  @spec cancellation(t() | nil) :: Cancellation.Record.t() | Cancellation.Notice.t() | nil
  def cancellation(nil), do: nil

  def cancellation(pid) when is_pid(pid) do
    snapshot = snapshot(pid)
    snapshot.record || snapshot.notice
  end

  @spec parent_id(t() | nil) :: String.t() | nil
  def parent_id(nil), do: nil
  def parent_id(pid) when is_pid(pid), do: snapshot(pid).parent_id

  @spec run_canceled_error(t() | nil) :: RunCanceledError.t() | nil
  def run_canceled_error(nil), do: nil

  def run_canceled_error(pid) when is_pid(pid) do
    snapshot = snapshot(pid)

    if snapshot.canceled do
      %RunCanceledError{
        run_id: snapshot.run_id,
        parent_id: snapshot.parent_id,
        notice: snapshot.notice,
        cancellation: snapshot.record,
        record: snapshot.record
      }
    end
  end

  @spec ensure_active!(t() | nil) :: :ok
  def ensure_active!(pid) do
    case run_canceled_error(pid) do
      %RunCanceledError{} = error -> raise error
      nil -> :ok
    end
  end

  @spec observe_notice(t() | nil, map() | Cancellation.Notice.t()) :: :ok
  def observe_notice(nil, _notice), do: :ok

  def observe_notice(pid, notice) when is_pid(pid) do
    GenServer.call(pid, {:observe_notice, notice})
  catch
    :exit, _reason -> :ok
  end

  @spec observe_parent(t() | nil, String.t() | nil) :: :ok
  def observe_parent(nil, _parent), do: :ok

  def observe_parent(pid, parent) when is_pid(pid) do
    GenServer.call(pid, {:observe_parent, parent})
  catch
    :exit, _reason -> :ok
  end

  @spec observe_record(t() | nil, Cancellation.Record.t()) :: :ok
  def observe_record(nil, _record), do: :ok

  def observe_record(pid, record) when is_pid(pid) do
    GenServer.call(pid, {:observe_record, record})
  catch
    :exit, _reason -> :ok
  end

  @spec register_hook(t() | nil, function()) :: :ok | {:error, term()}
  def register_hook(nil, _hook), do: :ok

  def register_hook(pid, hook) when is_pid(pid) do
    GenServer.call(pid, {:register_hook, hook})
  catch
    :exit, _reason -> {:error, :observer_unavailable}
  end

  @spec discover(t() | nil) :: :observed | :not_observed
  def discover(nil), do: :not_observed

  def discover(pid) when is_pid(pid) do
    GenServer.call(pid, :late_discover, :infinity)
  catch
    :exit, _reason -> :not_observed
  end

  @spec finish(t() | nil) :: :ok
  def finish(nil), do: :ok

  def finish(pid) when is_pid(pid) do
    GenServer.cast(pid, :finish)
  end

  @impl true
  def init(opts) do
    owner = Keyword.fetch!(opts, :owner)

    state = %__MODULE__{
      run_id: Keyword.fetch!(opts, :run_id),
      lease_pid: Keyword.fetch!(opts, :lease_pid),
      lease_version: Keyword.fetch!(opts, :lease_version),
      client: Keyword.fetch!(opts, :client),
      supervisor: Keyword.fetch!(opts, :supervisor),
      cleanup_timeout_ms: Keyword.get(opts, :cleanup_timeout_ms, 10_000),
      transport: Keyword.get(opts, :transport, :connect),
      owner: owner,
      owner_monitor: Process.monitor(owner)
    }

    {:ok, state}
  end

  @impl true
  def handle_call(:snapshot, _from, state) do
    {:reply,
     %{
       run_id: state.run_id,
       canceled: state.canceled,
       notice: state.notice,
       record: state.record,
       parent_id: state.parent_id
     }, state}
  end

  def handle_call({:observe_notice, raw_notice}, _from, state) do
    notice =
      case raw_notice do
        %Cancellation.Notice{} -> raw_notice
        map when is_map(map) -> Cancellation.normalize_notice(map)
      end

    state =
      if notice.id == state.run_id and
           lease_matches?(notice.lease, state) do
        observe(state, notice, nil, nil)
      else
        state
      end

    {:reply, :ok, state}
  end

  def handle_call({:observe_parent, parent}, _from, state) do
    {:reply, :ok, observe(state, nil, nil, parent)}
  end

  def handle_call({:observe_record, record}, _from, state) do
    state =
      if record.winner == "canceled" and lease_matches?(record.lease, state) do
        observe(state, nil, record, nil)
      else
        state
      end

    {:reply, :ok, state}
  end

  def handle_call({:register_hook, hook}, _from, state) do
    cond do
      state.hook != nil ->
        {:reply, {:error, %CleanupHookAlreadyRegisteredError{run_id: state.run_id}}, state}

      not is_function(hook, 0) ->
        {:reply, {:error, {:invalid_cleanup_hook, hook}}, state}

      true ->
        {:reply, :ok, %{state | hook: hook}}
    end
  end

  def handle_call(:late_discover, _from, state) do
    {result, state} = late_discover(state)
    {:reply, result, state}
  end

  @impl true
  def handle_cast(:finish, state) do
    state = %{state | finished: true}
    stop_if_done(state)
  end

  def handle_cast(:ack_done, state) do
    stop_if_done(%{state | ack_done: true})
  end

  def handle_cast({:cleanup_result, outcome, effect}, state) do
    state
    |> complete_cleanup(outcome, effect)
    |> stop_if_done()
  end

  @impl true
  def handle_info({:DOWN, ref, :process, _pid, _reason}, %{owner_monitor: ref} = state) do
    stop_if_done(%{state | finished: true})
  end

  def handle_info(_message, state), do: {:noreply, state}

  defp observe(state, notice, record, parent) do
    if state.canceled do
      state
    else
      state = %{
        state
        | canceled: true,
          notice: notice || state.notice,
          record: record || state.record,
          parent_id: parent || state.parent_id || record_parent(record)
      }

      start_cleanup(state)
    end
  end

  defp record_parent(nil), do: nil

  defp record_parent(%Cancellation.Record{id: id, root_id: root_id}) do
    if root_id not in [nil, "", id], do: root_id, else: nil
  end

  defp start_cleanup(%{cleanup_started: true} = state), do: state

  defp start_cleanup(state) do
    state = %{state | cleanup_started: true}
    parent = self()
    hook = state.hook
    supervisor = state.supervisor
    timeout = state.cleanup_timeout_ms

    case Task.Supervisor.start_child(supervisor, fn ->
           {outcome, effect} = run_hook(supervisor, hook, timeout)
           GenServer.cast(parent, {:cleanup_result, outcome, effect})
         end) do
      {:ok, _pid} ->
        state

      {:error, reason} ->
        Logger.warning(
          "worker: cleanup task could not start run_id=#{state.run_id} reason=#{inspect(reason)}"
        )

        complete_cleanup(state, :failed, unknown_effect())
    end
  end

  defp run_hook(_supervisor, nil, _timeout), do: {:skipped, unknown_effect()}

  defp run_hook(supervisor, hook, timeout) do
    parent = self()
    result_ref = make_ref()

    case Task.Supervisor.start_child(supervisor, fn ->
           result =
             try do
               {:returned, hook.()}
             catch
               kind, reason -> {:failed, kind, reason}
             end

           send(parent, {result_ref, result})
         end) do
      {:ok, pid} ->
        monitor = Process.monitor(pid)

        receive do
          {^result_ref, {:returned, value}} ->
            Process.demonitor(monitor, [:flush])
            interpret_hook_result(value)

          {^result_ref, {:failed, kind, reason}} ->
            Process.demonitor(monitor, [:flush])
            {:failed, effect_from_failure("cleanup hook #{kind}: #{inspect(reason)}")}

          {:DOWN, ^monitor, :process, ^pid, reason} ->
            {:failed, effect_from_failure("cleanup hook exited: #{inspect(reason)}")}
        after
          timeout ->
            Process.demonitor(monitor, [:flush])
            Process.exit(pid, :kill)
            {:timed_out, unknown_effect()}
        end

      {:error, reason} ->
        {:failed, effect_from_failure("cleanup hook could not start: #{inspect(reason)}")}
    end
  end

  defp interpret_hook_result({:error, reason}) do
    {:failed, effect_from_failure("cleanup hook returned an error: #{inspect(reason)}")}
  end

  defp interpret_hook_result(:error) do
    {:failed, effect_from_failure("cleanup hook returned an error")}
  end

  defp interpret_hook_result({:ok, effect}) do
    {:completed, effect_from_value(effect)}
  end

  defp interpret_hook_result({certainty, evidence} = effect)
       when certainty in [:none, :completed, :unknown] and is_binary(evidence) do
    {:completed, effect}
  end

  defp interpret_hook_result({certainty, evidence} = effect)
       when certainty in ["none", "completed", "unknown"] and is_binary(evidence) do
    {:completed, effect}
  end

  defp interpret_hook_result(value) do
    {:completed, effect_from_value(value)}
  end

  defp effect_from_value({certainty, evidence})
       when certainty in [:none, :completed, :unknown] and is_binary(evidence) do
    {certainty, evidence}
  end

  defp effect_from_value({certainty, evidence})
       when certainty in ["none", "completed", "unknown"] and is_binary(evidence) do
    {String.to_atom(certainty), evidence}
  end

  defp effect_from_value(%{} = effect) do
    certainty = Map.get(effect, :certainty) || Map.get(effect, "certainty")
    evidence = Map.get(effect, :evidence) || Map.get(effect, "evidence")

    if certainty in [:none, :completed, :unknown, "none", "completed", "unknown"] and
         is_binary(evidence) do
      {certainty, evidence}
    else
      unknown_effect()
    end
  end

  defp effect_from_value(_value), do: unknown_effect()

  defp effect_from_failure(detail) do
    {:unknown, "worker could not determine the effect: #{detail}"}
  end

  defp unknown_effect, do: {:unknown, @unknown_effect_evidence}

  defp complete_cleanup(%{cleanup_done: true} = state, _outcome, _effect), do: state

  defp complete_cleanup(state, outcome, effect) do
    state = %{state | cleanup_done: true}
    start_ack(state, outcome, effect)
  end

  defp start_ack(%{ack_started: true} = state, _outcome, _effect), do: state

  defp start_ack(state, outcome, effect) do
    state = %{state | ack_started: true}
    parent = self()

    ack_fun = fn ->
      result =
        Cancellation.ack(
          state.client,
          state.run_id,
          state.lease_pid,
          state.lease_version,
          effect_for_ack(effect),
          outcome,
          transport: state.transport
        )

      case result do
        {:ok, _result} ->
          :ok

        {:error, %AckConflictError{} = error} ->
          Logger.warning(
            "worker: cancellation acknowledgement conflict run_id=#{state.run_id} reason=#{Exception.message(error)}"
          )

        {:error, reason} ->
          Logger.warning(
            "worker: cancellation acknowledgement failed run_id=#{state.run_id} reason=#{inspect(reason)}"
          )
      end

      GenServer.cast(parent, :ack_done)
    end

    case Task.Supervisor.start_child(state.supervisor, ack_fun) do
      {:ok, _pid} ->
        state

      {:error, reason} ->
        Logger.warning(
          "worker: cancellation acknowledgement could not start run_id=#{state.run_id} reason=#{inspect(reason)}"
        )

        %{state | ack_done: true}
    end
  end

  defp effect_for_ack({certainty, evidence}) do
    %Cancellation.Effect{certainty: to_string(certainty), evidence: evidence}
  end

  defp effect_for_ack(_effect),
    do: %Cancellation.Effect{certainty: "unknown", evidence: @unknown_effect_evidence}

  defp late_discover(%{late_discovery_started: true} = state), do: {:not_observed, state}
  defp late_discover(%{canceled: true} = state), do: {:not_observed, state}

  defp late_discover(state) do
    state = %{state | late_discovery_started: true}

    case Cancellation.get(state.client, state.run_id,
           transport: state.transport,
           retry: false
         ) do
      {:ok, %Cancellation.Result{cancellation: record}} ->
        if record.winner == "canceled" and lease_matches?(record.lease, state) do
          {:observed, observe(state, nil, record, nil)}
        else
          {:not_observed, state}
        end

      {:error, %DurableNats.CancellationNotFoundError{}} ->
        {:not_observed, state}

      {:error, reason} ->
        Logger.warning(
          "worker: late cancellation read failed run_id=#{state.run_id} reason=#{inspect(reason)}"
        )

        {:not_observed, state}
    end
  end

  defp lease_matches?(nil, _state), do: false

  defp lease_matches?(%Cancellation.Lease{} = lease, state) do
    lease.pid == state.lease_pid and lease.version == state.lease_version
  end

  defp lease_matches?(_lease, _state), do: false

  defp stop_if_done(%{ack_done: true, finished: true} = state), do: {:stop, :normal, state}

  defp stop_if_done(%{finished: true, cleanup_started: false} = state),
    do: {:stop, :normal, state}

  defp stop_if_done(%{finished: true, cleanup_done: true, ack_started: false} = state),
    do: {:stop, :normal, state}

  defp stop_if_done(state), do: {:noreply, state}
end
