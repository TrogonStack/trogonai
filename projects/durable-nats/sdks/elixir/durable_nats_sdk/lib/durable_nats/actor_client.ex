defmodule DurableNats.ActorClient do
  @moduledoc """
  Submit, inspect and cancel durable actor invocations by key.

  Bind with `DurableNats.Client.actor/4`. Handlers run on a
  `DurableNats.ActorWorker` and may start after this client disconnects.
  """

  alias DurableNats.{ActorInvocation, Client}
  alias DurableNats.Object.{Transport, Wire}

  @enforce_keys [:client, :name, :key, :transport]
  defstruct @enforce_keys

  @type t :: %__MODULE__{
          client: Client.t(),
          name: String.t(),
          key: String.t(),
          transport: :connect | :nats
        }
  @type reply :: {:ok, ActorInvocation.t()} | {:error, term()}

  @doc "Engine capability for child waits, durable steering and actor inspection."
  @spec coordination_capability() :: String.t()
  def coordination_capability, do: "object.coordination.v1"

  @doc false
  def bind(client, name, key, opts) do
    opts = Keyword.validate!(opts, transport: :connect)
    check_client!(client, name, opts[:transport])
    identifier!(key, :key)
    %__MODULE__{client: client, name: name, key: key, transport: opts[:transport]}
  end

  @doc false
  def check_client!(%Client{} = client, name, transport) do
    identifier!(name, :name)

    if client.payload_protection != nil,
      do: raise(ArgumentError, "actors do not support payload protection")

    if transport not in [:connect, :nats],
      do: raise(ArgumentError, "actor transport must be :connect or :nats")
  end

  @doc """
  Submit work with a stable `:invocation_id` and optional `:max_attempts` (1..100, default 3).
  Retrying with the same method, input bytes and limit returns the retained record.
  """
  @spec submit(t(), String.t(), term(), keyword()) :: reply()
  def submit(%__MODULE__{} = actor, method, input, opts) do
    opts = Keyword.validate!(opts, [:invocation_id, max_attempts: 3])
    identifier!(method, :method)

    unless opts[:max_attempts] in 1..100,
      do: raise(ArgumentError, "max_attempts must be an integer between 1 and 100")

    invoke(actor, "submit", opts[:invocation_id], %{
      "method" => method,
      "maxAttempts" => opts[:max_attempts],
      "input" => stable_payload(input)
    })
  end

  @doc "Read the retained record and its result, if available."
  @spec get(t(), String.t()) :: reply()
  def get(%__MODULE__{} = actor, id), do: invoke(actor, "get", id, %{})

  @doc """
  Page through retained invocations in sequence order without payloads or leases.
  Use the returned `next_sequence` as `:after_sequence` for another page.
  """
  @spec inspect(t(), keyword()) :: {:ok, ActorInvocation.page()} | {:error, term()}
  def inspect(%__MODULE__{} = actor, opts \\ []) do
    opts = Keyword.validate!(opts, after_sequence: 0, limit: 50)

    unless opts[:after_sequence] in 0..4_294_967_295,
      do: raise(ArgumentError, "after_sequence must be an unsigned 32-bit integer")

    unless opts[:limit] in 1..100,
      do: raise(ArgumentError, "limit must be an integer from 1 to 100")

    data = %{
      "action" => "inspect",
      "name" => actor.name,
      "key" => actor.key,
      "afterSequence" => opts[:after_sequence],
      "limit" => opts[:limit]
    }

    with {:ok, body} <- Transport.request(actor, "object.invoke", data),
         do: ActorInvocation.decode_page(body, data)
  end

  @doc "Cancel pending or active work while retaining the last committed checkpoint."
  @spec cancel(t(), String.t()) :: reply()
  def cancel(%__MODULE__{} = actor, id), do: invoke(actor, "cancel", id, %{})

  @doc "Suspend a queued invocation at a named external wait."
  @spec suspend(t(), String.t(), String.t()) :: reply()
  def suspend(%__MODULE__{} = actor, id, wait_id) do
    identifier!(wait_id, :wait_id)
    invoke(actor, "suspend", id, %{"waitId" => wait_id})
  end

  @doc "Resume the named wait without supplying a value. Requires :wait_id."
  @spec resume(t(), String.t(), keyword()) :: reply()
  def resume(%__MODULE__{} = actor, id, opts) do
    invoke(actor, "resume", id, %{"waitId" => wait_id!(opts)})
  end

  @doc "Resume the named wait with a value. Requires :wait_id."
  @spec resume(t(), String.t(), term(), keyword()) :: reply()
  def resume(%__MODULE__{} = actor, id, value, opts) do
    invoke(actor, "resume", id, %{"waitId" => wait_id!(opts), "value" => Wire.encode(value)})
  end

  defp wait_id!(opts) do
    unless Keyword.keyword?(opts), do: raise(ArgumentError, "resume requires a :wait_id option")
    wait_id = Keyword.validate!(opts, [:wait_id])[:wait_id]
    identifier!(wait_id, :wait_id)
    wait_id
  end

  @doc """
  Enqueue a durable instruction with a stable :instruction_id. Omitting the ID
  uses the legacy replaceable instruction delivered on the next claim.
  """
  @spec steer(t(), String.t(), term(), keyword()) :: reply()
  def steer(%__MODULE__{} = actor, id, instruction, opts \\ []) do
    {action, fields} = steering(instruction, opts)
    invoke(actor, action, id, fields)
  end

  @doc false
  def steering(instruction, []), do: {"steer", %{"instruction" => Wire.encode(instruction)}}

  def steering(instruction, opts) do
    id = Keyword.validate!(opts, [:instruction_id])[:instruction_id]
    identifier!(id, :instruction_id)
    {"enqueueinstruction", %{"instructionId" => id, "instruction" => stable_payload(instruction)}}
  end

  defp stable_payload(value) do
    Wire.validate_json!(value)
    %{"data" => value |> sorted() |> Jason.encode!() |> Base.url_encode64(padding: false)}
  end

  @doc "Persist an outgoing actor message intent."
  @spec send_intent(t(), String.t(), String.t(), String.t(), term(), keyword()) :: reply()
  def send_intent(
        %__MODULE__{} = actor,
        id,
        message_id,
        target_name,
        target_key,
        payload,
        _opts \\ []
      ) do
    Enum.each([message_id, target_name, target_key], &identifier!(&1, :message_id))

    fields = %{
      "messageId" => message_id,
      "targetName" => target_name,
      "targetKey" => target_key,
      "payload" => Wire.encode(payload)
    }

    invoke(actor, "send", id, fields)
  end

  @doc "Submit a child actor call with a stable child invocation ID."
  @spec call_actor(t(), String.t(), String.t(), String.t(), term(), keyword()) :: reply()
  def call_actor(%__MODULE__{} = actor, target_name, target_key, method, input, opts \\ []) do
    opts = Keyword.validate!(opts, [:invocation_id, max_attempts: 3])
    identifier!(opts[:invocation_id], :invocation_id)

    target = bind(actor.client, target_name, target_key, transport: actor.transport)

    submit(target, method, input,
      invocation_id: opts[:invocation_id],
      max_attempts: opts[:max_attempts]
    )
  end

  @doc "Poll a child actor call until it reaches a terminal status."
  @spec await_call(t(), String.t(), String.t(), keyword()) :: reply()
  def await_call(%__MODULE__{} = actor, target_key, child_id, opts \\ []) do
    await_call(actor, actor.name, target_key, child_id, opts)
  end

  @spec await_call(t(), String.t(), String.t(), String.t(), keyword()) :: reply()
  def await_call(%__MODULE__{} = actor, target_name, target_key, child_id, opts) do
    opts = Keyword.validate!(opts, poll_ms: 50, timeout_ms: 30_000)
    deadline = System.monotonic_time(:millisecond) + opts[:timeout_ms]
    target = bind(actor.client, target_name, target_key, transport: actor.transport)
    do_await_call(target, child_id, opts[:poll_ms], deadline)
  end

  @doc "Start a durable workflow with a caller-supplied stable workflow ID."
  @spec start_workflow(t(), String.t(), String.t(), keyword()) ::
          {:ok, map()} | {:error, term()}
  def start_workflow(%__MODULE__{} = actor, workflow_id, function, opts \\ []) do
    Client.start_workflow(actor.client, workflow_id, function, opts)
  end

  defp do_await_call(actor, id, poll_ms, deadline) do
    case get(actor, id) do
      {:ok, %{status: status} = record} when status in [:succeeded, :failed, :cancelled] ->
        {:ok, record}

      {:ok, _} ->
        if System.monotonic_time(:millisecond) >= deadline do
          {:error, :timeout}
        else
          Process.sleep(poll_ms)
          do_await_call(actor, id, poll_ms, deadline)
        end

      error ->
        error
    end
  end

  defp invoke(actor, action, id, fields) do
    identifier!(id, :invocation_id)

    data =
      Map.merge(fields, %{
        "name" => actor.name,
        "key" => actor.key,
        "action" => action,
        "invocationId" => id
      })

    request(actor, data)
  end

  @doc false
  def request(endpoint, data) do
    with {:ok, body} <- Transport.request(endpoint, "object.invoke", data),
         {:ok, record} <- ActorInvocation.decode(body, data) do
      if data["action"] == "claim" and record != :idle do
        initial = endpoint.definition.initial_state

        state =
          if Map.has_key?(body, "state"), do: Wire.decode(body["state"]), else: {:ok, initial}

        with {:ok, value} <- state, do: {:ok, {record, body["turnToken"], value}}
      else
        {:ok, record}
      end
    else
      {:error, {404, "object.invoke", _}} -> {:error, :invocation_not_found}
      error -> error
    end
  end

  defp identifier!(value, field) do
    unless Wire.identifier?(value),
      do: raise(ArgumentError, "actor #{field} must be a nonempty UTF-8 string without NUL")
  end

  defp sorted(value) when is_map(value) do
    value
    |> Enum.sort()
    |> Enum.map(fn {key, item} -> {key, sorted(item)} end)
    |> Jason.OrderedObject.new()
  end

  defp sorted(value) when is_list(value), do: Enum.map(value, &sorted/1)
  defp sorted(value), do: value
end
