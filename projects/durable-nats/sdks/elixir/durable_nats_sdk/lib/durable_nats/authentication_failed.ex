defmodule DurableNats.AuthenticationFailed do
  @moduledoc "Authenticated decryption failed for a protected value."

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
    "protected payload authentication failed: #{safe_reason(reason)}"
  end

  defp safe_reason(:authentication_failed), do: "authentication_failed"
  defp safe_reason("authentication_failed"), do: "authentication_failed"
  defp safe_reason(_reason), do: "authentication_failed"
end
