defmodule DurableNats.CompensationError do
  @moduledoc "Shared definition for typed durable compensation refusals."

  defmacro __using__(code) when is_binary(code) do
    quote do
      defexception status: nil,
                   kind: nil,
                   data: nil,
                   record: nil,
                   compensation: nil,
                   code: unquote(code)

      @type t :: %__MODULE__{
              status: integer() | nil,
              kind: String.t() | nil,
              data: term(),
              record: DurableNats.Compensation.Record.t() | nil,
              compensation: DurableNats.Compensation.Record.t() | nil,
              code: String.t()
            }

      @impl true
      def message(%{code: code, kind: nil, status: status}) do
        "compensation request failed with status #{status}: #{code}"
      end

      def message(%{code: code, kind: kind, status: status}) do
        "#{kind} failed with status #{status}: #{code}"
      end
    end
  end
end

defmodule DurableNats.CompensationActionUnknownError do
  @moduledoc "An action effect cannot be classified and needs operator resolution."

  defexception message: "compensation action outcome is unknown", evidence: nil

  @type t :: %__MODULE__{message: String.t(), evidence: String.t() | nil}
end

defmodule DurableNats.CompensationNotFoundError do
  @moduledoc "The run or compensation record does not exist."
  use DurableNats.CompensationError, "not_found"
end

defmodule DurableNats.CompensationActionNotFoundError do
  @moduledoc "The compensation action is not part of the plan."
  use DurableNats.CompensationError, "compensation_action_not_found"
end

defmodule DurableNats.UnsupportedCompensationVersionError do
  @moduledoc "The engine does not support the compensation record version."
  use DurableNats.CompensationError, "unsupported_compensation_version"
end

defmodule DurableNats.CompensationPlanConflictError do
  @moduledoc "A different compensation plan was already declared."
  use DurableNats.CompensationError, "compensation_plan_conflict"
end

defmodule DurableNats.InvalidCompensationPlanError do
  @moduledoc "The compensation plan is invalid."
  use DurableNats.CompensationError, "invalid_compensation_plan"
end

defmodule DurableNats.CompensationActionOutcomeConflictError do
  @moduledoc "The action already has a different outcome."
  use DurableNats.CompensationError, "compensation_action_outcome_conflict"
end

defmodule DurableNats.CompensationOpenError do
  @moduledoc "Root settlement was refused while compensation is open."
  use DurableNats.CompensationError, "compensation_open"
end

defmodule DurableNats.CompensationClosedError do
  @moduledoc "The compensation record is terminal."
  use DurableNats.CompensationError, "compensation_closed"
end

defmodule DurableNats.CompensationInterventionConflictError do
  @moduledoc "The compensation intervention has a different intent."
  use DurableNats.CompensationError, "intervention_conflict"
end

defmodule DurableNats.ResolutionConflictError do
  @moduledoc "The intervention was already resolved differently."
  use DurableNats.CompensationError, "resolution_conflict"
end

defmodule DurableNats.InvalidResolutionError do
  @moduledoc "The operator resolution is not valid for this intervention."
  use DurableNats.CompensationError, "invalid_resolution"
end

defmodule DurableNats.CompensationRunNotPendingError do
  @moduledoc "Compensation requires a pending run."
  use DurableNats.CompensationError, "run_not_pending"
end

defmodule DurableNats.CompensationNotAcquiredError do
  @moduledoc "The run has no acquired lease."
  use DurableNats.CompensationError, "not_acquired"
end

defmodule DurableNats.CompensationLeaseHolderMismatchError do
  @moduledoc "Only the current lease holder may write compensation."
  use DurableNats.CompensationError, "lease_holder_mismatch"
end

