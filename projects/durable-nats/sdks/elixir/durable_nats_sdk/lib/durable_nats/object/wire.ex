defmodule DurableNats.Object.Wire do
  @moduledoc false

  alias DurableNats.Codec
  alias DurableNats.Protection.Canonical

  @max_version 9_007_199_254_740_991
  @invalid {:error, :invalid_object_reply}

  def identifier?(s),
    do: is_binary(s) and s != "" and String.valid?(s) and not String.contains?(s, <<0>>)

  def version?(n), do: is_integer(n) and n >= 0 and n <= @max_version

  def fingerprint?(s),
    do: is_binary(s) and byte_size(s) == 64 and Regex.match?(~r/\A[0-9a-f]{64}\z/, s)

  def fingerprint(name, key, method, input) do
    command = if input == :no_input, do: [name, key, method], else: [name, key, method, input]
    :crypto.hash(:sha256, Canonical.encode(command)) |> Base.encode16(case: :lower)
  end

  def validate_json!(value) do
    unless json?(value),
      do: raise(ArgumentError, "objects require JSON values with string keys and safe numbers")
  end

  defp json?(value) when is_number(value), do: trunc(value) != value or abs(value) <= @max_version
  defp json?(value) when is_binary(value), do: String.valid?(value)
  defp json?(value) when is_list(value), do: Enum.all?(value, &json?/1)

  defp json?(%_{}), do: false

  defp json?(value) when is_map(value),
    do: Enum.all?(value, fn {k, v} -> is_binary(k) and String.valid?(k) and json?(v) end)

  defp json?(value), do: value in [nil, false, true]

  def value?(value) when is_map(value) do
    Enum.all?(value, fn
      {"data", data} ->
        is_binary(data) and String.valid?(data)

      {"headers", headers} when is_map(headers) ->
        Enum.all?(headers, fn {k, v} ->
          is_binary(k) and is_binary(v) and String.valid?(k) and String.valid?(v)
        end)

      _ ->
        false
    end)
  end

  def value?(_), do: false

  def encode(value) do
    validate_json!(value)
    %{"data" => Base.url_encode64(Jason.encode!(value), padding: false)}
  end

  def decode(%{"data" => encoded} = wire) when is_binary(encoded) and encoded != "" do
    if value?(wire) do
      value = Codec.decode(wire)
      if json?(value), do: {:ok, value}, else: @invalid
    else
      @invalid
    end
  rescue
    _ in [ArgumentError, Jason.DecodeError, DurableNats.UnsupportedEnvelope] -> @invalid
  end

  def decode(_), do: @invalid

  defp version(number) when is_binary(number) and byte_size(number) <= 16 do
    case Integer.parse(number) do
      {n, ""} -> if Integer.to_string(n) == number, do: version(n), else: :invalid
      _ -> :invalid
    end
  end

  defp version(n), do: if(version?(n), do: n, else: :invalid)

  def snapshot(data, initial_state, fingerprint) do
    version = version(data["version"])
    receipt = data["receipt"]

    cond do
      version == :invalid ->
        @invalid

      version == 0 and (Map.has_key?(data, "state") or Map.has_key?(data, "receipt")) ->
        @invalid

      version == 0 ->
        {:ok, initial_state, 0, nil}

      Map.has_key?(data, "receipt") and
          (is_nil(fingerprint) or not is_map(receipt) or
             version(receipt["version"]) not in 1..version) ->
        @invalid

      true ->
        with {:ok, state} <- decode(data["state"]), do: {:ok, state, version, receipt}
    end
  end

  def commit(address, version, state, result, fingerprint) do
    data = Map.merge(address, %{"expectedVersion" => version, "state" => encode(state)})

    if fingerprint,
      do: Map.merge(data, %{"fingerprint" => fingerprint, "result" => encode(result)}),
      else: data
  end

  def outcome(%{"committed" => false, "duplicate" => false} = data, expected, _, _) do
    current = version(data["version"])

    if current != :invalid and current > expected and not Map.has_key?(data, "receipt"),
      do: :stale,
      else: @invalid
  end

  def outcome(
        %{"committed" => true, "duplicate" => duplicate} = data,
        expected,
        fingerprint,
        result
      )
      when is_boolean(duplicate) do
    current = version(data["version"])
    receipt = data["receipt"]

    cond do
      current == :invalid or current == 0 -> @invalid
      not duplicate and current != expected + 1 -> @invalid
      is_nil(fingerprint) and (duplicate or Map.has_key?(data, "receipt")) -> @invalid
      is_nil(fingerprint) -> {:ok, result}
      not is_map(receipt) or version(receipt["version"]) != current -> @invalid
      true -> recall(receipt, fingerprint)
    end
  end

  def outcome(_, _, _, _), do: @invalid

  def recall(receipt, fingerprint) do
    cond do
      not fingerprint?(receipt["fingerprint"]) -> @invalid
      receipt["fingerprint"] != fingerprint -> {:error, :command_conflict}
      Map.has_key?(receipt, "result") -> decode(receipt["result"])
      true -> {:ok, nil}
    end
  end
end
