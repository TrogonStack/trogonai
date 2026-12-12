defmodule DurableNats.CancellationError do
  @moduledoc """
  Shared definition for typed durable cancellation refusals.

  A cancellation error preserves the engine status, operation kind, reply
  data, and any retained cancellation record returned with a conflict.
  """

  defmacro __using__(code) when is_binary(code) do
    quote do
      defexception status: nil,
                   kind: nil,
                   data: nil,
                   record: nil,
                   cancellation: nil,
                   code: unquote(code)

      @type t :: %__MODULE__{
              status: integer() | nil,
              kind: String.t() | nil,
              data: term(),
              record: DurableNats.Cancellation.Record.t() | nil,
              cancellation: DurableNats.Cancellation.Record.t() | nil,
              code: String.t()
            }

      @impl true
      def message(%{code: code, kind: nil, status: status}) do
        "cancellation request failed with status #{status}: #{code}"
      end

      def message(%{code: code, kind: kind, status: status}) do
        "#{kind} failed with status #{status}: #{code}"
      end
    end
  end
end

defmodule DurableNats.CancellationNotFoundError do
  @moduledoc "The run or cancellation record does not exist."
  use DurableNats.CancellationError, "not_found"
end

defmodule DurableNats.UnsupportedReasonVersionError do
  @moduledoc "The engine does not support the supplied reason version."
  use DurableNats.CancellationError, "unsupported_reason_version"
end

defmodule DurableNats.CancelIdConflictError do
  @moduledoc "A cancel id was reused with a different reason or requester."
  use DurableNats.CancellationError, "cancel_id_conflict"
end

defmodule DurableNats.CancelNotAcquiredError do
  @moduledoc "No worker acquired the run, so no worker can acknowledge it."
  use DurableNats.CancellationError, "not_acquired"
end

defmodule DurableNats.LeaseHolderMismatchError do
  @moduledoc "The acknowledgement names a different lease holder."
  use DurableNats.CancellationError, "lease_holder_mismatch"
end

defmodule DurableNats.AckConflictError do
  @moduledoc "A lease holder sent a second, different acknowledgement."
  use DurableNats.CancellationError, "ack_conflict"
end

defmodule DurableNats.ReconcileConflictError do
  @moduledoc "A reconciliation used a different outcome or evidence."
  use DurableNats.CancellationError, "reconcile_conflict"
end

defmodule DurableNats.ParentCanceledError do
  @moduledoc "A child or marker create was fenced by its canceled parent."

  defexception [
    :parent,
    :parent_id,
    status: 409,
    kind: nil,
    data: nil,
    record: nil,
    cancellation: nil,
    code: "parent_canceled"
  ]

  @type t :: %__MODULE__{
          parent: String.t() | nil,
          parent_id: String.t() | nil,
          status: integer() | nil,
          kind: String.t() | nil,
          data: term(),
          record: DurableNats.Cancellation.Record.t() | nil,
          cancellation: DurableNats.Cancellation.Record.t() | nil,
          code: String.t()
        }

  @impl true
  def message(%{parent_id: parent}) do
    "parent run #{inspect(parent)} is canceled"
  end
end

defmodule DurableNats.RunCanceledError do
  @moduledoc "The next durable context operation observed cancellation."

  defexception [:run_id, :parent_id, :notice, :cancellation, :record]

  @type t :: %__MODULE__{
          run_id: String.t(),
          parent_id: String.t() | nil,
          notice: DurableNats.Cancellation.Notice.t() | nil,
          cancellation: DurableNats.Cancellation.Record.t() | nil,
          record: DurableNats.Cancellation.Record.t() | nil
        }

  @impl true
  def message(%{run_id: run_id}), do: "run canceled: #{run_id}"
end

defmodule DurableNats.CleanupHookAlreadyRegisteredError do
  @moduledoc "A handler tried to register more than one cleanup hook."

  defexception [:run_id]

  @type t :: %__MODULE__{run_id: String.t()}

  @impl true
  def message(%{run_id: run_id}) do
    "cleanup hook already registered for run #{run_id}"
  end
end

