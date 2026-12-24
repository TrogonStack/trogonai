defmodule DurableNats.ExternalWait do
  @moduledoc """
  Identity and creation data for a one-time external wait.

  The caller chooses the ID, and the promise store is the wait's journal. The
  ID does not consume a workflow sequence number.
  """

  @external_tag "workflow:external"
  @max_timeout_at 9_223_372_036_854_775_807

  @enforce_keys [:id]
  defstruct [:id, timeout_at: @max_timeout_at]

  @type t :: %__MODULE__{
          id: String.t(),
          timeout_at: non_neg_integer()
        }

  @spec new(term(), keyword()) :: {:ok, t()} | {:error, term()}
  def new(id, opts \\ [])

  def new(id, opts) when is_binary(id) and id != "" do
    timeout_at = Keyword.get(opts, :timeout_at, @max_timeout_at)

    cond do
      String.contains?(id, <<0>>) ->
        {:error, {:invalid_external_wait_id, id}}

      not is_integer(timeout_at) or timeout_at < 0 or timeout_at > @max_timeout_at ->
        {:error, {:invalid_external_wait_timeout_at, timeout_at}}

      true ->
        {:ok, %__MODULE__{id: id, timeout_at: timeout_at}}
    end
  end

  def new(id, _opts), do: {:error, {:invalid_external_wait_id, id}}

  @spec new!(term(), keyword()) :: t()
  def new!(id, opts \\ []) do
    case new(id, opts) do
      {:ok, wait} -> wait
      {:error, reason} -> raise ArgumentError, "invalid external wait: #{inspect(reason)}"
    end
  end

  @doc false
  @spec create_request(t()) :: map()
  def create_request(%__MODULE__{} = wait) do
    %{
      "id" => wait.id,
      "timeoutAt" => wait.timeout_at,
      "param" => %{},
      "tags" => %{@external_tag => "true"}
    }
  end

  @doc false
  @spec external?(term()) :: boolean()
  def external?(%{tags: tags}) when is_map(tags) do
    Map.get(tags, @external_tag) == "true" or
      Map.get(tags, :"workflow:external") == "true"
  end

  def external?(_promise), do: false
end

defmodule DurableNats.ExternalWait.NotExternalError do
  @moduledoc "An external wait ID already belongs to an ordinary promise."

  defexception [:id]

  @type t :: %__MODULE__{id: String.t()}

  @impl true
  def message(%{id: id}), do: "promise #{inspect(id)} is not an external wait"
end

defmodule DurableNats.ExternalWait.ConflictError do
  @moduledoc "A settlement attempted to replace a different recorded outcome."

  defexception [:id, :existing, :attempted]

  @type t :: %__MODULE__{
          id: String.t(),
          existing: DurableNats.Wire.durable_promise(),
          attempted: {:resolved, term()} | {:rejected, term()}
        }

  @impl true
  def message(%{id: id}) do
    "external wait #{inspect(id)} already has a different settlement"
  end
end

defmodule DurableNats.ExternalWait.RejectedError do
  @moduledoc "An external wait settled without resolving successfully."

  defexception [:id, :state, :reason]

  @type t :: %__MODULE__{
          id: String.t(),
          state: String.t(),
          reason: term()
        }

  @impl true
  def message(%{id: id, state: state}) do
    "external wait #{inspect(id)} settled with state #{state}"
  end
end
