defmodule DurableNats.SettleConflictFencingTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Attempts, Client, NatsTransport, RetryPolicy, Worker}

  @settlement_kinds ["task.fulfill", "task.suspend", "task.release", "task.halt"]
  @heartbeat_wait_ms 30_000
  @settlement_cases [
    {"fulfill", "task.fulfill",
     %{
       "id" => "wf",
       "version" => 1,
       "action" => %{
         "kind" => "promise.settle",
         "data" => %{"id" => "wf", "state" => "resolved", "value" => %{}}
       }
     }},
    {"fail", "task.fulfill",
     %{
       "id" => "wf",
       "version" => 1,
       "action" => %{
         "kind" => "promise.settle",
         "data" => %{"id" => "wf", "state" => "rejected", "value" => %{}}
       }
     }},
    {"suspend", "task.suspend", %{"id" => "wf", "version" => 1, "actions" => []}},
    {"release", "task.release", %{"id" => "wf", "version" => 1}},
    {"halt", "task.halt", %{"id" => "wf"}}
  ]

  defmodule FakeEngine do
    @moduledoc false
    use GenServer

    def start_link(responder), do: GenServer.start_link(__MODULE__, {self(), responder})

    def request(pid, kind, data), do: GenServer.call(pid, {:request, kind, data}, 30_000)
    def requests(pid), do: GenServer.call(pid, :requests, 30_000)

    def count(pid, kind) do
      pid |> requests() |> Enum.count(fn {request_kind, _data, _at} -> request_kind == kind end)
    end

    @impl true
    def init({owner, responder}) do
      {:ok, %{owner: owner, responder: responder, requests: []}}
    end

    @impl true
    def handle_call({:request, kind, data}, _from, state) do
      entry = {kind, data, System.monotonic_time(:millisecond)}
      send(state.owner, {:fake_request, kind, data})
      result = state.responder.(kind, data)
      {:reply, result, %{state | requests: state.requests ++ [entry]}}
    end

    def handle_call(:requests, _from, state), do: {:reply, state.requests, state}
  end

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(opts), do: GenServer.start_link(__MODULE__, opts)

    @impl true
    def init(opts), do: {:ok, %{engine: Keyword.get(opts, :engine)}}

    @impl true
    def handle_call({:subscribe, _subject, _group}, _from, state),
      do: {:reply, {:ok, make_ref()}, state}

    def handle_call({:unsubscribe, _subscription_id}, _from, state),
      do: {:reply, :ok, state}

    def handle_call(:max_payload, _from, state),
      do: {:reply, {:ok, 1_048_576}, state}

    def handle_call({:publish, _subject, payload, opts}, {caller, _tag}, state) do
      inbox =
        Enum.find_value(opts[:headers] || [], fn
          {"Workflow-Reply-To", value} -> value
          _ -> nil
        end)

      raw = Jason.decode!(payload)
      kind = raw["kind"]
      {status, response_data} = FakeEngine.request(state.engine, kind, raw["data"])

      response = %{
        "kind" => kind,
        "head" => %{
          "corrId" => get_in(raw, ["head", "corrId"]) || "c",
          "status" => status,
          "version" => "2026-04-01"
        },
        "data" => nats_data(response_data)
      }

      send(caller, {:msg, %{topic: inbox, body: Jason.encode!(response)}})
      {:reply, :ok, state}
    end

    defp nats_data({:unknown_code, _code, message}), do: message
    defp nats_data(payload), do: payload
  end

  defmodule FakeHTTPServer do
    @moduledoc false

    def start(handler) do
      {:ok, listener} = :gen_tcp.listen(0, [:binary, active: false, reuseaddr: true])
      {:ok, port} = :inet.port(listener)
      pid = spawn(fn -> accept_loop(listener, handler) end)
      %{port: port, pid: pid, listener: listener}
    end

    def stop(%{pid: pid, listener: listener}) do
      Process.exit(pid, :kill)
      :gen_tcp.close(listener)
      :ok
    end

    defp accept_loop(listener, handler) do
      case :gen_tcp.accept(listener) do
        {:ok, socket} ->
          spawn(fn -> serve(socket, handler) end)
          accept_loop(listener, handler)

        {:error, _reason} ->
          :ok
      end
    end

    defp serve(socket, handler) do
      case read_request(socket, "") do
        {:ok, request} ->
          {status, body} = handler.(request)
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
            [request_line | _] = String.split(header, "\r\n")
            [method, path | _] = String.split(request_line, " ")
            body = binary_part(acc, body_start, content_length)
            {:ok, %{method: method, path: path, body: body}}
          else
            :more
          end
      end
    end
  end

  @http_kinds %{
    {"EngineService", "Info"} => "engine.info",
    {"PromiseService", "Get"} => "promise.get",
    {"PromiseService", "Search"} => "promise.search",
    {"PromiseService", "Create"} => "promise.create",
    {"PromiseService", "Settle"} => "promise.settle",
    {"PromiseService", "RegisterCallback"} => "promise.register_callback",
    {"PromiseService", "RegisterListener"} => "promise.register_listener",
    {"TaskService", "Get"} => "task.get",
    {"TaskService", "Create"} => "task.create",
    {"TaskService", "Acquire"} => "task.acquire",
    {"TaskService", "Release"} => "task.release",
    {"TaskService", "Heartbeat"} => "task.heartbeat",
    {"TaskService", "Fulfill"} => "task.fulfill",
    {"TaskService", "Suspend"} => "task.suspend",
    {"TaskService", "Fence"} => "task.fence",
    {"TaskService", "Halt"} => "task.halt",
    {"TaskService", "Continue"} => "task.continue",
    {"ScheduleService", "Get"} => "schedule.get",
    {"ScheduleService", "Create"} => "schedule.create",
    {"ScheduleService", "Delete"} => "schedule.delete"
  }

  defp http_kind(path) do
    case String.split(path, "/") do
      ["", "durable_nats.v1." <> service, method] ->
        Map.get(@http_kinds, {service, method}, path)

      _ ->
        path
    end
  end

  defp http_response({_status, {:unknown_code, code, message}}),
    do: {409, %{"code" => code, "message" => message}}

  defp http_response({status, payload}) when status >= 400 do
    {status, %{"code" => connect_code(status), "message" => error_message(payload)}}
  end

  defp http_response({_status, payload}), do: {200, payload}

  defp connect_code(400), do: "invalid_argument"
  defp connect_code(403), do: "permission_denied"
  defp connect_code(404), do: "not_found"
  defp connect_code(409), do: "already_exists"
  defp connect_code(422), do: "failed_precondition"
  defp connect_code(501), do: "unimplemented"
  defp connect_code(503), do: "unavailable"
  defp connect_code(_status), do: "internal"

  defp error_message(payload) when is_binary(payload), do: payload
  defp error_message(payload), do: inspect(payload)

  defp default_reply("task.acquire", _data) do
    {
      200,
      %{
        "task" => %{
          "id" => "wf",
          "state" => "acquired",
          "version" => 1,
          "resumes" => [],
          "ttl" => 2_000,
          "pid" => "worker"
        },
        "promise" => promise_json(),
        "preload" => []
      }
    }
  end

  defp default_reply("promise.get", _data), do: {404, "not found"}
  defp default_reply("task.heartbeat", _data), do: {200, %{}}
  defp default_reply("task.fulfill", _data), do: {200, %{"promise" => promise_json("resolved")}}
  defp default_reply("task.suspend", _data), do: {200, %{}}
  defp default_reply("task.release", _data), do: {200, %{}}

  defp default_reply("task.fence", _data),
    do: {200, %{"action" => %{"data" => %{"promise" => promise_json()}}}}

  defp default_reply(_kind, _data), do: {200, %{}}

  defp promise_json(state \\ "pending") do
    %{
      "id" => "wf",
      "state" => state,
      "param" => %{},
      "value" => %{},
      "tags" => %{"workflow:fn" => "wf"},
      "timeoutAt" => 9_223_372_036_854_775_807,
      "createdAt" => 0
    }
  end

  defp start_transport(:http, responder) do
    {:ok, engine} = FakeEngine.start_link(responder)
    {:ok, nats} = FakeNats.start_link([])

    server =
      FakeHTTPServer.start(fn request ->
        data = if request.body == "", do: %{}, else: Jason.decode!(request.body)
        engine |> FakeEngine.request(http_kind(request.path), data) |> http_response()
      end)

    client = %Client{
      http_url: "http://127.0.0.1:#{server.port}",
      origin: "test",
      request_timeout_ms: 30_000
    }

    transport = fn kind, data -> Client.raw_request(client, kind, data) end

    on_exit(fn ->
      FakeHTTPServer.stop(server)
      stop_if_alive(engine)
      stop_if_alive(nats)
    end)

    %{engine: engine, nats: nats, transport: transport}
  end

  defp start_transport(:nats, responder) do
    {:ok, engine} = FakeEngine.start_link(responder)
    {:ok, nats} = FakeNats.start_link(engine: engine)

    client = %Client{
      origin: "test",
      lazy_nats: nats,
      request_timeout_ms: 30_000
    }

    transport = fn kind, data ->
      case NatsTransport.request(client, kind, data, 30_000) do
        {:ok, %{data: response_data} = response} when is_map(response_data) ->
          {:ok, %{response | data: normalize_nats_data(response_data)}}

        other ->
          other
      end
    end

    on_exit(fn ->
      stop_if_alive(engine)
      stop_if_alive(nats)
    end)

    %{engine: engine, nats: nats, transport: transport}
  end

  defp stop_if_alive(pid) do
    if Process.alive?(pid), do: GenServer.stop(pid)
    :ok
  catch
    :exit, _ -> :ok
  end

  defp normalize_nats_data(data) do
    data
    |> atomize_top()
    |> normalize_nested("task")
    |> normalize_nested("promise")
  end

  defp normalize_nested(data, key) do
    case Map.get(data, String.to_atom(key)) do
      value when is_map(value) -> Map.put(data, String.to_atom(key), atomize_top(value))
      _ -> data
    end
  end

  defp atomize_top(data) do
    Map.new(data, fn
      {key, value} when is_binary(key) -> {String.to_atom(key), value}
      {key, value} -> {key, value}
    end)
  end

  defp start_heartbeat_probe(transport) do
    spawn(fn -> heartbeat_probe_loop(transport) end)
  end

  defp heartbeat_probe_loop(transport) do
    receive do
      :stop -> :ok
    after
      25 ->
        transport.("task.heartbeat", %{
          "pid" => "probe",
          "tasks" => [%{"id" => "wf", "version" => 1}]
        })

        heartbeat_probe_loop(transport)
    end
  end

  defp handler_for(:resolve, test_pid, counter) do
    fn _ctx, _args ->
      :counters.add(counter, 1, 1)
      send(test_pid, {:handler_started, self()})

      receive do
        :finish -> :done
      end
    end
  end

  defp handler_for(:fail, test_pid, counter) do
    fn _ctx, _args ->
      :counters.add(counter, 1, 1)
      send(test_pid, {:handler_started, self()})

      receive do
        :finish -> raise "boom"
      end
    end
  end

  defp handler_for(:suspend, test_pid, counter) do
    fn _ctx, _args ->
      :counters.add(counter, 1, 1)
      send(test_pid, {:handler_started, self()})

      receive do
        :finish -> raise DurableNats.SuspendError, child_id: "wf/0"
      end
    end
  end

  defp handler_for(:release, test_pid, counter) do
    fn _ctx, _args ->
      :counters.add(counter, 1, 1)
      send(test_pid, {:handler_started, self()})

      receive do
        :finish -> raise DurableNats.TransientError, reason: :boom
      end
    end
  end

  defp run_worker_settlement(transport, engine, handler_kind, retry) do
    test_pid = self()
    counter = :counters.new(1, [])
    handler = handler_for(handler_kind, test_pid, counter)
    heartbeat_pid = start_heartbeat_probe(transport)

    state = %{
      client: %Client{transport: transport},
      functions: %{"wf" => {handler, retry: retry}},
      worker_address: "nats://workers.test",
      attempts: Attempts.new(),
      heartbeat_pid: heartbeat_pid
    }

    promise = %{
      id: "wf",
      tags: %{"workflow:fn" => "wf"},
      param: %{}
    }

    runner = Task.async(fn -> Worker.run_function("wf", 1, promise, [], state) end)

    assert_receive {:handler_started, handler_pid}, @heartbeat_wait_ms
    wait_until(fn -> FakeEngine.count(engine, "task.heartbeat") >= 1 end, @heartbeat_wait_ms)
    send(handler_pid, :finish)
    result = Task.await(runner, @heartbeat_wait_ms)

    %{
      attempts: state.attempts,
      handler_calls: :counters.get(counter, 1),
      heartbeat_pid: heartbeat_pid,
      result: result
    }
  end

  defp assert_fenced(engine, outcome, expected_settlement) do
    requests = FakeEngine.requests(engine)

    settlements =
      for {kind, data, _at} <- requests, kind in @settlement_kinds, do: {kind, data}

    assert length(settlements) == 1
    assert [{^expected_settlement, _data}] = settlements
    assert outcome.handler_calls == 1
    assert Attempts.count(outcome.attempts, "wf") == 0
    refute Process.alive?(outcome.heartbeat_pid)

    heartbeats = settled_heartbeat_count(engine)
    Process.sleep(150)
    assert FakeEngine.count(engine, "task.heartbeat") == heartbeats
    assert FakeEngine.count(engine, expected_settlement) == 1
  end

  # A heartbeat request sent just before the probe was killed may still be in
  # flight, so wait until the count has stopped moving before sampling it.
  defp settled_heartbeat_count(engine) do
    count = FakeEngine.count(engine, "task.heartbeat")
    Process.sleep(50)

    case FakeEngine.count(engine, "task.heartbeat") do
      ^count -> count
      _moved -> settled_heartbeat_count(engine)
    end
  end

  defp wait_until(fun, timeout_ms) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_until(fun, deadline)
  end

  defp do_wait_until(fun, deadline) do
    cond do
      fun.() ->
        :ok

      System.monotonic_time(:millisecond) >= deadline ->
        flunk("condition was not met before the deadline")

      true ->
        Process.sleep(10)
        do_wait_until(fun, deadline)
    end
  end

  defp fulfill_data(state) do
    %{
      "id" => "wf",
      "version" => 1,
      "action" => %{
        "kind" => "promise.settle",
        "data" => %{"id" => "wf", "state" => state, "value" => %{}}
      }
    }
  end

  describe "recognized settlement conflicts on each transport" do
    for {name, kind, data} <- @settlement_cases do
      test "#{name} over Connect/HTTP sends one request and is recognized as lease loss" do
        kind = unquote(kind)
        data = unquote(Macro.escape(data))

        context =
          start_transport(:http, fn k, d ->
            if k == kind, do: {409, "conflict"}, else: default_reply(k, d)
          end)

        result = context.transport.(kind, data)

        assert {:error, {409, ^kind, "conflict"}} = result
        assert Client.lease_lost?(elem(result, 1))
        assert FakeEngine.count(context.engine, kind) == 1
      end

      test "#{name} over NATS sends one request and is recognized as lease loss" do
        kind = unquote(kind)
        data = unquote(Macro.escape(data))

        context =
          start_transport(:nats, fn k, d ->
            if k == kind, do: {409, "conflict"}, else: default_reply(k, d)
          end)

        result = context.transport.(kind, data)

        assert {:error, {409, ^kind, "conflict"}} = result
        assert Client.lease_lost?(elem(result, 1))
        assert FakeEngine.count(context.engine, kind) == 1
      end
    end
  end

  describe "worker fencing on each transport" do
    for transport <- [:http, :nats] do
      test "fulfill conflict stops the heartbeat and sends nothing else over #{transport}" do
        context = start_transport(unquote(transport), &fulfill_conflict/2)

        outcome =
          run_worker_settlement(context.transport, context.engine, :resolve, RetryPolicy.never())

        assert_fenced(context.engine, outcome, "task.fulfill")
      end

      test "fail conflict stops the heartbeat and does not spend an attempt over #{transport}" do
        context = start_transport(unquote(transport), &fulfill_conflict/2)

        outcome =
          run_worker_settlement(context.transport, context.engine, :fail, RetryPolicy.never())

        assert_fenced(context.engine, outcome, "task.fulfill")
      end

      test "suspend conflict stops the heartbeat and sends no release over #{transport}" do
        context =
          start_transport(unquote(transport), fn
            "task.suspend", _data -> {409, "conflict"}
            kind, data -> default_reply(kind, data)
          end)

        outcome =
          run_worker_settlement(context.transport, context.engine, :suspend, RetryPolicy.never())

        assert_fenced(context.engine, outcome, "task.suspend")
      end

      test "release conflict stops the heartbeat and sends no other settlement over #{transport}" do
        context =
          start_transport(unquote(transport), fn
            "task.release", _data -> {409, "conflict"}
            kind, data -> default_reply(kind, data)
          end)

        outcome =
          run_worker_settlement(context.transport, context.engine, :release, RetryPolicy.never())

        assert_fenced(context.engine, outcome, "task.release")
      end

      test "release conflict after a failed attempt forgets the attempt over #{transport}" do
        context =
          start_transport(unquote(transport), fn
            "task.release", _data -> {409, "conflict"}
            kind, data -> default_reply(kind, data)
          end)

        retry = RetryPolicy.constant(max_attempts: 2, delay_ms: 1)
        outcome = run_worker_settlement(context.transport, context.engine, :fail, retry)

        assert_fenced(context.engine, outcome, "task.release")
      end
    end
  end

  describe "unrecognized replies are not settlement conflicts" do
    test "an HTTP 409 with an unknown Connect code stays unrecognized" do
      context =
        start_transport(:http, fn
          "task.fulfill", _data -> {409, {:unknown_code, "future_code", "future"}}
          kind, data -> default_reply(kind, data)
        end)

      result = context.transport.("task.fulfill", fulfill_data("resolved"))

      assert {:error,
              {:unrecognized_reply, %{transport: :http, status: 409, code: "future_code"}}} =
               result

      refute Client.lease_lost?(elem(result, 1))
      assert Client.unrecognized_reply?(elem(result, 1))
      assert FakeEngine.count(context.engine, "task.fulfill") == 1
    end

    test "a NATS 418 stays unrecognized" do
      context =
        start_transport(:nats, fn
          "task.fulfill", _data -> {418, "future"}
          kind, data -> default_reply(kind, data)
        end)

      result = context.transport.("task.fulfill", fulfill_data("resolved"))

      assert {:error, {418, "task.fulfill", "future"}} = result
      refute Client.lease_lost?(elem(result, 1))
      assert Client.unrecognized_reply?(elem(result, 1))
      assert FakeEngine.count(context.engine, "task.fulfill") == 1
    end

    test "a worker does not stop its heartbeat for an unrecognized fulfill reply" do
      context =
        start_transport(:http, fn
          "task.fulfill", _data -> {409, {:unknown_code, "future_code", "future"}}
          kind, data -> default_reply(kind, data)
        end)

      outcome =
        run_worker_settlement(context.transport, context.engine, :resolve, RetryPolicy.never())

      assert outcome.handler_calls == 1
      assert Process.alive?(outcome.heartbeat_pid)
      assert FakeEngine.count(context.engine, "task.fulfill") == 1

      Process.exit(outcome.heartbeat_pid, :kill)
    end
  end

  defp fulfill_conflict("task.fulfill", _data), do: {409, "conflict"}
  defp fulfill_conflict(kind, data), do: default_reply(kind, data)
end
