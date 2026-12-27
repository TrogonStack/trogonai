defmodule DurableNats.ActorPayload do
  @moduledoc false
  alias DurableNats.Codec
  alias DurableNats.Object.Wire
  alias DurableNats.Protection.Canonical

  def state_id(%{name: name, key: key}) do
    if String.contains?(name, "/") or String.contains?(key, "/") do
      "actor-v2/#{state_component(name)}/#{state_component(key)}"
    else
      "actor/#{name}/#{key}"
    end
  end

  defp state_component(part) do
    part |> String.replace("%", "%25") |> String.replace("/", "%2F")
  end

  def encode(actor, value, id, field \\ :value, order \\ :default) do
    Wire.validate_json!(value)

    case actor.client.payload_protection do
      nil ->
        if order == :sorted do
          %{"data" => value |> sorted() |> Jason.encode!() |> Base.url_encode64(padding: false)}
        else
          Wire.encode(value)
        end

      _ ->
        opts = Codec.context_opts(actor.client, promise_id: id, field: field)
        %{data: data, headers: headers} = Codec.encode(value, opts)
        %{"data" => data, "headers" => headers}
    end
  end

  def decode(value, id, field, opts) do
    if Codec.protected?(opts) do
      if Wire.value?(value) and Wire.identifier?(value["data"]) do
        Codec.decode_safe(value, Keyword.merge(opts, promise_id: id, field: field))
      else
        {:error, :invalid_object_reply}
      end
    else
      Wire.decode(value)
    end
  end

  def matches?(value, id, input, opts) do
    case decode(value, id, :param, opts) do
      {:ok, decoded} -> Canonical.encode(decoded) == Canonical.encode(input)
      _ -> false
    end
  end

  defp sorted(value) when is_map(value) do
    value
    |> Enum.sort()
    |> Enum.map(fn {key, item} -> {key, sorted(item)} end)
    |> Jason.OrderedObject.new()
  end

  defp sorted(value) when is_list(value), do: Enum.map(value, &sorted/1)
  defp sorted(value), do: value
end
