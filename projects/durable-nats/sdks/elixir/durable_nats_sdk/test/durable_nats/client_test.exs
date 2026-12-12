defmodule DurableNats.ClientTest do
  use ExUnit.Case, async: true

  alias DurableNats.Client

  @receive_timeout 5_000
  @request_timeout 500

  test "connect stores a positive complete request timeout" do
    assert {:ok, client} =
             Client.connect("nats://127.0.0.1:1", "http://127.0.0.1:1", request_timeout_ms: 37)

    assert client.request_timeout_ms == 37
    assert :ok == Client.stop(client)
  end

  test "connect rejects an invalid request timeout" do
    assert {:error, {:invalid_request_timeout, 0}} =
             Client.connect("nats://127.0.0.1:1", "http://127.0.0.1:1", request_timeout_ms: 0)
  end

  test "raw Connect requests return an unknown outcome after the complete budget" do
    parent = self()
    {:ok, listener} = :gen_tcp.listen(0, [:binary, active: false, reuseaddr: true])
    {:ok, {_, port}} = :inet.sockname(listener)

    server =
      spawn(fn ->
        case :gen_tcp.accept(listener) do
          {:ok, socket} ->
            {:ok, _request} = :gen_tcp.recv(socket, 0)
            send(parent, {:request_received, System.monotonic_time(:millisecond)})

            receive do
              :stop -> :ok
            end

            :gen_tcp.close(socket)

          {:error, :closed} ->
            :ok
        end
      end)

    on_exit(fn ->
      send(server, :stop)
      :gen_tcp.close(listener)
    end)

    client = %Client{
      http_url: "http://127.0.0.1:#{port}",
      origin: "test",
      request_timeout_ms: @request_timeout
    }

    request =
      Task.async(fn ->
        result = Client.raw_request(client, "promise.get", %{"id" => "p1"})
        {result, System.monotonic_time(:millisecond)}
      end)

    assert_receive {:request_received, received_at}, @receive_timeout

    assert {{:error, {:request_timeout, @request_timeout, "promise.get"}}, finished_at} =
             Task.await(request, @receive_timeout)

    elapsed = finished_at - received_at
    assert elapsed < 5_000
  end

  test "malformed suspend actions fail before the HTTP request" do
    {:ok, client} = Client.connect("nats://127.0.0.1:1", "http://127.0.0.1:1")

    assert {:error, {:invalid_request, "task.suspend", %Jason.DecodeError{}}} =
             Client.raw_request(client, "task.suspend", %{
               "id" => "task-1",
               "version" => 1,
               "actions" => ["not-json"]
             })

    assert :ok == Client.stop(client)
  end
end
