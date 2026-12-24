defmodule DurableNats.UnsupportedEnvelope do
  @moduledoc "A protected value is missing, malformed, or outside the contract."

  @reasons ~w(
    invalid_value
    invalid_headers
    invalid_key_alias
    forbidden_clear_metadata
    missing_key_alias
    missing_envelope
    invalid_field
    invalid_envelope_encoding
    malformed_envelope
    unsupported_version
    unsupported_algorithm
    invalid_nonce
    invalid_ciphertext
    invalid_tag
    invalid_envelope
    invalid_plaintext
    invalid_fingerprint
    schedule_binding_unsupported
    protection_not_configured
  )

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
    "unsupported protected payload envelope: #{safe_reason(reason)}"
  end

  defp safe_reason(reason) when is_atom(reason), do: safe_reason(Atom.to_string(reason))
  defp safe_reason(reason) when is_binary(reason) and reason in @reasons, do: reason
  defp safe_reason(_reason), do: "unsupported_envelope"
end
