defmodule DurableNats.PayloadLimitsE2ETest do
  use DurableNats.LiveCase,
    broker_config: Path.expand("../fixtures/payload-limits-nats-small.conf", __DIR__)

  alias DurableNats.{Client, Codec, Handle, NatsTransport, PayloadTooLargeError, Worker}

  @small_max_payload 32_768
  @small_state_limit @small_max_payload - 256

  defp unique_id(prefix) do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    "#{prefix}-#{suffix}"
  end

  defp connect(nats_url, http_url, group) do
    {:ok, client} = Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    client
  end

  defp nats_create_data(client, id, value) do
    %{
      "id" => id,
      "timeoutAt" => 4_000_000_000_000,
      "param" => Codec.encode([value]),
      "tags" => %{
        "workflow:fn" => "wf",
        "workflow:target" => Client.worker_address(client.group)
      }
    }
  end

  test "live NATS oversized start is rejected immediately without state", %{
    nats_url: nats_url,
    http_url: http_url
  } do
    group = unique_id("payload-nats")
    client = connect(nats_url, http_url, group)
    id = unique_id("nats-oversize")
    data = nats_create_data(client, id, String.duplicate("n", 40_000))

    started = System.monotonic_time(:millisecond)

    assert {:error, %PayloadTooLargeError{} = error} =
             NatsTransport.request(client, "promise.create", data, 5_000)

    elapsed = System.monotonic_time(:millisecond) - started

    assert error.operation == "promise.create"
    assert error.kind == :transport
    assert error.limit == @small_max_payload
    assert error.size > @small_max_payload
    assert elapsed < 2_000
    assert {:error, {404, "promise.get", _}} = Client.get_promise(client, id)
  end

  test "live Connect oversized start is rejected immediately without state", %{
    nats_url: nats_url,
    http_url: http_url
  } do
    group = unique_id("payload-connect")
    client = connect(nats_url, http_url, group)
    id = unique_id("connect-oversize")

    started = System.monotonic_time(:millisecond)

    assert {:error, %PayloadTooLargeError{} = error} =
             Client.start_workflow(client, id, "wf",
               param: Codec.encode([String.duplicate("h", 4_000_000)])
             )

    elapsed = System.monotonic_time(:millisecond) - started

    assert error.operation == "promise.create"
    assert error.kind == :transport
    assert error.limit == 4_194_304
    assert error.size > 4_194_304
    assert elapsed < 2_000
    assert {:error, {404, "promise.get", _}} = Client.get_promise(client, id)
  end

  test "live NATS state budget refusal is typed", %{
    nats_url: nats_url,
    http_url: http_url
  } do
    group = unique_id("payload-nats-state")
    client = connect(nats_url, http_url, group)
    id = unique_id("nats-state")
    data = nats_create_data(client, id, String.duplicate("s", 24_000))

    assert {:error, %PayloadTooLargeError{} = error} =
             NatsTransport.request(client, "promise.create", data, 5_000)

    assert error.operation == "promise.create"
    assert error.kind == :state
    assert error.limit == @small_state_limit
    assert error.size > error.limit
    assert {:error, {404, "promise.get", _}} = Client.get_promise(client, id)
  end

  test "live Connect state budget refusal is typed", %{
    nats_url: nats_url,
    http_url: http_url
  } do
    group = unique_id("payload-connect-state")
    client = connect(nats_url, http_url, group)
    id = unique_id("connect-state")

    assert {:error, %PayloadTooLargeError{} = error} =
             Client.start_workflow(client, id, "wf",
               param: Codec.encode([String.duplicate("t", 24_000)])
             )

    assert error.operation == "promise.create"
    assert error.kind == :state
    assert error.limit == @small_state_limit
    assert error.size > error.limit
    assert {:error, {404, "promise.get", _}} = Client.get_promise(client, id)
  end

  test "live worker oversized result rejects the run instead of hanging", %{
    nats_url: nats_url,
    http_url: http_url
  } do
    group = unique_id("payload-worker")
    client = connect(nats_url, http_url, group)
    id = unique_id("worker-result")
    value = String.duplicate("w", 24_000)

    {:ok, worker} =
      Worker.start_link(client, %{"big" => fn _ctx, _args -> value end},
        group: group,
        pid: unique_id("worker"),
        ttl: 60_000
      )

    on_exit(fn ->
      try do
        Worker.stop(worker, 5_000)
      catch
        :exit, _ -> :ok
      end
    end)

    assert {:ok, _promise} =
             Client.start_workflow(client, id, "big", param: Codec.encode([1]))

    assert {:ok, %{state: "rejected", value: rejected_value}} =
             Handle.result(Handle.new(id, client), 30_000)

    details = Codec.decode(rejected_value)
    assert details["code"] == "payload_too_large"
    assert details["kind"] == "state"
    assert details["size"] > details["limit"]
    assert byte_size(Jason.encode!(details)) < 500
  end
end
