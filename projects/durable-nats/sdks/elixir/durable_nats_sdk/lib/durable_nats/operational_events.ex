defmodule DurableNats.OperationalEvents do
  @moduledoc """
  Typed operational events emitted by a worker.

  Events carry bounded dimensions only. They never carry task identifiers,
  function names, arguments, results, or error messages. Observers receive
  events on a dedicated dispatcher process so they cannot apply backpressure
  to handlers.
  """

  @default_queue_capacity 1024
  @suspension_capacity 1024

  @pending 1
  @dropped 2
  @failed 3
  @accepting 4
  @in_flight 5

  @type handler_outcome ::
          :completed | :failed | :suspended | :released | :lost_ownership | :abandoned
  @type ownership_loss_reason :: :lease_conflict
  @type resume :: :immediate | :redelivery

  defmodule HandlerAdmitted do
    @moduledoc false
    defstruct []
    @type t :: %__MODULE__{}
  end

  defmodule HandlerFinished do
    @moduledoc false
    @enforce_keys [:outcome]
    defstruct [:outcome]
    @type t :: %__MODULE__{outcome: DurableNats.OperationalEvents.handler_outcome()}
  end

  defmodule ReplayPerformed do
    @moduledoc false
    @enforce_keys [:replayed_steps, :matched]
    defstruct [:replayed_steps, :matched]

    @type t :: %__MODULE__{
            replayed_steps: non_neg_integer(),
            matched: boolean()
          }
  end

  defmodule WaitLatency do
    @moduledoc false
    @enforce_keys [:wait_ms, :resume]
    defstruct [:wait_ms, :resume]

    @type t :: %__MODULE__{
            wait_ms: non_neg_integer(),
            resume: DurableNats.OperationalEvents.resume()
          }
  end

  defmodule OwnershipLost do
    @moduledoc false
    @enforce_keys [:reason]
    defstruct [:reason]
    @type t :: %__MODULE__{reason: DurableNats.OperationalEvents.ownership_loss_reason()}
  end

  @type event ::
          HandlerAdmitted.t()
          | HandlerFinished.t()
          | ReplayPerformed.t()
          | WaitLatency.t()
          | OwnershipLost.t()

  @type observer :: (event() -> term())

  @type dispatcher :: %{
          pid: pid(),
          dispatcher_table: :ets.tid(),
          monitor: reference(),
          counters: :atomics.ref(),
          capacity: pos_integer(),
          observers: [observer()],
          suspensions: :ets.tid()
        }

  @spec default_queue_capacity() :: pos_integer()
  def default_queue_capacity, do: @default_queue_capacity

  @spec suspension_capacity() :: pos_integer()
  def suspension_capacity, do: @suspension_capacity

  @spec handler_admitted() :: HandlerAdmitted.t()
  def handler_admitted, do: %HandlerAdmitted{}

  @spec handler_finished(handler_outcome()) :: HandlerFinished.t()
  def handler_finished(outcome)
      when outcome in [
             :completed,
             :failed,
             :suspended,
             :released,
             :lost_ownership,
             :abandoned
           ] do
    %HandlerFinished{outcome: outcome}
  end

  @spec replay_performed(non_neg_integer(), boolean()) :: ReplayPerformed.t()
  def replay_performed(replayed_steps, matched)
      when is_integer(replayed_steps) and replayed_steps >= 0 and is_boolean(matched) do
    %ReplayPerformed{replayed_steps: replayed_steps, matched: matched}
  end

  @spec wait_latency(non_neg_integer(), resume()) :: WaitLatency.t()
  def wait_latency(wait_ms, resume)
      when is_integer(wait_ms) and wait_ms >= 0 and resume in [:immediate, :redelivery] do
    %WaitLatency{wait_ms: wait_ms, resume: resume}
  end

  @spec ownership_lost(ownership_loss_reason()) :: OwnershipLost.t()
  def ownership_lost(reason) when reason in [:lease_conflict] do
    %OwnershipLost{reason: reason}
  end

  @spec name(event()) :: String.t()
  def name(%HandlerAdmitted{}), do: "handler_admitted"
  def name(%HandlerFinished{}), do: "handler_finished"
  def name(%ReplayPerformed{}), do: "replay_performed"
  def name(%WaitLatency{}), do: "wait_latency"
  def name(%OwnershipLost{}), do: "ownership_lost"

  @spec unit(event()) :: String.t()
  def unit(%WaitLatency{}), do: "ms"
  def unit(_event), do: "count"

  @spec fields(event()) :: [{String.t(), String.t()}]
  def fields(%HandlerAdmitted{}), do: []
  def fields(%HandlerFinished{outcome: outcome}), do: [{"outcome", Atom.to_string(outcome)}]

  def fields(%ReplayPerformed{replayed_steps: steps, matched: matched}) do
    [{"replayed_steps", Integer.to_string(steps)}, {"matched", Atom.to_string(matched)}]
  end

  def fields(%WaitLatency{wait_ms: wait_ms, resume: resume}) do
    [{"wait_ms", Integer.to_string(wait_ms)}, {"resume", Atom.to_string(resume)}]
  end

  def fields(%OwnershipLost{reason: reason}), do: [{"reason", Atom.to_string(reason)}]

  @spec render(event()) :: String.t()
  def render(event) do
    (["event=#{name(event)}", "unit=#{unit(event)}"] ++
       Enum.map(fields(event), fn {name, value} -> "#{name}=#{value}" end))
    |> Enum.join(" ")
  end

  @doc false
  @spec normalize_observers(term()) :: {:ok, [observer()] | nil} | {:error, term()}
  def normalize_observers(nil), do: {:ok, nil}

  def normalize_observers(observer) when is_function(observer, 1), do: {:ok, [observer]}

  def normalize_observers(observers) when is_list(observers) do
    if Enum.all?(observers, &is_function(&1, 1)) do
      case observers do
        [] -> {:ok, nil}
        _ -> {:ok, observers}
      end
    else
      {:error, {:invalid_operational_events, observers}}
    end
  end

  def normalize_observers(other), do: {:error, {:invalid_operational_events, other}}

  @doc false
  @spec new_counters() :: :atomics.ref()
  def new_counters do
    counters = :atomics.new(5, [])
    :atomics.put(counters, @accepting, 1)
    counters
  end

  @doc false
  @spec stats(:atomics.ref()) :: %{dropped: non_neg_integer(), failed: non_neg_integer()}
  def stats(counters) do
    %{
      dropped: :atomics.get(counters, @dropped),
      failed: :atomics.get(counters, @failed)
    }
  end

  @doc false
  @spec new_run_flags() :: :atomics.ref()
  def new_run_flags, do: :atomics.new(1, [])

  @doc false
  @spec claim_ownership_loss(:atomics.ref()) :: boolean()
  def claim_ownership_loss(flags) do
    :ok == :atomics.compare_exchange(flags, 1, 0, 1)
  end

  @doc false
  @spec ownership_loss_claimed?(:atomics.ref()) :: boolean()
  def ownership_loss_claimed?(flags), do: :atomics.get(flags, 1) == 1

  @doc false
  @spec start_dispatcher([observer()], :atomics.ref(), pos_integer()) :: pid()
  def start_dispatcher(observers, counters, _capacity) do
    spawn(fn -> loop(observers, counters) end)
  end

  @doc false
  @spec new_dispatcher_table(pid()) :: :ets.tid()
  def new_dispatcher_table(pid) do
    table =
      :ets.new(:durable_nats_worker_dispatcher, [
        :set,
        :public,
        read_concurrency: true,
        write_concurrency: true
      ])

    :ets.insert(table, {:dispatcher, pid})
    table
  end

  @doc false
  @spec update_dispatcher(:ets.tid(), pid()) :: :ok
  def update_dispatcher(table, pid) do
    :ets.insert(table, {:dispatcher, pid})
    :ok
  end

  defp dispatcher_pid(table) do
    :ets.lookup_element(table, :dispatcher, 2)
  catch
    :error, :badarg -> nil
  end

  @doc false
  @spec start_watchdog(pid(), pid()) :: pid()
  def start_watchdog(worker, dispatcher) do
    spawn(fn ->
      worker_ref = Process.monitor(worker)
      dispatcher_ref = Process.monitor(dispatcher)

      receive do
        {:DOWN, ^worker_ref, :process, ^worker, reason} ->
          if reason != :normal do
            Process.exit(dispatcher, :kill)
          end

        {:DOWN, ^dispatcher_ref, :process, ^dispatcher, _reason} ->
          :ok
      end
    end)
  end

  defp loop(observers, counters) do
    receive do
      {:operational_event, event} ->
        :atomics.put(counters, @in_flight, 1)
        failed = deliver(observers, event)
        if failed > 0, do: :atomics.add(counters, @failed, failed)
        :atomics.put(counters, @in_flight, 0)
        :atomics.sub(counters, @pending, 1)
        loop(observers, counters)
    end
  end

  defp deliver(observers, event) do
    Enum.reduce(observers, 0, fn observer, failures ->
      try do
        observer.(event)
        failures
      catch
        _kind, _reason -> failures + 1
      end
    end)
  end

  @doc false
  @spec emit_event(dispatcher(), event()) :: :ok | :dropped
  def emit_event(%{dispatcher_table: table, counters: counters, capacity: capacity}, event) do
    if :atomics.get(counters, @accepting) == 1 do
      case dispatcher_pid(table) do
        nil ->
          :atomics.add(counters, @dropped, 1)
          :dropped

        pid ->
          admit_or_drop(pid, counters, capacity, event)
      end
    else
      :atomics.add(counters, @dropped, 1)
      :dropped
    end
  end

  defp admit_or_drop(pid, counters, capacity, event) do
    if :atomics.add_get(counters, @pending, 1) <= capacity do
      send(pid, {:operational_event, event})
      :ok
    else
      :atomics.sub(counters, @pending, 1)
      :atomics.add(counters, @dropped, 1)
      :dropped
    end
  end

  @doc false
  defmacro emit(handle, event) do
    quote do
      case unquote(handle) do
        nil -> :ok
        handle -> DurableNats.OperationalEvents.emit_event(handle, unquote(event))
      end
    end
  end

  @doc false
  @spec shutdown(dispatcher()) :: :ok
  def shutdown(%{dispatcher_table: table, monitor: monitor, counters: counters}) do
    close_admission(counters)

    pending = :atomics.exchange(counters, @pending, 0)
    if pending > 0, do: :atomics.add(counters, @dropped, pending)

    pid = dispatcher_pid(table)

    if is_pid(pid) and Process.alive?(pid) do
      Process.exit(pid, :kill)
    end

    if is_reference(monitor) do
      Process.demonitor(monitor, [:flush])
    end

    :ets.delete(table)
    :ok
  end

  @doc false
  @spec in_flight?(:atomics.ref()) :: boolean()
  def in_flight?(counters), do: :atomics.get(counters, @in_flight) == 1

  @doc false
  @spec pending(:atomics.ref()) :: non_neg_integer()
  def pending(counters), do: :atomics.get(counters, @pending)

  @doc false
  @spec close_admission(:atomics.ref()) :: :ok
  def close_admission(counters) do
    :atomics.put(counters, @accepting, 0)
    :ok
  end

  @doc false
  @spec accepting?(:atomics.ref()) :: boolean()
  def accepting?(counters), do: :atomics.get(counters, @accepting) == 1

  @doc false
  @spec record_failures(:atomics.ref(), non_neg_integer()) :: :ok
  def record_failures(_counters, 0), do: :ok

  def record_failures(counters, count) when is_integer(count) and count > 0 do
    :atomics.add(counters, @failed, count)
    :ok
  end

  @doc false
  @spec reset_counters(:atomics.ref()) :: :ok
  def reset_counters(counters) do
    :atomics.put(counters, @pending, 0)
    :atomics.put(counters, @in_flight, 0)
    :ok
  end

  @doc false
  @spec new_suspension_table() :: :ets.tid()
  def new_suspension_table do
    :ets.new(:durable_nats_worker_suspensions, [
      :set,
      :public,
      read_concurrency: true,
      write_concurrency: true
    ])
  end

  @doc false
  @spec record_suspension(:ets.tid(), String.t(), non_neg_integer(), integer()) :: :ok
  def record_suspension(table, task_id, version, at_ms) do
    sequence = :erlang.unique_integer([:monotonic, :positive])
    :ets.insert(table, {task_id, version, at_ms, sequence})
    enforce_suspension_bound(table)
    :ok
  end

  defp enforce_suspension_bound(table) do
    if :ets.info(table, :size) > @suspension_capacity do
      case oldest_suspension(table) do
        nil ->
          :ok

        {task_id, _version, _at_ms, _sequence} ->
          :ets.delete(table, task_id)
          enforce_suspension_bound(table)
      end
    else
      :ok
    end
  end

  defp oldest_suspension(table) do
    :ets.foldl(
      fn {_task_id, _version, _at_ms, sequence} = entry, acc ->
        case acc do
          nil -> entry
          {_id, _v, _at, oldest} when oldest <= sequence -> acc
          _ -> entry
        end
      end,
      nil,
      table
    )
  end

  @doc false
  @spec take_suspension(:ets.tid(), String.t(), non_neg_integer()) :: integer() | nil
  def take_suspension(table, task_id, version) do
    case :ets.take(table, task_id) do
      [{^task_id, ^version, at_ms, _sequence}] -> at_ms
      _ -> nil
    end
  end

  @doc false
  @spec delete_suspension(:ets.tid(), String.t()) :: :ok
  def delete_suspension(table, task_id) do
    :ets.delete(table, task_id)
    :ok
  end

  @doc false
  @spec suspension_count(:ets.tid()) :: non_neg_integer()
  def suspension_count(table), do: :ets.info(table, :size)
end
