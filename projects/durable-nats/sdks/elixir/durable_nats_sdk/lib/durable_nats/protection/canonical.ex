defmodule DurableNats.Protection.Canonical do
  @moduledoc false

  @max_safe_integer 9_007_199_254_740_991
  @max_float 1.7976931348623157e308

  @spec encode(term()) :: binary()
  def encode(value), do: IO.iodata_to_binary(encode_iodata(value))

  @spec decode(binary()) :: {:ok, term()} | :error
  def decode(raw) when is_binary(raw) do
    case do_decode(raw, 0) do
      {value, size} when size == byte_size(raw) -> {:ok, value}
      _ -> :error
    end
  rescue
    _ -> :error
  end

  def decode(_raw), do: :error

  defp encode_iodata(nil), do: <<0x00>>
  defp encode_iodata(false), do: <<0x01>>
  defp encode_iodata(true), do: <<0x02>>

  defp encode_iodata(value) when is_integer(value) do
    if abs(value) > @max_safe_integer, do: raise(ArgumentError, "unsafe integer")
    <<0x03, value * 1.0::float-64-big>>
  end

  defp encode_iodata(value) when is_float(value) do
    unless value == value and abs(value) <= @max_float do
      raise ArgumentError, "non-finite number"
    end

    if value == trunc(value) and abs(value) > @max_safe_integer do
      raise ArgumentError, "unsafe integer"
    end

    normalized = if value == 0.0, do: 0.0, else: value
    <<0x03, normalized::float-64-big>>
  end

  defp encode_iodata(value) when is_binary(value) do
    unless String.valid?(value), do: raise(ArgumentError, "invalid UTF-8")
    [<<0x04>>, u32(byte_size(value)), value]
  end

  defp encode_iodata(value) when is_atom(value) do
    value |> Atom.to_string() |> encode_iodata()
  end

  defp encode_iodata(value) when is_list(value) do
    if value != [] and Keyword.keyword?(value) do
      value |> Map.new() |> encode_iodata()
    else
      [<<0x05>>, u32(length(value)), Enum.map(value, &encode_iodata/1)]
    end
  end

  defp encode_iodata(%{__struct__: _} = value) do
    value
    |> Jason.encode!()
    |> Jason.decode!()
    |> encode_iodata()
  end

  defp encode_iodata(value) when is_map(value) do
    entries =
      value
      |> Enum.map(fn {key, entry} -> {object_key(key), entry} end)
      |> Enum.sort_by(fn {key, _entry} -> key end)

    ensure_unique_keys!(entries)

    encoded =
      Enum.map(entries, fn {key, entry} ->
        [u32(byte_size(key)), key, encode_iodata(entry)]
      end)

    [<<0x06>>, u32(length(entries)), encoded]
  end

  defp encode_iodata(_value), do: raise(ArgumentError, "value is not JSON-compatible")

  defp object_key(key) when is_binary(key) do
    unless String.valid?(key), do: raise(ArgumentError, "invalid UTF-8 object key")
    key
  end

  defp object_key(key) when is_atom(key), do: Atom.to_string(key)
  defp object_key(key) when is_integer(key), do: Integer.to_string(key)
  defp object_key(_key), do: raise(ArgumentError, "object keys must be strings")

  defp ensure_unique_keys!(entries) do
    entries
    |> Enum.chunk_every(2, 1, :discard)
    |> Enum.each(fn
      [{key, _}, {key, _}] -> raise ArgumentError, "duplicate object key"
      _ -> :ok
    end)
  end

  defp u32(value) when is_integer(value) and value >= 0 and value <= 0xFFFFFFFF do
    <<value::unsigned-big-32>>
  end

  defp u32(_value), do: raise(ArgumentError, "length is out of range")

  defp do_decode(raw, offset) do
    case raw do
      <<_::binary-size(^offset), 0x00, _::binary>> ->
        {nil, offset + 1}

      <<_::binary-size(^offset), 0x01, _::binary>> ->
        {false, offset + 1}

      <<_::binary-size(^offset), 0x02, _::binary>> ->
        {true, offset + 1}

      <<_::binary-size(^offset), 0x03, number::binary-size(8), _::binary>> ->
        decode_number(number, offset + 9)

      <<_::binary-size(^offset), 0x04, _::binary>> ->
        decode_string(raw, offset + 1, :value)

      <<_::binary-size(^offset), 0x05, count::unsigned-big-32, _::binary>> ->
        decode_array(raw, offset + 5, count, [])

      <<_::binary-size(^offset), 0x06, count::unsigned-big-32, _::binary>> ->
        decode_object(raw, offset + 5, count, nil, %{})

      _ ->
        :error
    end
  end

  defp decode_number(<<sign::1, _::bitstring>> = raw, next) do
    value =
      case raw do
        <<number::float-64-big>> -> number
        _ -> :error
      end

    cond do
      value == :error ->
        :error

      value != value or abs(value) > @max_float ->
        :error

      value == 0.0 and sign == 1 ->
        :error

      value == trunc(value) and abs(value) > @max_safe_integer ->
        :error

      true ->
        {value, next}
    end
  end

  defp decode_string(raw, offset, mode) do
    case raw do
      <<_::binary-size(^offset), length::unsigned-big-32, _::binary>> ->
        start = offset + 4

        case raw do
          <<_::binary-size(^start), bytes::binary-size(^length), _::binary>> ->
            if String.valid?(bytes) do
              value = if mode == :key, do: bytes, else: bytes
              {value, start + length}
            else
              :error
            end

          _ ->
            :error
        end

      _ ->
        :error
    end
  end

  defp decode_array(_raw, offset, 0, acc), do: {Enum.reverse(acc), offset}

  defp decode_array(raw, offset, count, acc) do
    case do_decode(raw, offset) do
      {value, next} -> decode_array(raw, next, count - 1, [value | acc])
      :error -> :error
    end
  end

  defp decode_object(_raw, offset, 0, _previous, acc), do: {acc, offset}

  defp decode_object(raw, offset, count, previous, acc) do
    with {key, value_offset} <- decode_string(raw, offset, :key),
         true <- is_nil(previous) or previous < key,
         {value, next} <- do_decode(raw, value_offset) do
      decode_object(raw, next, count - 1, key, Map.put(acc, key, value))
    else
      _ -> :error
    end
  end
end
