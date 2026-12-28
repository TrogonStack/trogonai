defmodule DurableNats.ActorClient do
  @moduledoc """
  Submit, inspect and cancel durable actor invocations by key.

  Bind with `DurableNats.Client.actor/4`. Handlers run on a
  `DurableNats.ActorWorker` and may start after this client disconnects.
  """

  alias DurableNats.{ActorInvocation, ActorPayload, Client, Codec, ProtectedCodec}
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
      do: ProtectedCodec.new(client.origin, client.payload_protection)

    if transport not in [:connect, :nats],
      do: raise(ArgumentError, "actor transport must be :connect or :nats")
  end

  @doc """
  Submit work with a stable `:invocation_id` and optional `:max_attempts` (1..100, default 3).
  Retrying with the same method, input and limit returns the retained record.
  Protected retries compare authenticated inputs across key rotations.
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
      "input" => ActorPayload.encode(actor, input, opts[:invocation_id], :param, :sorted)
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
    invoke(actor, "resume", id, %{
      "waitId" => wait_id!(opts),
      "value" => ActorPayload.encode(actor, value, id)
    })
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
    {action, fields} = steering(actor, id, instruction, opts)
    invoke(actor, action, id, fields)
  end

  @doc false
  def steering(actor, id, instruction, []),
    do: {"steer", %{"instruction" => ActorPayload.encode(actor, instruction, id)}}

  def steering(actor, id, instruction, opts) do
    instruction_id = Keyword.validate!(opts, [:instruction_id])[:instruction_id]
    identifier!(instruction_id, :instruction_id)

    {"enqueueinstruction",
     %{
       "instructionId" => instruction_id,
       "instruction" => ActorPayload.encode(actor, instruction, id, :value, :sorted)
     }}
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
      "payload" => ActorPayload.encode(actor, payload, message_id, :param)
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
    opts = Codec.context_opts(endpoint.client)

    with {:ok, body} <- send_request(endpoint, data, opts),
         {:ok, record} <- ActorInvocation.decode(body, data, opts) do
      if data["action"] == "claim" and record != :idle do
        initial = endpoint.definition.initial_state

        state =
          if Map.has_key?(body, "state"),
            do: ActorPayload.decode(body["state"], ActorPayload.state_id(record), :value, opts),
            else: {:ok, initial}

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

  defp send_request(endpoint, data, opts) do
    case Transport.request(endpoint, "object.invoke", data) do
      {:error, :invocation_conflict} = error
      when not is_nil(endpoint.client.payload_protection) ->
        get = data |> Map.take(~w(name key invocationId)) |> Map.put("action", "get")

        with "submit" <- data["action"],
             {:ok, body} <- Transport.request(endpoint, "object.invoke", get),
             {:ok, _} <- ActorInvocation.decode(body, data, opts) do
          {:ok, body}
        else
          _ -> error
        end

      {:error, {409, "object.invoke", detail}} = error
      when not is_nil(endpoint.client.payload_protection) ->
        if message_conflict?(detail) do
          retry_messages(endpoint, data, opts, error)
        else
          error
        end

      reply ->
        reply
    end
  end

  defp message_conflict?(%{"code" => code}), do: code in ~w(message_conflict recipient_conflict)

  defp message_conflict?(message) when is_binary(message) do
    case String.split(message, ": ", parts: 3) do
      ["object.invoke", code, _] -> code in ~w(message_conflict recipient_conflict)
      [code] -> code in ~w(message_conflict recipient_conflict)
      _ -> false
    end
  end

  defp message_conflict?(_), do: false

  # The sender and recipient are committed together. Replay a definite conflict
  # once with the original envelope so the engine still checks sender and lease.
  defp retry_messages(endpoint, data, opts, error) do
    retry =
      case data do
        %{"action" => "send"} ->
          recover_message(endpoint, data, opts)

        %{"messages" => messages} ->
          Map.put(data, "messages", Enum.map(messages, &recover_message(endpoint, &1, opts)))

        _ ->
          data
      end

    if retry == data, do: error, else: Transport.request(endpoint, "object.invoke", retry)
  end

  defp recover_message(endpoint, message, opts) do
    id = message["messageId"]

    get = %{
      "action" => "get",
      "name" => message["targetName"],
      "key" => message["targetKey"],
      "invocationId" => id
    }

    with {:ok, body} <- Transport.request(endpoint, "object.invoke", get),
         {:ok, %{method: "message", input: input}} <- ActorInvocation.decode(body, get, opts),
         true <- ActorPayload.matches?(message["payload"], id, input, opts) do
      Map.put(message, "payload", body["input"])
    else
      _ -> message
    end
  end
end
