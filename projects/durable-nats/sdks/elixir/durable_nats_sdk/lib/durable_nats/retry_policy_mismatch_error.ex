defmodule DurableNats.RetryPolicyMismatchError do
  @moduledoc """
  The engine retained a retry budget owned by a different registered policy.

  The worker rejects the run instead of executing under an incompatible
  budget. The rejection value carries the `retry_policy_mismatch` code in the
  `workflow:error` header and a JSON description in the `error` header.
  """

  @code "retry_policy_mismatch"

  defexception [
    :task_id,
    :version,
    :expected_policy_id,
    :provided_policy_id,
    :reason,
    :message
  ]

  @type t :: %__MODULE__{
          task_id: String.t(),
          version: non_neg_integer(),
          expected_policy_id: String.t() | nil,
          provided_policy_id: String.t() | nil,
          reason: term(),
          message: String.t()
        }

  @spec code() :: String.t()
  def code, do: @code

  @spec new(String.t(), non_neg_integer(), String.t() | nil, String.t() | nil, term()) :: t()
  def new(task_id, version, expected_policy_id, provided_policy_id, reason) do
    %__MODULE__{
      task_id: task_id,
      version: version,
      expected_policy_id: expected_policy_id,
      provided_policy_id: provided_policy_id,
      reason: reason,
      message: message(task_id, version, expected_policy_id, provided_policy_id)
    }
  end

  @spec from_reason(String.t(), non_neg_integer(), term()) :: t() | nil
  def from_reason(task_id, version, {409, _kind, data}) do
    case mismatch_ids(data) do
      {:ok, expected_policy_id, provided_policy_id} ->
        new(task_id, version, expected_policy_id, provided_policy_id, data)

      :error ->
        nil
    end
  end

  def from_reason(_task_id, _version, _reason), do: nil

  @spec to_value(t()) :: map()
  def to_value(%__MODULE__{} = error) do
    details =
      %{
        "name" => "RetryPolicyMismatchError",
        "code" => @code,
        "message" => Exception.message(error)
      }
      |> put_policy("expectedPolicyId", error.expected_policy_id)
      |> put_policy("providedPolicyId", error.provided_policy_id)

    %{headers: %{"workflow:error" => @code, "error" => Jason.encode!(details)}}
  end

  defp mismatch_ids(%{} = data) do
    code = Map.get(data, "code") || Map.get(data, :code)

    if code == @code do
      expected = Map.get(data, "expectedPolicyId") || Map.get(data, :expectedPolicyId)
      provided = Map.get(data, "providedPolicyId") || Map.get(data, :providedPolicyId)
      {:ok, string_or_nil(expected), string_or_nil(provided)}
    else
      :error
    end
  end

  defp mismatch_ids(data) when is_binary(data) do
    if String.contains?(data, @code), do: {:ok, nil, nil}, else: :error
  end

  defp mismatch_ids(_data), do: :error

  defp string_or_nil(value) when is_binary(value), do: value
  defp string_or_nil(_value), do: nil

  defp message(task_id, version, expected, provided) do
    "retry policy mismatch on task #{task_id} version #{version}: " <>
      "retained #{expected || "unknown"}, worker registered #{provided || "unknown"}"
  end

  defp put_policy(details, _key, nil), do: details
  defp put_policy(details, key, value), do: Map.put(details, key, value)
end
