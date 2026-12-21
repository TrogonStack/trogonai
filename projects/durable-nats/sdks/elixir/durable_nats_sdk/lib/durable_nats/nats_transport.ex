defmodule DurableNats.NatsTransport do
  @moduledoc false

  alias DurableNats.{Client, LazyNats, PayloadLimit, Wire}

  @doc false
  @spec request(Client.t(), String.t(), map(), timeout(), keyword()) ::
          {:ok, Wire.response_envelope()} | {:error, term()}
  def request(%Client{} = client, kind, data, timeout, opts \\ []) do
    try do
      do_request(client, kind, data, timeout, opts)
    catch
      :exit, reason -> {:error, {:nats_transport_exit, reason}}
    end
  end

  defp do_request(client, kind, data, timeout, opts) do
    origin = client.origin || ""
    corr_id = new_corr_id()
    inbox = "_INBOX.durable." <> new_corr_id()
    subject = Client.publish_subject(origin)
    payload = kind |> Wire.build_envelope(corr_id, data, origin, opts) |> Jason.encode!()
    headers = [{"Workflow-Reply-To", inbox}]

    with :ok <- check_payload(client, kind, payload, headers),
         {:ok, subscription_id} <- LazyNats.subscribe(client.lazy_nats, inbox) do
      try do
        with :ok <- LazyNats.publish(client.lazy_nats, subject, payload, headers: headers) do
          await_reply(inbox, kind, timeout)
        end
      after
        safe_unsubscribe(client.lazy_nats, subscription_id)
      end
    else
      {:error, _reason} = error -> error
    end
  end

  defp check_payload(client, kind, payload, headers) do
    case LazyNats.max_payload(client.lazy_nats) do
      {:ok, limit} ->
        size = PayloadLimit.nats_request_size(payload, headers)
        PayloadLimit.check(kind, size, limit, :transport)

      {:error, reason} ->
        {:error, {:max_payload_unavailable, reason}}
    end
  end

  defp safe_unsubscribe(nats, subscription_id) do
    LazyNats.unsubscribe(nats, subscription_id)
  catch
    :exit, _ -> :ok
  end

  defp await_reply(inbox, kind, timeout) do
    receive do
      {:msg, %{topic: ^inbox, status: status, description: description}}
      when is_binary(status) ->
        case Integer.parse(status) do
          {code, _} -> {:error, {code, kind, description}}
          :error -> {:error, {:nats_status, status, description}}
        end

      {:msg, %{topic: ^inbox, body: body}} ->
        case Jason.decode(body) do
          {:ok, raw} ->
            if valid_envelope?(raw) do
              response = Wire.decode_response(raw)

              if response.head.status >= 400 do
                PayloadLimit.map_reply(kind, response.head.status, response.data)
              else
                {:ok, response}
              end
            else
              {:error, {:malformed_reply, {:invalid_envelope, raw}}}
            end

          {:error, reason} ->
            {:error, {:malformed_reply, reason}}
        end
    after
      timeout ->
        {:error, :timeout}
    end
  end

  defp valid_envelope?(raw) when is_map(raw) do
    head = raw["head"] || raw[:head]
    kind = raw["kind"] || raw[:kind]

    is_map(head) and is_integer(head["status"] || head[:status]) and is_binary(kind)
  end

  defp valid_envelope?(_raw), do: false

  defp new_corr_id do
    :crypto.strong_rand_bytes(16) |> Base.encode16(case: :lower)
  end
end
