defmodule DurableNats.Object.Transport do
  @moduledoc false
  alias DurableNats.{Client, NatsTransport}

  def request(%{client: client, transport: transport}, kind, data) do
    client =
      case {kind, data} do
        {kind, %{"action" => "renew", "leaseMs" => lease}}
        when kind in ["object.turn", "object.invoke"] ->
          %{client | request_timeout_ms: min(client.request_timeout_ms, div(lease, 3))}

        _ ->
          client
      end

    reply =
      case transport do
        :connect -> Client.raw_request(client, kind, data)
        :nats when is_function(client.transport, 2) -> Client.raw_request(client, kind, data)
        :nats -> NatsTransport.request(client, kind, data, client.request_timeout_ms)
      end

    case reply do
      {:ok, %{kind: ^kind, head: %{status: 200}, data: body}} when is_map(body) ->
        {:ok, body}

      {:ok, %{data: body} = envelope} when map_size(envelope) == 1 and is_map(body) ->
        {:ok, body}

      {:ok, _} ->
        {:error, :invalid_object_reply}

      {:error, {409, ^kind, description}} = error ->
        code =
          case description do
            %{"code" => code} ->
              code

            message when is_binary(message) ->
              case String.split(message, ": ", parts: 3) do
                [^kind, code, _] -> code
                [code] -> code
                _ -> nil
              end

            _ ->
              nil
          end

        case code do
          "invocation_conflict" -> {:error, :invocation_conflict}
          "command_conflict" -> {:error, :command_conflict}
          "turn_busy" -> {:error, :turn_busy}
          "turn_lost" -> {:error, :turn_lost}
          _ -> error
        end

      {:error, _} = error ->
        error
    end
  end
end