defmodule DurableNats.Cancellation.Error do
  @moduledoc false

  alias DurableNats.{
    AckConflictError,
    CancelIdConflictError,
    CancellationNotFoundError,
    CancelNotAcquiredError,
    LeaseHolderMismatchError,
    ParentCanceledError,
    ReconcileConflictError,
    UnsupportedReasonVersionError
  }

  @cancel_codes ~w(
    not_found
    unsupported_reason_version
    cancel_id_conflict
    not_acquired
    lease_holder_mismatch
    ack_conflict
    reconcile_conflict
    parent_canceled
  )

  @error_modules [
    CancellationNotFoundError,
    UnsupportedReasonVersionError,
    CancelIdConflictError,
    CancelNotAcquiredError,
    LeaseHolderMismatchError,
    AckConflictError,
    ReconcileConflictError,
    ParentCanceledError
  ]

  @doc false
  @spec code_from_message(term()) :: String.t() | nil
  def code_from_message(message) when is_binary(message) do
    case Regex.run(~r/\bfailed: ([a-z][a-z0-9_]*): /, message) do
      [_, code] when code in @cancel_codes -> code
      _ -> nil
    end
  end

  def code_from_message(_message), do: nil

  @doc false
  @spec from_reason(term(), map()) :: Exception.t() | nil
  def from_reason(reason, request_data \\ %{})

  def from_reason({status, kind, data}, request_data) when is_integer(status) do
    code = code(data)

    case code do
      "not_found" ->
        if String.starts_with?(to_string(kind), "cancel.") do
          %CancellationNotFoundError{status: status, kind: kind, data: data}
        end

      "unsupported_reason_version" ->
        %UnsupportedReasonVersionError{status: status, kind: kind, data: data}

      "cancel_id_conflict" ->
        conflict(CancelIdConflictError, status, kind, data)

      "not_acquired" ->
        %CancelNotAcquiredError{status: status, kind: kind, data: data}

      "lease_holder_mismatch" ->
        %LeaseHolderMismatchError{status: status, kind: kind, data: data}

      "ack_conflict" ->
        conflict(AckConflictError, status, kind, data)

      "reconcile_conflict" ->
        conflict(ReconcileConflictError, status, kind, data)

      "parent_canceled" ->
        parent_canceled(status, kind, data, request_data)

      _ ->
        nil
    end
  end

  def from_reason(%ParentCanceledError{} = error, _request_data), do: error

  def from_reason(%module{} = error, _request_data) when module in @error_modules, do: error

  def from_reason(_reason, _request_data), do: nil

  @doc false
  @spec parent_canceled(term(), map()) :: ParentCanceledError.t() | nil
  def parent_canceled(reason, request_data \\ %{})

  def parent_canceled({status, kind, data}, request_data) when is_integer(status) do
    if code(data) == "parent_canceled" or (status == 409 and kind == "promise.create") do
      parent_canceled(status, kind, data, request_data)
    end
  end

  def parent_canceled(%ParentCanceledError{} = error, _request_data), do: error
  def parent_canceled(_reason, _request_data), do: nil

  defp parent_canceled(status, kind, data, request_data) do
    parent =
      value(data, "parent", :parent) ||
        nested_value(data, "parent", :parent) ||
        request_parent(request_data) ||
        marker_owner(value(request_data, "id", :id))

    %ParentCanceledError{
      parent: parent,
      parent_id: parent,
      status: status,
      kind: kind,
      data: data
    }
  end

  defp conflict(module, status, kind, data) do
    record = record(data)

    struct!(module,
      status: status,
      kind: kind,
      data: data,
      record: record,
      cancellation: record
    )
  end

  defp record(data) do
    raw = value(data, "cancellation", :cancellation)

    if is_map(raw) do
      apply(DurableNats.Cancellation, :normalize_record, [raw])
    end
  end

  defp code(data) when is_map(data) do
    direct = normalize_code(value(data, "code", :code))

    cond do
      direct in @cancel_codes ->
        direct

      is_binary(value(data, "message", :message)) ->
        code_from_message(value(data, "message", :message))

      true ->
        nested_code(data)
    end
  end

  defp code(data) when is_binary(data), do: code_from_message(data)
  defp code(_data), do: nil

  defp normalize_code(code) when is_atom(code) and not is_nil(code), do: Atom.to_string(code)
  defp normalize_code(code), do: code

  defp nested_code(data) do
    Enum.find_value(["action", :action, "data", :data], fn key ->
      case Map.get(data, key) do
        nested when is_map(nested) -> code(nested)
        _ -> nil
      end
    end)
  end

  defp nested_value(data, string_key, atom_key) when is_map(data) do
    Enum.find_value(["action", :action, "data", :data], fn key ->
      case Map.get(data, key) do
        nested when is_map(nested) ->
          value(nested, string_key, atom_key) || nested_value(nested, string_key, atom_key)

        _ ->
          nil
      end
    end)
  end

  defp nested_value(_data, _string_key, _atom_key), do: nil

  defp request_parent(data) when is_map(data) do
    direct = tags_parent(data)
    action = value(data, "action", :action)
    action_data = if is_map(action), do: value(action, "data", :data), else: nil

    direct ||
      if(is_map(action_data), do: tags_parent(action_data), else: nil) ||
      marker_owner(value(data, "id", :id))
  end

  defp request_parent(_data), do: nil

  defp tags_parent(data) when is_map(data) do
    tags = value(data, "tags", :tags)

    if is_map(tags) do
      value(tags, "workflow:parent", :"workflow:parent")
    end
  end

  defp marker_owner(id) when is_binary(id) do
    Enum.find_value(["/inflight/", ".inflight.", "/version/", ".version."], fn separator ->
      case String.split(id, separator, parts: 2) do
        [owner, _] when owner != "" -> owner
        _ -> nil
      end
    end)
  end

  defp marker_owner(_id), do: nil

  defp value(map, string_key, atom_key) when is_map(map) do
    cond do
      Map.has_key?(map, string_key) -> Map.get(map, string_key)
      Map.has_key?(map, atom_key) -> Map.get(map, atom_key)
      true -> nil
    end
  end

  defp value(_map, _string_key, _atom_key), do: nil
end