defmodule DurableNats.Compensation.Error do
  @moduledoc false

  alias DurableNats.{
    Compensation,
    CompensationActionNotFoundError,
    CompensationActionOutcomeConflictError,
    CompensationClosedError,
    CompensationInterventionConflictError,
    CompensationLeaseHolderMismatchError,
    CompensationNotFoundError,
    CompensationNotAcquiredError,
    CompensationOpenError,
    CompensationPlanConflictError,
    CompensationRunNotPendingError,
    InvalidCompensationPlanError,
    InvalidResolutionError,
    ResolutionConflictError,
    UnsupportedCompensationVersionError
  }

  @codes ~w(
    not_found
    compensation_action_not_found
    unsupported_compensation_version
    compensation_plan_conflict
    invalid_compensation_plan
    compensation_action_outcome_conflict
    compensation_open
    compensation_closed
    intervention_conflict
    resolution_conflict
    invalid_resolution
    run_not_pending
    not_acquired
    lease_holder_mismatch
  )

  @modules [
    CompensationNotFoundError,
    CompensationActionNotFoundError,
    UnsupportedCompensationVersionError,
    CompensationPlanConflictError,
    InvalidCompensationPlanError,
    CompensationActionOutcomeConflictError,
    CompensationOpenError,
    CompensationClosedError,
    CompensationInterventionConflictError,
    ResolutionConflictError,
    InvalidResolutionError,
    CompensationRunNotPendingError,
    CompensationNotAcquiredError,
    CompensationLeaseHolderMismatchError
  ]

  @doc false
  @spec from_reason(term(), map(), String.t() | nil) :: Exception.t() | nil
  def from_reason(reason, request_data \\ %{}, kind \\ nil)

  def from_reason({status, reason_kind, data}, _request_data, kind) when is_integer(status) do
    kind = kind || to_string(reason_kind)
    code = code(data)
    record = retained_record(data)

    case code do
      "not_found" ->
        if String.starts_with?(to_string(reason_kind), "compensation.") or
             String.starts_with?(to_string(kind), "compensation.") do
          build(CompensationNotFoundError, code, status, kind, data, record)
        end

      "compensation_action_not_found" ->
        build(CompensationActionNotFoundError, code, status, kind, data, record)

      "unsupported_compensation_version" ->
        build(UnsupportedCompensationVersionError, code, status, kind, data, record)

      "compensation_plan_conflict" ->
        build(CompensationPlanConflictError, code, status, kind, data, record)

      "invalid_compensation_plan" ->
        build(InvalidCompensationPlanError, code, status, kind, data, record)

      "compensation_action_outcome_conflict" ->
        build(CompensationActionOutcomeConflictError, code, status, kind, data, record)

      "compensation_open" ->
        build(CompensationOpenError, code, status, kind, data, record)

      "compensation_closed" ->
        build(CompensationClosedError, code, status, kind, data, record)

      "intervention_conflict" ->
        build(CompensationInterventionConflictError, code, status, kind, data, record)

      "resolution_conflict" ->
        build(ResolutionConflictError, code, status, kind, data, record)

      "invalid_resolution" ->
        build(InvalidResolutionError, code, status, kind, data, record)

      "run_not_pending" ->
        build(CompensationRunNotPendingError, code, status, kind, data, record)

      "not_acquired" ->
        build(CompensationNotAcquiredError, code, status, kind, data, record)

      "lease_holder_mismatch" ->
        build(CompensationLeaseHolderMismatchError, code, status, kind, data, record)

      _ ->
        nil
    end
  end

  def from_reason(%module{} = error, _request_data, _kind) when module in @modules, do: error
  def from_reason(_reason, _request_data, _kind), do: nil

  @doc false
  @spec code_from_message(term()) :: String.t() | nil
  def code_from_message(message) when is_binary(message) do
    case Regex.run(~r/\bfailed: ([a-z][a-z0-9_]*): /, message) do
      [_, code] when code in @codes -> code
      _ -> nil
    end
  end

  def code_from_message(_message), do: nil

  defp build(module, code, status, kind, data, record) do
    struct!(module, status: status, kind: kind, data: data, record: record, compensation: record)
    |> Map.put(:code, code)
  end

  defp retained_record(data) do
    case value(data, "compensation", :compensation) do
      record when is_map(record) -> Compensation.normalize_record(record)
      _ -> nil
    end
  end

  defp code(data) when is_map(data) do
    direct = normalize_code(value(data, "code", :code))

    cond do
      direct in @codes ->
        direct

      is_binary(value(data, "message", :message)) ->
        code_from_message(value(data, "message", :message))

      true ->
        nested_code(data)
    end
  end

  defp code(data) when is_binary(data), do: code_from_message(data)
  defp code(_data), do: nil

  defp nested_code(data) do
    Enum.find_value(["action", :action, "data", :data], fn key ->
      case Map.get(data, key) do
        nested when is_map(nested) -> code(nested)
        _ -> nil
      end
    end)
  end

  defp normalize_code(code) when is_atom(code) and not is_nil(code), do: Atom.to_string(code)
  defp normalize_code(code), do: code

  defp value(map, string_key, atom_key) when is_map(map) do
    cond do
      Map.has_key?(map, string_key) -> Map.get(map, string_key)
      Map.has_key?(map, atom_key) -> Map.get(map, atom_key)
      true -> nil
    end
  end

  defp value(_map, _string_key, _atom_key), do: nil
end
