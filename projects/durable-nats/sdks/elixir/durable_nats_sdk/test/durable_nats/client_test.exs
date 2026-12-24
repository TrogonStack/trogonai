defmodule DurableNats.ClientTest do
  use ExUnit.Case, async: true

  alias DurableNats.Client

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
    {:ok, listener} = :gen_tcp.listen(0, [:binary, active: false, reuseaddr: true])
    {:ok, {_, port}} = :inet.sockname(listener)

    on_exit(fn -> :gen_tcp.close(listener) end)

    client = %Client{
      http_url: "http://127.0.0.1:#{port}",
      origin: "test",
      request_timeout_ms: @request_timeout
    }

    started_at = System.monotonic_time(:millisecond)

    assert {:error, {:request_timeout, @request_timeout, "promise.get"}} =
             Client.raw_request(client, "promise.get", %{"id" => "p1"})

    elapsed = System.monotonic_time(:millisecond) - started_at
    assert elapsed >= @request_timeout
  end

  test "a transport timeout at the complete budget is a request timeout" do
    timeout = %Req.TransportError{reason: :timeout}

    assert {:error, {:request_timeout, 100, "promise.get"}} =
             Client.classify_budget_result({:error, timeout}, 100, "promise.get")

    refused = %Req.TransportError{reason: :econnrefused}

    assert {:error, ^refused} =
             Client.classify_budget_result({:error, refused}, 100, "promise.get")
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
