defmodule DurableNats.PayloadTooLargeError do
  @moduledoc """
  A request or stored value exceeded a transport or engine state limit.

  `operation` is the protocol operation that was refused, `size` is the
  observed encoded size in bytes when it is known, `limit` is the byte limit
  that was hit, and `kind` is `:transport` for a broker or HTTP body limit or
  `:state` for the engine state budget. The payload itself is never retained.

  The error is not retryable. Store the value externally and pass a small
  reference, size, and digest instead.
  """

  @code "payload_too_large"

  defexception code: @code, operation: nil, size: nil, limit: nil, kind: nil

  @type kind :: :transport | :state

  @type t :: %__MODULE__{
          code: String.t(),
          operation: String.t() | nil,
          size: non_neg_integer() | nil,
          limit: pos_integer() | nil,
          kind: kind() | nil
        }

  @doc "Return the stable machine-readable error code."
  @spec code() :: String.t()
  def code, do: @code

  @impl true
  def message(%{operation: operation, size: size, limit: limit, kind: kind}) do
    observed =
      case size do
        bytes when is_integer(bytes) -> "#{bytes} bytes observed"
        _ -> "observed size unknown"
      end

    "#{operation} refused with #{@code}: #{kind} limit #{limit} bytes, #{observed}; " <>
      "store the value externally and pass a reference, size, and digest"
  end
end
