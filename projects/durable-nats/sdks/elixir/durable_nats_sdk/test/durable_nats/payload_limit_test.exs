defmodule DurableNats.PayloadLimitTest do
  use ExUnit.Case, async: true

  alias DurableNats.PayloadLimitTestSupport.{FakeNats, HTTPServer}

  alias DurableNats.{
    Attempts,
    Client,
    Codec,
    ConnectTransport,
    Context,
    LazyNats,
    Local,
    NatsTransport,
    PayloadLimit,
    PayloadTooLargeError,
    RetryPolicy,
    Wire,
    Worker
  }

  @state_message "resulting state of 40000 bytes exceeds the 32512 byte payload limit"

  defp nats_request_size(kind, data, origin) do
    payload =
      kind
      |> Wire.build_envelope(String.duplicate("0", 32), data, origin)
      |> Jason.encode!()

    headers = [{"Workflow-Reply-To", "_INBOX.durable." <> String.duplicate("0", 32)}]
    PayloadLimit.nats_request_size(payload, headers)
  end

  defp reply_with(status, data) do
    fn payload, opts, caller ->
      raw = Jason.decode!(payload)

      inbox =
        Enum.find_value(opts[:headers] || [], fn
          {"Workflow-Reply-To", value} -> value
          _ -> nil
        end)

      response = %{
        "kind" => raw["kind"],
        "head" => %{
          "corrId" => raw["head"]["corrId"],
          "status" => status,
          "version" => "2026-04-01"
        },
        "data" => data
      }

      send(caller, {:msg, %{topic: inbox, body: Jason.encode!(response)}})
    end
  end

  defp nats_client(nats) do
    %Client{origin: "test", lazy_nats: nats, request_timeout_ms: 500}
  end

  defp http_client(port, body_limit) do
    %Client{
      http_url: "http://127.0.0.1:#{port}",
      origin: "test",
      request_timeout_ms: 10_000,
      http_body_limit: body_limit
    }
  end

  defp promise_create_data(value) do
    %{
      "id" => "p",
      "timeoutAt" => 0,
      "param" => Codec.encode(value),
      "tags" => %{}
    }
  end

  defp http_body_size(kind, data) do
    kind
    |> ConnectTransport.build_http_body("test", data)
    |> PayloadLimit.http_body_size()
  end

  defp success_response do
    %{promise: %{"id" => "p", "state" => "pending"}}
  end

  test "payload too large error exposes a stable code and never echoes the payload" do
    sentinel = "SECRET_PAYLOAD_VALUE_THAT_MUST_NOT_APPEAR"
    message = @state_message <> " " <> sentinel

    error = PayloadLimit.from_state_refusal("promise.create", 400, message)

    assert %PayloadTooLargeError{} = error
    assert error.code == "payload_too_large"
    assert PayloadTooLargeError.code() == "payload_too_large"
    assert error.operation == "promise.create"
    assert error.size == 40_000
    assert error.limit == 32_512
    assert error.kind == :state

    rendered = Exception.message(error)
    refute String.contains?(rendered, sentinel)
    refute String.contains?(rendered, "SECRET_PAYLOAD")
  end

  test "payload too large error is not retryable and keeps the request transport healthy" do
    error = %PayloadTooLargeError{
      operation: "promise.create",
      size: 100,
      limit: 10,
      kind: :transport
    }

    refute Client.infrastructure_error?(error)
    refute Client.unrecognized_reply?(error)
    assert Client.request_transport_ok?({:error, error})
    assert Client.request_failure_reason(error) == nil
  end

  test "payload limit guards reject malformed inputs" do
    assert PayloadLimit.from_http_body_refusal("op", 429, %{
             "code" => "resource_exhausted",
             "message" => 123
           }) == nil

    assert PayloadLimit.from_state_refusal("op", 400, %{"message" => "not a string"}) == nil

    assert {:error, {:invalid_http_body_limit, 0}} =
             Client.connect("nats://127.0.0.1:4222", "http://127.0.0.1:1", http_body_limit: 0)

    assert {:error, {:invalid_http_body_limit, :bad}} =
             Client.connect("nats://127.0.0.1:4222", "http://127.0.0.1:1", http_body_limit: :bad)
  end

  test "NATS max payload must be a positive integer" do
    {:ok, zero} = FakeNats.start_link(owner: self(), max_payload: 0)
    on_exit(fn -> if Process.alive?(zero), do: GenServer.stop(zero) end)
    assert {:error, :max_payload_unavailable} = LazyNats.max_payload(zero)

    {:ok, bad} = FakeNats.start_link(owner: self(), max_payload: :bad)
    on_exit(fn -> if Process.alive?(bad), do: GenServer.stop(bad) end)
    assert {:error, :max_payload_unavailable} = LazyNats.max_payload(bad)
  end

  test "NATS pre-send check reads the connection limit and sends at the exact limit" do
    data = promise_create_data(String.duplicate("x", 100))
    size = nats_request_size("promise.create", data, "test")

    {:ok, nats} =
      FakeNats.start_link(owner: self(), max_payload: size, reply: reply_with(200, %{}))

    on_exit(fn -> GenServer.stop(nats) end)

    assert {:ok, _response} =
             NatsTransport.request(nats_client(nats), "promise.create", data, 500)

    assert_receive {:nats_subscribed, _subject}
    assert_receive {:nats_published, _subject, _payload, _opts}
  end

  test "NATS request size matches the total length the client writes on the wire" do
    payload = String.duplicate("x", 100)
    headers = [{"Workflow-Reply-To", "_INBOX.durable.reply"}]

    frame =
      :pub
      |> Gnat.Command.build("durable.promise.create", payload,
        headers: Gnat.Headers.encode(headers),
        reply_to: "_INBOX.durable.reply"
      )
      |> IO.iodata_to_binary()

    [line | _rest] = String.split(frame, "\r\n", parts: 2)
    total_len = line |> String.split(" ") |> List.last() |> String.to_integer()

    assert PayloadLimit.nats_request_size(payload, headers) == total_len
  end

  test "NATS pre-send check refuses one byte over without subscribing or publishing" do
    data = promise_create_data(String.duplicate("x", 100))
    size = nats_request_size("promise.create", data, "test")
    limit = size - 1

    {:ok, nats} = FakeNats.start_link(owner: self(), max_payload: limit)
    on_exit(fn -> GenServer.stop(nats) end)

    assert {:error, %PayloadTooLargeError{} = error} =
             NatsTransport.request(nats_client(nats), "promise.create", data, 500)

    assert error.operation == "promise.create"
    assert error.size == size
    assert error.limit == limit
    assert error.kind == :transport

    refute_receive {:nats_subscribed, _subject}, 100
    refute_receive {:nats_published, _subject, _payload, _opts}, 100
  end

  test "NATS state refusal maps to a typed state error" do
    {:ok, nats} =
      FakeNats.start_link(
        owner: self(),
        max_payload: 1_048_576,
        reply: reply_with(400, @state_message)
      )

    on_exit(fn -> GenServer.stop(nats) end)

    assert {:error, %PayloadTooLargeError{} = error} =
             NatsTransport.request(nats_client(nats), "promise.create", %{}, 500)

    assert error.operation == "promise.create"
    assert error.size == 40_000
    assert error.limit == 32_512
    assert error.kind == :state
  end

  test "state refusal mapping requires the 400 status" do
    {:ok, nats} =
      FakeNats.start_link(
        owner: self(),
        max_payload: 1_048_576,
        reply: reply_with(500, @state_message)
      )

    on_exit(fn -> GenServer.stop(nats) end)

    assert {:error, {500, "promise.create", @state_message}} =
             NatsTransport.request(nats_client(nats), "promise.create", %{}, 500)
  end

  test "Connect pre-send check sends at the exact body limit" do
    data = promise_create_data(String.duplicate("x", 100))
    size = http_body_size("promise.create", data)
    server = HTTPServer.start(self(), {200, success_response()})
    on_exit(fn -> HTTPServer.stop(server) end)

    assert {:ok, _response} =
             Client.raw_request(http_client(server.port, size), "promise.create", data)

    assert_receive {:http_request, _request}
  end

  test "Connect pre-send check refuses one byte over without sending a request" do
    data = promise_create_data(String.duplicate("x", 100))
    size = http_body_size("promise.create", data)
    limit = size - 1
    server = HTTPServer.start(self(), {200, success_response()})
    on_exit(fn -> HTTPServer.stop(server) end)

    assert {:error, %PayloadTooLargeError{} = error} =
             Client.raw_request(http_client(server.port, limit), "promise.create", data)

    assert error.operation == "promise.create"
    assert error.size == size
    assert error.limit == limit
    assert error.kind == :transport

    refute_receive {:http_request, _request}, 100
  end

  test "Connect body-limit 429 maps to a typed transport error" do
    server =
      HTTPServer.start(
        self(),
        {429,
         %{
           "code" => "resource_exhausted",
           "message" => "request body size exceeds limit 1234"
         }}
      )

    on_exit(fn -> HTTPServer.stop(server) end)

    assert {:error, %PayloadTooLargeError{} = error} =
             Client.raw_request(http_client(server.port, 4_194_304), "promise.create", %{})

    assert error.operation == "promise.create"
    assert error.size == nil
    assert error.limit == 1_234
    assert error.kind == :transport
  end

  test "Connect body-limit mapping requires the 429 status" do
    server =
      HTTPServer.start(
        self(),
        {400,
         %{
           "code" => "resource_exhausted",
           "message" => "request body size exceeds limit 1234"
         }}
      )

    on_exit(fn -> HTTPServer.stop(server) end)

    assert {:error, {:unrecognized_reply, _details}} =
             Client.raw_request(http_client(server.port, 4_194_304), "promise.create", %{})
  end

  test "Connect body-limit mapping requires the resource_exhausted code" do
    server =
      HTTPServer.start(
        self(),
        {429,
         %{
           "code" => "unavailable",
           "message" => "request body size exceeds limit 1234"
         }}
      )

    on_exit(fn -> HTTPServer.stop(server) end)

    assert {:error, {503, "promise.create", "request body size exceeds limit 1234"}} =
             Client.raw_request(http_client(server.port, 4_194_304), "promise.create", %{})
  end

  test "Connect body-limit mapping requires the documented message" do
    server =
      HTTPServer.start(
        self(),
        {429, %{"code" => "resource_exhausted", "message" => "rate limited"}}
      )

    on_exit(fn -> HTTPServer.stop(server) end)

    assert {:error, {:unrecognized_reply, _details}} =
             Client.raw_request(http_client(server.port, 4_194_304), "promise.create", %{})
  end

  test "Connect state refusal maps to a typed state error" do
    server =
      HTTPServer.start(
        self(),
        {400, %{"code" => "invalid_argument", "message" => @state_message}}
      )

    on_exit(fn -> HTTPServer.stop(server) end)

    assert {:error, %PayloadTooLargeError{} = error} =
             Client.raw_request(http_client(server.port, 4_194_304), "promise.create", %{})

    assert error.operation == "promise.create"
    assert error.size == 40_000
    assert error.limit == 32_512
    assert error.kind == :state
  end

  test "Connect non-state 400 keeps its existing mapping" do
    server =
      HTTPServer.start(
        self(),
        {400, %{"code" => "invalid_argument", "message" => "bad request"}}
      )

    on_exit(fn -> HTTPServer.stop(server) end)

    assert {:error, {400, "promise.create", "bad request"}} =
             Client.raw_request(http_client(server.port, 4_194_304), "promise.create", %{})
  end

  test "Connect state refusal mapping requires the HTTP 400 status" do
    server =
      HTTPServer.start(
        self(),
        {500, %{"code" => "invalid_argument", "message" => @state_message}}
      )

    on_exit(fn -> HTTPServer.stop(server) end)

    assert {:error, {400, "promise.create", @state_message}} =
             Client.raw_request(http_client(server.port, 4_194_304), "promise.create", %{})
  end

  test "local state refusal matches the live typed error" do
    {:ok, local} = Local.start_link(now_ms: 1_000, payload_limit: 512)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    oversized = Codec.encode(String.duplicate("x", 600))

    assert {:error, %PayloadTooLargeError{} = error} =
             Client.create_promise(client, "oversized", param: oversized)

    assert error.operation == "promise.create"
    assert error.kind == :state
    assert error.limit == 512
    assert error.size > 512
    assert {:error, {404, "promise.get", "not found"}} = Client.get_promise(client, "oversized")
    assert Local.payload_size(local) <= 512
  end

  test "local runtime returns the typed error directly" do
    {:ok, local} = Local.start_link(now_ms: 1_000, payload_limit: 512)
    on_exit(fn -> Local.stop(local) end)

    data = %{
      "id" => "oversized",
      "timeoutAt" => 0,
      "param" => Codec.encode(String.duplicate("x", 600)),
      "tags" => %{}
    }

    assert {:error, %PayloadTooLargeError{} = error} =
             Local.request(local, "promise.create", data)

    assert error.operation == "promise.create"
    assert error.kind == :state
    assert error.limit == 512
    assert error.size > 512
  end

  defp worker_state(transport, functions) do
    %{
      client: %Client{group: "g", origin: "g", transport: transport},
      functions: functions,
      worker_address: "nats://workers.g",
      attempts: Attempts.new()
    }
  end

  defp worker_transport(owner, on_fulfill) do
    fn kind, data ->
      send(owner, {:request, kind})

      case kind do
        "promise.get" ->
          {:error, {404, kind, "not found"}}

        "promise.create" ->
          {:ok, %{data: %{promise: %{"id" => data["id"]}}}}

        "promise.settle" ->
          {:ok,
           %{data: %{promise: %{"id" => data["id"], "state" => data["state"], "value" => %{}}}}}

        "task.fulfill" ->
          on_fulfill.(data)

        "task.release" ->
          send(owner, {:released, data})
          {:ok, %{data: %{}}}

        "task.fence" ->
          {:error,
           %PayloadTooLargeError{
             operation: "task.fence",
             size: 100,
             limit: 10,
             kind: :transport
           }}

        _ ->
          {:ok, %{data: %{}}}
      end
    end
  end

  defp worker_promise do
    %{id: "wf", tags: %{"workflow:fn" => "wf"}, param: Codec.encode([nil])}
  end

  test "worker settles an oversized result as a small payload_too_large rejection" do
    parent = self()
    counter = :counters.new(1, [])
    sentinel = String.duplicate("x", 50_000)

    on_fulfill = fn data ->
      :counters.add(counter, 1, 1)
      settlement = data["action"]["data"]
      send(parent, {:fulfill, settlement["state"], settlement["value"]})

      if settlement["state"] == "resolved" do
        {:error,
         %PayloadTooLargeError{
           operation: "task.fulfill",
           size: 50_100,
           limit: 32_768,
           kind: :transport
         }}
      else
        {:ok, %{data: %{}}}
      end
    end

    transport = worker_transport(parent, on_fulfill)
    functions = %{"wf" => {fn _ctx, _args -> sentinel end, []}}
    state = worker_state(transport, functions)

    assert :ok = Worker.run_function("wf", 1, worker_promise(), [], state)

    assert_receive {:fulfill, "resolved", _value}
    assert_receive {:fulfill, "rejected", value}
    refute_receive {:released, _data}, 100

    details = Codec.decode(value)
    assert details["code"] == "payload_too_large"
    assert details["size"] == 50_100
    assert details["limit"] == 32_768
    assert details["kind"] == "transport"
    refute String.contains?(inspect(details), sentinel)
    assert byte_size(Jason.encode!(details)) < 500
  end

  test "worker settles an oversized failure as a small payload_too_large rejection" do
    parent = self()
    counter = :counters.new(1, [])
    sentinel = String.duplicate("y", 1_000)

    on_fulfill = fn data ->
      :counters.add(counter, 1, 1)
      settlement = data["action"]["data"]
      send(parent, {:fulfill, settlement["state"], settlement["value"]})

      if :counters.get(counter, 1) == 1 do
        {:error,
         %PayloadTooLargeError{
           operation: "task.fulfill",
           size: 50_100,
           limit: 32_768,
           kind: :transport
         }}
      else
        {:ok, %{data: %{}}}
      end
    end

    transport = worker_transport(parent, on_fulfill)

    functions = %{
      "wf" =>
        {fn _ctx, _args -> raise RuntimeError, message: sentinel end, retry: RetryPolicy.never()}
    }

    state = worker_state(transport, functions)

    assert :ok = Worker.run_function("wf", 1, worker_promise(), [], state)

    assert_receive {:fulfill, "rejected", first_value}
    assert_receive {:fulfill, "rejected", second_value}
    refute_receive {:released, _data}, 100

    assert String.contains?(Codec.decode(first_value), sentinel)

    details = Codec.decode(second_value)
    assert details["code"] == "payload_too_large"
    refute String.contains?(inspect(details), sentinel)
  end

  test "worker does not retry a payload-too-large request failure" do
    parent = self()
    counter = :counters.new(1, [])

    on_fulfill = fn data ->
      settlement = data["action"]["data"]
      send(parent, {:fulfill, settlement["state"], settlement["value"]})
      {:ok, %{data: %{}}}
    end

    transport = worker_transport(parent, on_fulfill)

    functions = %{
      "wf" =>
        {fn ctx, _args ->
           :counters.add(counter, 1, 1)
           Context.run(ctx, "child", [String.duplicate("z", 100)])
         end, retry: RetryPolicy.constant(max_attempts: 2, delay_ms: 0)}
    }

    state = worker_state(transport, functions)

    assert :ok = Worker.run_function("wf", 1, worker_promise(), [], state)

    assert :counters.get(counter, 1) == 1
    assert_receive {:fulfill, "rejected", value}
    refute_receive {:released, _data}, 100

    details = Codec.decode(value)
    assert details["code"] == "payload_too_large"
  end

  test "Context.run returns the typed error for an oversized child input" do
    transport =
      fn _kind, _data ->
        {:error,
         %PayloadTooLargeError{
           operation: "task.fence",
           size: 100,
           limit: 10,
           kind: :transport
         }}
      end

    client = %Client{group: "g", origin: "g", transport: transport}

    {:ok, ctx} = Context.start_link("wf", 1, [], client, "nats://workers.g")
    on_exit(fn -> if Process.alive?(ctx), do: Agent.stop(ctx) end)

    assert {:error, %PayloadTooLargeError{} = error} =
             Context.run(ctx, "child", [String.duplicate("z", 100)])

    assert error.operation == "task.fence"
    assert error.kind == :transport
  end
end
