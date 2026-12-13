defmodule DurableNats.EngineDiscovery do
  @moduledoc false

  alias DurableNats.{
    Client,
    EngineIncompatibleError,
    EngineInfo,
    EngineUnavailableError,
    NatsTransport,
    PayloadTooLargeError
  }

  @kind EngineInfo.kind()

  @spec discover(Client.t(), keyword()) ::
          {:ok, EngineInfo.t()} | {:error, term()}
  def discover(%Client{} = client, opts \\ []) do
    transport = Keyword.get(opts, :transport, :connect)

    case request(client, transport) do
      {:ok, response} ->
        from_response(response)

      {:error, %PayloadTooLargeError{} = error} ->
        {:error, error}

      {:error, {status, kind, data}} when is_integer(status) ->
        from_status(status, kind, data)

      {:error, {:malformed_reply, _reason}} ->
        incompatible("engine returned a malformed discovery reply")

      {:error, reason} ->
        unavailable(reason)
    end
  end

  @doc false
  @spec discovery_error?(term()) :: boolean()
  def discovery_error?(%EngineIncompatibleError{}), do: true
  def discovery_error?(%EngineUnavailableError{}), do: true
  def discovery_error?(_reason), do: false

  defp request(%Client{} = client, :connect) do
    Client.raw_request(client, @kind, %{})
  end

  defp request(%Client{} = client, :nats) do
    NatsTransport.request(client, @kind, %{}, client.request_timeout_ms)
  end

  defp request(_client, transport), do: {:error, {:invalid_discovery_transport, transport}}

  defp from_response(%{head: %{status: status}} = response) when is_integer(status) do
    if status >= 400 do
      from_status(status, Map.get(response, :kind, @kind), Map.get(response, :data))
    else
      from_data(Map.get(response, :data))
    end
  end

  defp from_response(%{data: data}), do: from_data(data)
  defp from_response(data) when is_map(data), do: from_data(data)
  defp from_response(_response), do: incompatible("engine returned a malformed discovery reply")

  defp from_data(data) do
    case EngineInfo.from_wire(data) do
      {:ok, info} ->
        {:ok, info}

      {:error, _reason} ->
        incompatible("engine returned invalid discovery data")
    end
  end

  defp from_status(status, _kind, _data) when status in [400, 404, 501] do
    incompatible("engine does not support #{@kind}: status=#{status}", status)
  end

  defp from_status(status, _kind, _data)
       when status == 0 or status in [408, 429] or status >= 500 do
    unavailable("engine discovery failed: status=#{status}", status)
  end

  defp from_status(status, kind, data), do: {:error, {status, kind, data}}

  defp incompatible(message, status \\ nil) do
    {:error,
     %EngineIncompatibleError{
       message: message,
       missing_capabilities: MapSet.new(),
       engine_info: nil,
       status: status
     }}
  end

  defp unavailable(reason, status \\ nil) do
    message =
      if is_binary(reason), do: reason, else: "engine discovery unavailable: #{inspect(reason)}"

    {:error, %EngineUnavailableError{message: message, reason: reason, status: status}}
  end
end
