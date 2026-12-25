defmodule DurableNats.ActorWorker do
  @moduledoc """
  Poll a durable object's inbox and execute one invocation at a time.

  Each handler receives a context and JSON input. Return `{next_state, result}`,
  `{:error, :retry}` or `{:error, :terminal}`. Exceptions count as retries.
  After a retry, use `context.checkpoint_index` and `context.progress` to resume
  from the last acknowledged checkpoint. External effects need idempotency keys.
  """

  use GenServer

  alias DurableNats.{ActorClient, ActorInvocation, Client, Object, StopExit}
  alias DurableNats.Object.Wire

  @enforce_keys [:client, :transport, :definition, :lease_ms, :poll_ms]
  defstruct @enforce_keys

  @type t :: %__MODULE__{
          client: Client.t(),
          transport: :connect | :nats,
          definition: Object.t(),
          lease_ms: pos_integer(),
          poll_ms: pos_integer()
        }

  @type context :: %{
          coordinator: pid(),
          key: String.t(),
          invocation_id: String.t(),
          attempt: pos_integer(),
          state: term(),
          progress: term(),
          checkpoint_index: non_neg_integer(),
          steering: [term()],
          resume_value: term(),
          actor_client: ActorClient.t()
        }

  @doc """
  Configure a worker with `:name`, `:initial_state` and `:handlers`.
  Defaults to `:connect`, a 30 second lease and 50 ms between idle polls.
  """
  @spec new(Client.t(), keyword()) :: t()
  def new(client, opts) do
    opts =
      Keyword.validate!(opts, [
        :name,
        :initial_state,
        :handlers,
        transport: :connect,
        lease_ms: 30_000,
        poll_ms: 50
      ])

    definition = Object.new(Keyword.take(opts, [:name, :initial_state, :handlers]))
    ActorClient.check_client!(client, definition.name, opts[:transport])

    unless map_size(definition.handlers) > 0 and
             Enum.all?(definition.handlers, fn {_, fun} -> is_function(fun, 2) end),
           do: raise(ArgumentError, "actors require handlers accepting a context and input")

    unless opts[:lease_ms] in 1_000..300_000,
      do: raise(ArgumentError, "lease_ms must be an integer between 1000 and 300000")

    unless is_integer(opts[:poll_ms]) and opts[:poll_ms] > 0,
      do: raise(ArgumentError, "poll_ms must be a positive integer")

    %__MODULE__{
      client: client,
      definition: definition,
      transport: opts[:transport],
      lease_ms: opts[:lease_ms],
      poll_ms: opts[:poll_ms]
    }
  end

  @doc "Run one compatible invocation or return `{:ok, :idle}`."
  @spec run_once(t()) :: {:ok, ActorInvocation.t() | :idle} | {:error, term()}
  def run_once(%__MODULE__{} = worker) do
    {:ok, pid} = GenServer.start(__MODULE__, {worker, self()})
    GenServer.call(pid, :run_once, :infinity)
  end

  @doc "Poll continuously. Start multiple workers for concurrent keys."
  @spec start_link(t()) :: GenServer.on_start()
  def start_link(%__MODULE__{} = worker),
    do: GenServer.start_link(__MODULE__, {worker, :continuous})

  @doc """
  Stop polling and interrupt any active handler. Its lease will expire.

  Stopping is idempotent. It returns `:ok` when the worker has already exited
  or is exiting. Any other exit reason propagates.
  """
  @spec stop(pid()) :: :ok
  def stop(pid), do: StopExit.guard(fn -> GenServer.stop(pid) end)

  @doc """
  Atomically persist object state and invocation progress without releasing
  the key. Call synchronously from the handler. Lease loss interrupts it.
  """
  @spec checkpoint(context(), term(), term(), keyword()) :: :ok
  def checkpoint(%{coordinator: pid}, state, progress, opts \\ []) do
    opts = Keyword.validate!(opts, messages: [])

    :ok =
      GenServer.call(
        pid,
        {:checkpoint, state, progress, opts[:messages]},
        :infinity
      )
  end

  @doc "Suspend the current turn and release its lease until resumed."
  @spec suspend(context(), String.t()) :: :ok | {:error, term()}
  def suspend(%{coordinator: pid}, wait_id) do
    GenServer.call(pid, {:suspend, wait_id}, :infinity)
  end

  @doc "Persist an in-turn steering instruction."
  @spec steer(context(), term()) :: :ok | {:error, term()}
  def steer(%{coordinator: pid}, instruction) do
    GenServer.call(pid, {:steer, instruction}, :infinity)
  end

  @doc "Persist an outgoing actor message intent with the current turn."
  @spec send_intent(context(), String.t(), String.t(), String.t(), term()) ::
          :ok | {:error, term()}
  def send_intent(%{coordinator: pid}, message_id, target_name, target_key, payload) do
    GenServer.call(
      pid,
      {:send, message_id, target_name, target_key, payload},
      :infinity
    )
  end

  @doc "Submit a child actor call using an explicit stable invocation ID."
  @spec call_actor(context(), String.t(), String.t(), String.t(), term(), keyword()) ::
          ActorClient.reply()
  def call_actor(%{actor_client: actor}, target_name, target_key, method, input, opts \\ []) do
    ActorClient.call_actor(actor, target_name, target_key, method, input, opts)
  end

  @doc "Poll a child actor call until it settles."
  @spec await_actor(context(), String.t(), String.t(), keyword()) :: ActorClient.reply()
  def await_actor(%{actor_client: actor}, target_key, child_id, opts \\ []) do
    ActorClient.await_call(actor, target_key, child_id, opts)
  end

  @spec await_actor(context(), String.t(), String.t(), String.t(), keyword()) ::
          ActorClient.reply()
  def await_actor(%{actor_client: actor}, target_name, target_key, child_id, opts) do
    ActorClient.await_call(actor, target_name, target_key, child_id, opts)
  end

  @doc "Start a durable workflow with a stable workflow ID from the actor turn."
  @spec start_workflow(context(), String.t(), String.t(), keyword()) ::
          {:ok, map()} | {:error, term()}
  def start_workflow(%{actor_client: actor}, workflow_id, function, opts \\ []) do
    ActorClient.start_workflow(actor, workflow_id, function, opts)
  end

  @impl true
  def init({worker, mode}) do
    Process.flag(:trap_exit, true)
    if mode == :continuous, do: send(self(), :poll)
    watch = if is_pid(mode), do: Process.monitor(mode)

    {:ok,
     %{
       worker: worker,
       methods: Map.keys(worker.definition.handlers),
       watch: watch,
       from: nil,
       active: nil
     }}
  end

  @impl true
  def handle_call(:run_once, from, %{from: nil, watch: watch} = state) when is_reference(watch),
    do: poll(%{state | from: from}, state.methods)

  def handle_call({:checkpoint, value, progress}, from, state),
    do: checkpoint_call(state, from, value, progress, [])

  def handle_call({:checkpoint, value, progress, messages}, from, state),
    do: checkpoint_call(state, from, value, progress, messages)

  def handle_call({:suspend, wait_id}, {pid, _}, %{active: %{task: %{pid: pid}}} = state) do
    case mutate(state, %{"action" => "suspend", "waitId" => wait_id}) do
      {:ok, _record} -> finish(state, {:ok, :suspended})
      error -> finish(state, error)
    end
  end

  def handle_call({:steer, instruction}, {pid, _}, %{active: %{task: %{pid: pid}}} = state) do
    instruction = encode_value(state, instruction)

    case mutate(state, %{"action" => "steer", "instruction" => instruction}) do
      {:ok, _record} -> {:reply, :ok, state}
      error -> {:reply, error, state}
    end
  end

  def handle_call(
        {:send, message_id, target_name, target_key, payload},
        {pid, _},
        %{active: %{task: %{pid: pid}}} = state
      ) do
    fields = %{
      "action" => "send",
      "messageId" => message_id,
      "targetName" => target_name,
      "targetKey" => target_key,
      "payload" => encode_value(state, payload)
    }

    case mutate(state, fields) do
      {:ok, _record} -> {:reply, :ok, state}
      error -> {:reply, error, state}
    end
  end

  defp checkpoint_call(
         %{active: %{task: %{pid: pid}} = active} = state,
         {pid, _},
         value,
         progress,
         messages
       ) do
    fields = %{
      "action" => "checkpoint",
      "checkpointIndex" => active.index,
      "state" => encode_state(state, value),
      "progress" => encode_value(state, progress),
      "messages" => encode_messages(state, messages)
    }

    fields = if messages == [], do: Map.delete(fields, "messages"), else: fields

    case mutate(state, fields) do
      {:ok, record} ->
        if valid_lease?(state) do
          {:reply, :ok, put_in(state.active.index, record.checkpoint_index)}
        else
          finish(state, {:error, :turn_lost})
        end

      error ->
        finish(state, error)
    end
  end

  defp checkpoint_call(state, _, _, _, _), do: {:reply, {:error, :turn_lost}, state}

  @impl true
  def handle_info(:poll, %{active: nil} = state), do: poll(state, state.methods)

  def handle_info({:renew, ref}, %{active: %{task: %{ref: ref}}} = state) do
    started = now()

    case mutate(state, %{"action" => "renew", "leaseMs" => state.worker.lease_ms}) do
      {:ok, _record} -> schedule_renewal(state, started)
      error -> finish(state, error)
    end
  end

  def handle_info({ref, outcome}, %{active: %{task: %{ref: ref}}} = state),
    do: settle(state, outcome)

  def handle_info({:DOWN, ref, :process, _, _}, %{watch: ref} = state),
    do: {:stop, :normal, state}

  def handle_info({:DOWN, ref, :process, _, _}, %{active: %{task: %{ref: ref}}} = state),
    do: settle(state, :retry)

  def handle_info({:EXIT, _, _}, state), do: {:noreply, state}
  def handle_info({:renew, _}, state), do: {:noreply, state}
  # A NATS reply can arrive after its request timed out and unsubscribed.
  def handle_info({:msg, _}, state), do: {:noreply, state}

  @impl true
  def terminate(_, state), do: interrupt(state.active)

  defp poll(state, []), do: finish(state, {:ok, :idle})

  defp poll(%{worker: worker} = state, [method | rest]) do
    request = %{
      "action" => "claim",
      "name" => worker.definition.name,
      "method" => method,
      "leaseMs" => worker.lease_ms
    }

    started = now()
    state = %{state | methods: tl(state.methods) ++ [method]}

    case ActorClient.request(worker, request) do
      {:ok, :idle} ->
        poll(state, rest)

      {:ok, {record, token, value}} ->
        if now() < started + worker.lease_ms and caller_alive?(state) do
          context =
            record
            |> Map.take([
              :key,
              :invocation_id,
              :attempt,
              :checkpoint_index,
              :progress,
              :steering,
              :resume_value
            ])
            |> Map.merge(%{
              coordinator: self(),
              state: value,
              actor_client:
                ActorClient.bind(worker.client, worker.definition.name, record.key,
                  transport: worker.transport
                )
            })

          owner = %{
            "name" => record.name,
            "key" => record.key,
            "invocationId" => record.invocation_id,
            "turnToken" => token
          }

          handler = worker.definition.handlers[method]
          task = Task.async(fn -> execute(handler, context, record.input) end)

          active = %{
            owner: owner,
            task: task,
            timer: nil,
            started: started,
            attempt: record.attempt,
            index: record.checkpoint_index
          }

          schedule_renewal(%{state | active: active}, started)
        else
          finish(state, {:error, :turn_lost})
        end

      error ->
        finish(state, error)
    end
  end

  defp execute(handler, context, input) do
    case handler.(context, input) do
      {:error, :terminal} ->
        :terminal

      {:error, :retry} ->
        :retry

      {:suspend, wait_id} ->
        {:suspend, wait_id}

      {state, result, messages} when is_list(messages) ->
        {:complete, state, result, messages}

      {state, result} ->
        {:complete, state, result}

      _ ->
        :retry
    end
  catch
    _, _ -> :retry
  end

  defp settle(state, {:suspend, wait_id}) do
    finish(state, mutate(state, %{"action" => "suspend", "waitId" => wait_id}))
  end

  defp settle(state, {:complete, value, result}) do
    fields = %{
      "action" => "complete",
      "checkpointIndex" => state.active.index,
      "state" => encode_state(state, value),
      "result" => encode_value(state, result)
    }

    finish(state, mutate(state, fields))
  end

  defp settle(state, {:complete, value, result, messages}) do
    fields = %{
      "action" => "complete",
      "checkpointIndex" => state.active.index,
      "state" => encode_state(state, value),
      "result" => encode_value(state, result),
      "messages" => encode_messages(state, messages)
    }

    finish(state, mutate(state, fields))
  end

  defp settle(state, failure) do
    finish(state, mutate(state, %{"action" => "fail", "retryable" => failure == :retry}))
  end

  defp mutate(state, fields) do
    if valid_lease?(state) do
      request = Map.merge(state.active.owner, fields)

      case ActorClient.request(state.worker, request) do
        {:ok, record} when record.attempt != state.active.attempt ->
          {:error, :invalid_object_reply}

        {:ok, record}
        when not is_map_key(fields, "checkpointIndex") and
               record.checkpoint_index != state.active.index ->
          {:error, :invalid_object_reply}

        result ->
          result
      end
    else
      {:error, :turn_lost}
    end
  end

  defp caller_alive?(%{from: nil}), do: true
  defp caller_alive?(%{from: {pid, _}}), do: Process.alive?(pid)

  defp valid_lease?(state),
    do: caller_alive?(state) and now() < state.active.started + state.worker.lease_ms

  defp now, do: System.monotonic_time(:millisecond)

  defp schedule_renewal(state, started) do
    state = put_in(state.active.started, started)

    if valid_lease?(state) do
      delay = max(0, started + div(state.worker.lease_ms, 3) - now())
      timer = Process.send_after(self(), {:renew, state.active.task.ref}, delay)
      {:noreply, put_in(state.active.timer, timer)}
    else
      finish(state, {:error, :turn_lost})
    end
  end

  defp interrupt(nil), do: :ok

  defp interrupt(active) do
    if active.timer, do: Process.cancel_timer(active.timer)
    Task.shutdown(active.task, :brutal_kill)
    :ok
  end

  defp finish(state, result) do
    interrupt(state.active)
    state = %{state | active: nil}

    if state.from do
      GenServer.reply(state.from, result)
      {:stop, :normal, state}
    else
      delay = if match?({:ok, %ActorInvocation{}}, result), do: 0, else: state.worker.poll_ms
      Process.send_after(self(), :poll, delay)
      {:noreply, state}
    end
  end

  defp encode_messages(state, messages) when is_list(messages) do
    Enum.map(messages, fn message ->
      id = Map.get(message, :message_id, Map.get(message, "messageId"))
      name = Map.get(message, :target_name, Map.get(message, "targetName"))
      key = Map.get(message, :target_key, Map.get(message, "targetKey"))
      payload = Map.get(message, :payload)

      unless Wire.identifier?(id) and Wire.identifier?(name) and Wire.identifier?(key),
        do: raise(ArgumentError, "actor messages require nonempty identifiers")

      %{
        "messageId" => id,
        "targetName" => name,
        "targetKey" => key,
        "payload" => encode_value(state, payload)
      }
    end)
  end

  defp encode_messages(_state, _), do: raise(ArgumentError, "actor messages must be a list")

  defp encode_value(state, value) do
    id = state.active.owner["invocationId"]
    ActorClient.encode_for(state.worker.client, value, id)
  end

  defp encode_state(state, value) do
    name = state.active.owner["name"]
    key = state.active.owner["key"]
    ActorClient.encode_for(state.worker.client, value, "actor/#{name}/#{key}")
  end
end
