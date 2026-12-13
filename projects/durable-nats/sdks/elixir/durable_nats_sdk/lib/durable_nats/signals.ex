defmodule DurableNats.Signals do
  @moduledoc """
  Durable signal inbox operations.

  A logical inbox belongs to one origin and survives workflow generations.
  Messages are deduplicated by `{inbox, signal, message_id}` and carry a
  per-signal sequence. Receives consume through a logical cursor, so an
  accepted but unconsumed message crosses generation rollover exactly once.

  The operations use the Connect transport by default. Pass
  `transport: :nats` to use the NATS request transport.
  """

  alias DurableNats.{Client, Codec, NatsTransport, SignalWire}
  alias DurableNats.Protection.Envelope

  import Kernel, except: [send: 2]

  @inbox_keys [:inbox, "inbox"]
  @signal_keys [:signal, "signal"]
  @message_id_keys [:message_id, :messageId, "message_id", "messageId"]
  @payload_keys [:payload, "payload"]
  @timeout_at_keys [:timeout_at, :timeoutAt, "timeout_at", "timeoutAt"]
  @generation_keys [:generation, "generation"]
  @inbox_capacity_keys [:inbox_capacity, :inboxCapacity, "inbox_capacity", "inboxCapacity"]
  @signal_capacity_keys [
    :signal_capacity,
    :signalCapacity,
    "signal_capacity",
    "signalCapacity"
  ]
  @task_id_keys [:task_id, :taskId, "task_id", "taskId"]
  @version_keys [:version, "version"]
  @cursor_keys [:cursor, "cursor"]
  @wait_keys [:wait, "wait"]
  @transport_keys [:transport, "transport"]

  @type transport :: :connect | :nats | (String.t(), map() -> term())

  @doc "Return the engine capability that advertises the signal inbox."
  @spec capability() :: String.t()
  def capability, do: SignalWire.capability()

  @doc "Return the engine `data.code` values for signal refusals."
  @spec refusal_codes() :: [String.t()]
  def refusal_codes, do: SignalWire.codes()

  @doc """
  Append a message to a logical inbox.

  Required options are `:inbox`, `:signal`, and `:message_id`. Optional values
  are `:payload`, `:timeout_at`, `:generation`, `:inbox_capacity`, and
  `:signal_capacity`. A retry with the same identity and payload returns the
  original receipt with `duplicate: true`; a different payload returns a
  structured `conflict` error.
  """
  @spec send(Client.t(), keyword() | map()) :: {:ok, map()} | {:error, term()}
  def send(client, opts) when is_list(opts) or is_map(opts) do
    opts = normalize_opts(opts)

    with {:ok, inbox} <- required(opts, :inbox, @inbox_keys),
         {:ok, signal} <- required(opts, :signal, @signal_keys),
         {:ok, message_id} <- required(opts, :message_id, @message_id_keys),
         {:ok, payload} <-
           encode_payload(client, inbox, signal, message_id, option(opts, @payload_keys, %{})) do
      data =
        %{
          "inbox" => inbox,
          "signal" => signal,
          "messageId" => message_id,
          "payload" => payload
        }
        |> put_optional(opts, "timeoutAt", @timeout_at_keys)
        |> put_optional(opts, "generation", @generation_keys)
        |> put_optional(opts, "inboxCapacity", @inbox_capacity_keys)
        |> put_optional(opts, "signalCapacity", @signal_capacity_keys)

      client
      |> request("signal.send", data, opts)
      |> normalize_success("signal.send")
    end
  end

  @doc "Append a message with positional identity arguments."
  @spec send(Client.t(), String.t(), String.t(), String.t(), keyword() | map()) ::
          {:ok, map()} | {:error, term()}
  def send(client, inbox, signal, message_id, opts \\ []) do
    opts =
      opts
      |> normalize_opts()
      |> Map.merge(%{inbox: inbox, signal: signal, message_id: message_id})

    send(client, opts)
  end

  @doc """
  Consume from a signal queue.

  Required options are `:inbox` and `:signal`. Optional values are `:task_id`,
  `:version`, `:generation`, `:cursor`, and `:wait`.
  """
  @spec receive(Client.t(), keyword() | map()) :: {:ok, map()} | {:error, term()}
  def receive(client, opts) when is_list(opts) or is_map(opts) do
    opts = normalize_opts(opts)

    with {:ok, inbox} <- required(opts, :inbox, @inbox_keys),
         {:ok, signal} <- required(opts, :signal, @signal_keys),
         :ok <- validate_optional_generation(opts) do
      data =
        %{
          "inbox" => inbox,
          "signal" => signal,
          "wait" => option(opts, @wait_keys, false)
        }
        |> put_optional(opts, "taskId", @task_id_keys)
        |> put_optional(opts, "version", @version_keys)
        |> put_optional(opts, "generation", @generation_keys)
        |> put_optional(opts, "cursor", @cursor_keys)

      client
      |> request("signal.receive", data, opts)
      |> normalize_success("signal.receive")
      |> decode_received(client, inbox, signal)
    end
  end

  @doc "Consume from a signal queue with positional inbox and signal."
  @spec receive(Client.t(), String.t(), String.t(), keyword() | map()) ::
          {:ok, map()} | {:error, term()}
  def receive(client, inbox, signal, opts \\ []) do
    opts = opts |> normalize_opts() |> Map.merge(%{inbox: inbox, signal: signal})
    DurableNats.Signals.receive(client, opts)
  end

  @doc """
  Activate or confirm the generation bound to a workflow task.

  Required options are `:inbox`, `:generation`, and `:task_id`.
  """
  @spec bind(Client.t(), keyword() | map()) :: {:ok, map()} | {:error, term()}
  def bind(client, opts) when is_list(opts) or is_map(opts) do
    opts = normalize_opts(opts)

    with {:ok, inbox} <- required(opts, :inbox, @inbox_keys),
         {:ok, generation} <- required_positive_integer(opts, :generation, @generation_keys),
         {:ok, task_id} <- required(opts, :task_id, @task_id_keys) do
      data = %{"inbox" => inbox, "generation" => generation, "taskId" => task_id}

      client
      |> request("signal.bind", data, opts)
      |> normalize_success("signal.bind")
    end
  end

  @doc "Bind a generation with positional arguments."
  @spec bind(Client.t(), String.t(), pos_integer(), String.t(), keyword() | map()) ::
          {:ok, map()} | {:error, term()}
  def bind(client, inbox, generation, task_id, opts \\ []) do
    opts =
      opts
      |> normalize_opts()
      |> Map.merge(%{inbox: inbox, generation: generation, task_id: task_id})

    bind(client, opts)
  end

  @doc """
  Read the retained receipt for one message identity.

  Required options are `:inbox`, `:signal`, and `:message_id`.
  """
  @spec receipt(Client.t(), keyword() | map()) :: {:ok, map()} | {:error, term()}
  def receipt(client, opts) when is_list(opts) or is_map(opts) do
    opts = normalize_opts(opts)

    with {:ok, inbox} <- required(opts, :inbox, @inbox_keys),
         {:ok, signal} <- required(opts, :signal, @signal_keys),
         {:ok, message_id} <- required(opts, :message_id, @message_id_keys) do
      data = %{"inbox" => inbox, "signal" => signal, "messageId" => message_id}

      client
      |> request("signal.receipt", data, opts)
      |> normalize_success("signal.receipt")
    end
  end

  @doc "Read a retained receipt with positional identity arguments."
  @spec receipt(Client.t(), String.t(), String.t(), String.t(), keyword() | map()) ::
          {:ok, map()} | {:error, term()}
  def receipt(client, inbox, signal, message_id, opts \\ []) do
    opts =
      opts
      |> normalize_opts()
      |> Map.merge(%{inbox: inbox, signal: signal, message_id: message_id})

    receipt(client, opts)
  end

  @doc "Mark a logical inbox terminal and compact its payloads."
  @spec close(Client.t(), String.t(), keyword() | map()) :: {:ok, map()} | {:error, term()}
  def close(client, inbox, opts) when is_binary(inbox) and (is_list(opts) or is_map(opts)) do
    opts = opts |> normalize_opts() |> Map.put(:inbox, inbox)
    close(client, opts)
  end

  @spec close(Client.t(), String.t()) :: {:ok, map()} | {:error, term()}
  def close(client, inbox) when is_binary(inbox), do: close(client, inbox, %{})

  @spec close(Client.t(), keyword() | map()) :: {:ok, map()} | {:error, term()}
  def close(client, opts) when is_list(opts) or is_map(opts) do
    opts = normalize_opts(opts)

    with {:ok, inbox} <- required(opts, :inbox, @inbox_keys) do
      client
      |> request("signal.close", %{"inbox" => inbox}, opts)
      |> normalize_success("signal.close")
    end
  end

  defp request(client, kind, data, opts) do
    case option(opts, @transport_keys, :connect) do
      :connect ->
        Client.raw_request(client, kind, data)

      :nats ->
        NatsTransport.request(client, kind, data, client.request_timeout_ms)

      transport when is_function(transport, 2) ->
        transport.(kind, data)

      other ->
        {:error, {:invalid_signal_transport, other}}
    end
  end

  defp normalize_success({:ok, %{data: data}}, kind) do
    normalized = SignalWire.normalize_response(kind, data)

    case {kind, normalized} do
      {"signal.send", %{receipt: %{} = receipt}} ->
        {:ok, %{normalized | receipt: receipt}}

      {"signal.send", _} ->
        malformed(kind, "missing receipt")

      {"signal.receive", %{message: _message}} ->
        {:ok, normalized}

      {"signal.receive", _} ->
        malformed(kind, "invalid response body")

      {"signal.bind", %{inbox: _inbox}} ->
        {:ok, normalized}

      {"signal.bind", _} ->
        malformed(kind, "invalid response body")

      {"signal.receipt", %{receipt: %{} = receipt}} ->
        {:ok, %{normalized | receipt: receipt}}

      {"signal.receipt", _} ->
        malformed(kind, "missing receipt")

      {"signal.close", %{inbox: _inbox}} ->
        {:ok, normalized}

      {"signal.close", _} ->
        malformed(kind, "invalid response body")
    end
  end

  defp normalize_success({:error, _reason} = error, _kind), do: error

  defp malformed(kind, detail) do
    {:error, {:malformed_reply, "#{kind} response: #{detail}"}}
  end

  defp encode_payload(client, inbox, signal, message_id, payload) do
    if is_nil(client.payload_protection) do
      {:ok, payload}
    else
      binding = Envelope.make_signal_binding(inbox, signal, message_id)
      identity = signal_identity(inbox, signal, message_id)

      try do
        {:ok,
         Codec.encode(
           payload,
           Codec.context_opts(client,
             promise_id: identity,
             field: :signal,
             signal_binding: binding
           )
         )}
      rescue
        exception -> {:error, exception}
      end
    end
  end

  defp decode_received({:ok, %{message: nil} = result}, _client, _inbox, _signal),
    do: {:ok, result}

  defp decode_received(
         {:ok, %{message: %{receipt: %{messageId: message_id}, payload: payload}} = result},
         client,
         inbox,
         signal
       )
       when not is_nil(client.payload_protection) do
    binding = Envelope.make_signal_binding(inbox, signal, message_id)
    identity = signal_identity(inbox, signal, message_id)

    decoded =
      Codec.decode(
        payload,
        Codec.context_opts(client,
          promise_id: identity,
          field: :signal,
          signal_binding: binding
        )
      )

    message = %{result.message | payload: decoded}
    {:ok, %{result | message: message}}
  rescue
    exception -> {:error, exception}
  end

  defp decode_received(result, _client, _inbox, _signal), do: result

  defp signal_identity(inbox, signal, message_id) do
    "signal:" <> Jason.encode!([inbox, signal, message_id])
  end

  defp put_optional(data, opts, key, aliases) do
    case fetch_option(opts, aliases) do
      {:ok, nil} -> data
      {:ok, value} -> Map.put(data, key, value)
      :error -> data
    end
  end

  defp required(opts, name, aliases) do
    case fetch_option(opts, aliases) do
      {:ok, value} when is_binary(value) and value != "" -> {:ok, value}
      _ -> {:error, {:missing_signal_option, name}}
    end
  end

  defp required_positive_integer(opts, name, aliases) do
    case fetch_option(opts, aliases) do
      {:ok, value} when is_integer(value) and value > 0 -> {:ok, value}
      _ -> {:error, {:invalid_signal_option, name}}
    end
  end

  defp validate_optional_generation(opts) do
    case fetch_option(opts, @generation_keys) do
      {:ok, value} when is_integer(value) and value > 0 -> :ok
      {:ok, nil} -> :ok
      :error -> :ok
      _ -> {:error, {:invalid_signal_option, :generation}}
    end
  end

  defp option(opts, aliases, default) do
    case fetch_option(opts, aliases) do
      {:ok, value} -> value
      :error -> default
    end
  end

  defp fetch_option(opts, aliases) do
    Enum.reduce_while(aliases, :error, fn key, :error ->
      case Map.fetch(opts, key) do
        {:ok, _value} = found -> {:halt, found}
        :error -> {:cont, :error}
      end
    end)
  end

  defp normalize_opts(opts) when is_list(opts), do: Map.new(opts)
  defp normalize_opts(opts) when is_map(opts), do: opts
end
