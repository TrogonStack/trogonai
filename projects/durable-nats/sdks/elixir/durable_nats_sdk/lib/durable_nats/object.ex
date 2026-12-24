defmodule DurableNats.Object do
  @moduledoc """
  Application state stored by origin, object name and key.

  Define an object with `new/1` and bind a key using `DurableNats.Client.object/4`.
  A handler receives `%{key: key, state: state}` and optionally an input. It returns
  `{next_state, result}`. A view receives the same context and returns a value.
  Use `call/4` for pure, optimistic updates that can be evaluated again.
  Use `call_exclusive/4` to acquire a renewable lease before running a handler.
  """

  alias DurableNats.Client
  import DurableNats.Object.Transport, only: [request: 3]
  alias DurableNats.Object.{Turn, Wire}

  @enforce_keys [:name, :initial_state, :handlers, :views]
  defstruct @enforce_keys

  @type context :: %{key: String.t(), state: term()}
  @type callback :: (context() -> term()) | (context(), term() -> term())
  @type t :: %__MODULE__{
          name: String.t(),
          initial_state: term(),
          handlers: %{String.t() => callback()},
          views: %{String.t() => callback()}
        }

  defmodule Handle do
    @moduledoc "A durable object bound to a client, transport and key."
    @enforce_keys [:client, :definition, :key, :transport]
    defstruct @enforce_keys

    @type t :: %__MODULE__{
            client: DurableNats.Client.t(),
            definition: DurableNats.Object.t(),
            key: String.t(),
            transport: :connect | :nats
          }
  end

  @doc "Define an object with JSON-compatible initial state and string method names."
  @spec new(keyword()) :: t()
  def new(opts) do
    opts = Keyword.validate!(opts, [:name, :initial_state, :handlers, views: %{}])
    definition = struct!(__MODULE__, opts)
    identifier!(definition.name, :name)
    Wire.validate_json!(definition.initial_state)

    Enum.each([definition.handlers, definition.views], fn methods ->
      unless is_map(methods), do: raise(ArgumentError, "object methods must be a map")

      Enum.each(methods, fn {name, method} ->
        identifier!(name, :method)

        unless is_function(method, 1) or is_function(method, 2),
          do: raise(ArgumentError, "object methods must accept a context and optional input")
      end)
    end)

    definition
  end

  @doc false
  def bind(%Client{} = client, %__MODULE__{} = definition, key, opts) do
    opts = Keyword.validate!(opts, transport: :connect)
    identifier!(key, :key)

    if client.payload_protection != nil,
      do: raise(ArgumentError, "durable objects do not support payload protection")

    if opts[:transport] not in [:connect, :nats],
      do: raise(ArgumentError, "object transport must be :connect or :nats")

    %Handle{client: client, definition: definition, key: key, transport: opts[:transport]}
  end

  @doc "Read the latest committed snapshot without creating or updating the key."
  @spec view(Handle.t(), String.t(), term()) :: {:ok, term()} | {:error, term()}
  def view(%Handle{} = handle, method, input \\ :no_input) do
    with {:ok, fun} <- method(handle.definition.views, method, input),
         {:ok, snapshot} <- request(handle, "object.get", identity(handle)),
         {:ok, state, _version, nil} <-
           Wire.snapshot(snapshot, handle.definition.initial_state, nil) do
      {:ok, invoke(fun, handle.key, state, input)}
    end
  end

  @doc """
  Apply a handler and return its result. Pass a stable `:command_id` to retain
  a receipt. For a no-input command with options, pass `:no_input` as input.
  An explicit `nil` represents JSON null.
  """
  @spec call(Handle.t(), String.t(), term(), keyword()) :: {:ok, term()} | {:error, term()}
  def call(%Handle{} = handle, method, input \\ :no_input, opts \\ []) do
    opts = Keyword.validate!(opts, [:command_id])

    with {:ok, fun} <- method(handle.definition.handlers, method, input) do
      {address, fingerprint} = command(handle, method, input, opts)
      attempt(handle, address, fingerprint, fun, input, 8)
    end
  end

  @doc """
  Wait in FIFO order for exclusive ownership. The engine registers callers
  per group, name and key. The SDK renews the lease while the handler runs
  in a separate process. A lost queue ticket or lease returns
  `{:error, :turn_lost}` and the SDK never reruns the handler.

  Options include `:command_id`, `:lease_ms` (1,000 to 300,000, default 30,000)
  and `:wait_timeout_ms` (default 60,000). Zero wait allows one attempt.
  A busy key at the wait deadline returns `{:error, :turn_busy}`.
  """
  @spec call_exclusive(Handle.t(), String.t(), term(), keyword()) ::
          {:ok, term()} | {:error, term()}
  def call_exclusive(%Handle{} = handle, method, input \\ :no_input, opts \\ []) do
    opts = Keyword.validate!(opts, [:command_id, lease_ms: 30_000, wait_timeout_ms: 60_000])

    with {:ok, fun} <- method(handle.definition.handlers, method, input) do
      {address, fingerprint} = command(handle, method, input, opts)

      Turn.run(identity(handle), opts, &request(handle, &1, &2), fn ->
        prepare(handle, address, fingerprint, fun, input)
      end)
    end
  end

  defp command(handle, method, input, opts) do
    case Keyword.fetch(opts, :command_id) do
      :error ->
        {identity(handle), nil}

      {:ok, id} ->
        identifier!(id, :command_id)

        {Map.put(identity(handle), "commandId", id),
         Wire.fingerprint(handle.definition.name, handle.key, method, input)}
    end
  end

  defp attempt(_, _, _, _, _, 0), do: {:error, :object_contention}

  defp attempt(handle, address, fingerprint, fun, input, remaining) do
    with {:commit, data, result} <- prepare(handle, address, fingerprint, fun, input),
         {:ok, outcome} <- request(handle, "object.commit", data) do
      case Wire.outcome(outcome, data["expectedVersion"], fingerprint, result) do
        :stale -> attempt(handle, address, fingerprint, fun, input, remaining - 1)
        reply -> reply
      end
    end
  end

  defp prepare(handle, address, fingerprint, fun, input) do
    with {:ok, snapshot} <- request(handle, "object.get", address),
         {:ok, state, version, receipt} <-
           Wire.snapshot(snapshot, handle.definition.initial_state, fingerprint) do
      if receipt do
        Wire.recall(receipt, fingerprint)
      else
        case invoke(fun, handle.key, state, input) do
          {next_state, result} when not is_struct(result, Task) ->
            {:commit, Wire.commit(address, version, next_state, result, fingerprint), result}

          _ ->
            raise ArgumentError, "object handlers must return {next_state, result} synchronously"
        end
      end
    end
  end

  defp method(methods, method, input) do
    identifier!(method, :method)
    if input != :no_input, do: Wire.validate_json!(input)

    case Map.fetch(methods, method) do
      {:ok, fun} when is_function(fun, 2) or input == :no_input -> {:ok, fun}
      {:ok, _} -> {:error, :unexpected_object_input}
      :error -> {:error, :unknown_object_method}
    end
  end

  defp invoke(fun, key, state, input) do
    context = %{key: key, state: state}
    value = if is_function(fun, 1), do: fun.(context), else: fun.(context, input)

    if is_struct(value, Task),
      do: raise(ArgumentError, "object methods must be synchronous")

    value
  end

  defp identity(handle), do: %{"name" => handle.definition.name, "key" => handle.key}

  defp identifier!(value, field) do
    unless Wire.identifier?(value),
      do: raise(ArgumentError, "object #{field} must be a nonempty UTF-8 string without NUL")
  end
end
