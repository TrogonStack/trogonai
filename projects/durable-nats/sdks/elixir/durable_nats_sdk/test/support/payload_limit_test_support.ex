defmodule DurableNats.PayloadLimitTestSupport.FakeNats do
  @moduledoc false
  use GenServer

  def start_link(opts), do: GenServer.start(__MODULE__, opts)

  @impl true
  def init(opts) do
    {:ok,
     %{
       max_payload: Keyword.get(opts, :max_payload, 1_048_576),
       owner: Keyword.fetch!(opts, :owner),
       reply: Keyword.get(opts, :reply)
     }}
  end

  @impl true
  def handle_call(:max_payload, _from, state), do: {:reply, {:ok, state.max_payload}, state}

  def handle_call({:subscribe, subject, _group}, _from, state) do
    send(state.owner, {:nats_subscribed, subject})
    {:reply, {:ok, make_ref()}, state}
  end

  def handle_call({:unsubscribe, _subscription_id}, _from, state),
    do: {:reply, :ok, state}

  def handle_call({:publish, subject, payload, opts}, {caller, _tag}, state) do
    send(state.owner, {:nats_published, subject, payload, opts})
    if state.reply, do: state.reply.(payload, opts, caller)
    {:reply, :ok, state}
  end
end

defmodule DurableNats.PayloadLimitTestSupport.HTTPServer do
  @moduledoc false

  def start(owner, response) do
    {:ok, listener} = :gen_tcp.listen(0, [:binary, active: false, reuseaddr: true])
    {:ok, port} = :inet.port(listener)
    pid = spawn(fn -> accept_loop(listener, owner, response) end)
    %{port: port, pid: pid, listener: listener}
  end

  def stop(%{pid: pid, listener: listener}) do
    Process.exit(pid, :kill)
    :gen_tcp.close(listener)
    :ok
  end

  defp accept_loop(listener, owner, response) do
    case :gen_tcp.accept(listener) do
      {:ok, socket} ->
        spawn(fn -> serve(socket, owner, response) end)
        accept_loop(listener, owner, response)

      {:error, _reason} ->
        :ok
    end
  end

  defp serve(socket, owner, response) do
    case read_request(socket, "") do
      {:ok, request} ->
        send(owner, {:http_request, request})
        {status, body} = response
        body = if is_binary(body), do: body, else: Jason.encode!(body)

        :gen_tcp.send(socket, [
          "HTTP/1.1 #{status} Test\r\n",
          "content-type: application/json\r\n",
          "content-length: #{byte_size(body)}\r\n",
          "connection: close\r\n\r\n",
          body
        ])

        :gen_tcp.close(socket)

      :error ->
        :gen_tcp.close(socket)
    end
  end

  defp read_request(socket, acc) do
    case :gen_tcp.recv(socket, 0, 5_000) do
      {:ok, data} ->
        acc = acc <> data

        case parse_request(acc) do
          {:ok, request} -> {:ok, request}
          :more -> read_request(socket, acc)
        end

      {:error, _reason} ->
        :error
    end
  end

  defp parse_request(acc) do
    case :binary.match(acc, "\r\n\r\n") do
      :nomatch ->
        :more

      {header_end, _length} ->
        header = binary_part(acc, 0, header_end)
        body_start = header_end + 4

        content_length =
          case Regex.run(~r/content-length:\s*(\d+)/i, header) do
            [_, value] -> String.to_integer(value)
            _ -> 0
          end

        if byte_size(acc) >= body_start + content_length do
          {:ok, binary_part(acc, body_start, content_length)}
        else
          :more
        end
    end
  end
end
