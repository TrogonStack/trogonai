defmodule DurableNats.Codec do
  @moduledoc false

  @doc "Encode a value to wire format: JSON -> base64url-nopad -> %{data: str}."
  @spec encode(term()) :: map()
  def encode(nil), do: %{}

  def encode(value) do
    data =
      value
      |> Jason.encode!()
      |> Base.url_encode64(padding: false)

    %{data: data}
  end

  @doc "Lowercase hex SHA-256 of the JSON bytes of a value, as encoded by `encode/1`."
  @spec digest(term()) :: String.t()
  def digest(value) do
    :sha256
    |> :crypto.hash(Jason.encode!(value))
    |> Base.encode16(case: :lower)
  end

  @doc "Decode a wire value map back to an Elixir term."
  @spec decode(map()) :: term()
  def decode(%{data: d}) when is_binary(d) and d != "", do: decode_b64(d)
  def decode(%{"data" => d}) when is_binary(d) and d != "", do: decode_b64(d)
  def decode(_), do: nil

  @doc "Decode a wire value without raising on malformed persisted data."
  @spec decode_safe(term()) :: {:ok, term()} | {:error, Exception.t()}
  def decode_safe(value) do
    {:ok, decode(value)}
  rescue
    exception -> {:error, exception}
  end

  @doc "Decode a promise param into the argument list passed to a function."
  @spec decode_args(term()) :: list()
  def decode_args(%{data: _} = value), do: to_args(decode(value))
  def decode_args(%{"data" => _} = value), do: to_args(decode(value))
  def decode_args(_), do: []

  @doc "Decode function arguments without raising on malformed persisted data."
  @spec decode_args_safe(term()) :: {:ok, list()} | {:error, Exception.t()}
  def decode_args_safe(value) do
    case decode_safe(value) do
      {:ok, decoded} -> {:ok, to_args(decoded)}
      {:error, _} = error -> error
    end
  end

  defp to_args(args) when is_list(args), do: args
  defp to_args(nil), do: []
  defp to_args(other), do: [other]

  defp decode_b64(d) do
    d
    |> Base.url_decode64!(padding: false)
    |> Jason.decode!()
  end
end
