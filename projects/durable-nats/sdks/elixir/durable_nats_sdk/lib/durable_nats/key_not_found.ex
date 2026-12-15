defmodule DurableNats.KeyNotFound do
  @moduledoc "The key alias named by a protected value is not configured."

  defexception [:reason, :alias, :origin, :field, :promise_id]

  @type t :: %__MODULE__{
          reason: atom() | String.t(),
          alias: String.t() | nil,
          origin: String.t() | nil,
          field: String.t() | nil,
          promise_id: String.t() | nil
        }

  @impl true
  def message(%{reason: reason}) do
    "protected payload key not found: #{safe_reason(reason)}"
  end

  defp safe_reason(:key_not_found), do: "key_not_found"
  defp safe_reason("key_not_found"), do: "key_not_found"
  defp safe_reason(_reason), do: "key_not_found"
end
