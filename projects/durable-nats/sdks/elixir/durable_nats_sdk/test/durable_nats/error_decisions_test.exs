defmodule DurableNats.ErrorDecisionsTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Attempts, Client, Codec, NatsTransport, RetryPolicy, Signals, Worker}

  # Ordinary client and worker RPC uses Connect HTTP. The NATS request
  # transport is used by opt-in engine discovery, and it is exercised here
  # directly to cover the NATS reply shapes. Worker RPC is HTTP only.

  @fixture_env "DURABLE_NATS_ERROR_DECISIONS_FIXTURE"
  @fixture_path Path.expand("../../../../../conformance/errors/decisions.json", __DIR__)

  # Each fixture entry has one expected observable outcome per supported
  # transport and one expected worker outcome. The transport keys must match
  # the non-null transports in the fixture, so adding a transport or an entry
  # requires an explicit expectation here.
  @expectations %{
    "malformed_input_request" => %{
      nats: {:error_tuple, 400},
      http: {:error_tuple, 400},
      worker: {:application_retry, 2}
    },
    "malformed_input_envelope" => %{
      nats: {:error_tuple, 400},
      http: {:error_tuple, 400},
      worker: :not_applicable
    },
    "quota_state_payload_limit" => %{
      nats: {:error_tuple, 400},
      http: {:error_tuple, 400},
      worker: {:application_retry, 2}
    },
    "unavailable_engine_nats_no_responder" => %{
      nats: {:error_tuple, 503},
      worker: :not_applicable
    },
    "unavailable_engine_http_connect" => %{
      http: {:transport_error, :econnrefused},
      worker: {:transport_release, 2}
    },
    "unavailable_engine_http_503" => %{
      http: {:error_tuple, 503},
      worker: {:transport_release, 2}
    },
    "missing_evidence_promise_get" => %{
      nats: {:error_tuple, 404},
      http: {:error_tuple, 404},
      worker: {:fulfilled_resolved, 1}
    },
    "missing_evidence_task_acquire" => %{
      nats: {:error_tuple, 404},
      http: {:error_tuple, 404},
      worker: {:no_handler, 0}
    },
    "lease_conflict_task_acquire_version_mismatch" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: {:no_handler, 0}
    },
    "malformed_input_function_version" => %{
      nats: {:error_tuple, 400},
      http: {:error_tuple, 400},
      worker: {:application_retry, 2}
    },
    "lease_conflict_fulfill" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: {:no_retry, 1}
    },
    "lease_conflict_suspend" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: {:abandoned, 1}
    },
    "lease_conflict_heartbeat" => %{
      nats: {:ok_reply, 200},
      http: {:ok_reply, 200},
      worker: {:heartbeat_ok, 1}
    },
    "corrupt_payload_value_decode" => %{
      nats: {:decode_error, Jason.DecodeError},
      http: {:decode_error, Jason.DecodeError},
      worker: {:auto_reject, 0}
    },
    "unknown_future_error" => %{
      nats: {:unrecognized_status, 418},
      http: {:unrecognized_code, "future_code"},
      worker: {:parked, 1}
    },
    "local_wait_timeout" => %{
      nats: {:local_timeout, :nats},
      http: {:local_timeout, :http},
      worker: {:transport_release, 2}
    },
    "signal_inbox_full" => %{
      nats: {:error_tuple, 429},
      http: {:error_tuple, 429},
      worker: :not_applicable
    },
    "signal_send_conflict" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "signal_send_expired" => %{
      nats: {:error_tuple, 410},
      http: {:error_tuple, 410},
      worker: :not_applicable
    },
    "signal_send_workflow_finished" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "signal_send_generation_closed" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "signal_receipt_missing" => %{
      nats: {:error_tuple, 404},
      http: {:error_tuple, 404},
      worker: :not_applicable
    },
    "signal_bind_conflict" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "signal_bind_generation_closed" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "signal_bind_workflow_finished" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "cancel_request_not_found" => %{
      nats: {:error_tuple, 404},
      http: {:error_tuple, 404},
      worker: :not_applicable
    },
    "cancel_get_not_found" => %{
      nats: {:error_tuple, 404},
      http: {:error_tuple, 404},
      worker: :not_applicable
    },
    "cancel_ack_not_found" => %{
      nats: {:error_tuple, 404},
      http: {:error_tuple, 404},
      worker: :not_applicable
    },
    "cancel_reconcile_not_found" => %{
      nats: {:error_tuple, 404},
      http: {:error_tuple, 404},
      worker: :not_applicable
    },
    "cancel_request_intent_conflict" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "cancel_request_unsupported_reason_version" => %{
      nats: {:error_tuple, 400},
      http: {:error_tuple, 400},
      worker: :not_applicable
    },
    "cancel_ack_not_acquired" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "cancel_ack_lease_holder_mismatch" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "cancel_ack_conflict" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "cancel_reconcile_conflict" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "cancel_parent_canceled_promise_create" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    },
    "cancel_parent_canceled_task_create" => %{
      nats: {:error_tuple, 409},
      http: {:error_tuple, 409},
      worker: :not_applicable
    }
  }

  @known_disagreements [
    %{
      id: :distinct_4xx_types,
      reason:
        "A 4xx is a plain status tuple or RequestError, so the type cannot distinguish correcting a request from stopping."
    },
    %{
      id: :step_write_4xx_retries,
      reason:
        "A 4xx on a step write is charged to the application retry policy, so the function can run again instead of waiting for a corrected request."
    },
    %{
      id: :heartbeat_200_is_not_renewal_proof,
      reason:
        "A heartbeat 200 is accepted even though the engine can skip stale items, so the caller must read task state."
    },
    %{
      id: :corrupt_payload_is_auto_rejected,
      reason:
        "The worker settles a corrupt task as rejected instead of parking it for an operator."
    },
    %{
      id: :local_timeout_releases_for_redelivery,
      reason:
        "A local wait timeout releases the task for redelivery instead of reading durable state first."
    }
  ]

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(response), do: GenServer.start_link(__MODULE__, response)

    @impl true
    def init(response), do: {:ok, response}

    @impl true
    def handle_call({:subscribe, _subject, _group}, _from, state),
      do: {:reply, {:ok, make_ref()}, state}

    def handle_call({:unsubscribe, _subscription_id}, _from, state),
      do: {:reply, :ok, state}

    def handle_call(:max_payload, _from, state),
      do: {:reply, {:ok, 1_048_576}, state}

    def handle_call({:publish, _subject, _payload, opts}, {caller, _tag}, state) do
      inbox =
        Enum.find_value(opts[:headers] || [], fn
          {"Workflow-Reply-To", value} -> value
          _ -> nil
        end)

      case state do
        {:status, status, description} ->
          send(caller, {:msg, %{topic: inbox, status: status, description: description}})

        {:body, body} ->
          send(caller, {:msg, %{topic: inbox, body: body}})

        :no_reply ->
          :ok
      end

      {:reply, :ok, state}
    end
  end

  defmodule TestHTTPServer do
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

  setup_all do
    {:ok, fixture: load_fixture!()}
  end

  defp load_fixture! do
    path =
      case System.get_env(@fixture_env) do
        nil -> @fixture_path
        "" -> @fixture_path
        override -> override
      end

    case File.read(path) do
      {:ok, body} ->
        case Jason.decode(body) do
          {:ok, %{"entries" => entries} = fixture} when is_list(entries) ->
            fixture

          {:ok, _fixture} ->
            flunk("error decision fixture at #{path} has no entries list")

          {:error, reason} ->
            flunk(
              "error decision fixture at #{path} is invalid JSON: #{Exception.message(reason)}"
            )
        end

      {:error, reason} ->
        flunk("error decision fixture missing at #{path}: #{:file.format_error(reason)}")
    end
  end

  test "fixture entries and Elixir expectations match exactly", %{fixture: fixture} do
    ids = Enum.map(fixture["entries"], & &1["id"])
    assert Enum.uniq(ids) == ids, "duplicate fixture entry ids"

    missing = Enum.reject(ids, &Map.has_key?(@expectations, &1))

    assert missing == [],
           "fixture entries without an Elixir expectation: #{inspect(missing)}"

    stale = Map.keys(@expectations) -- ids

    assert stale == [],
           "Elixir expectations for entries that are not in the fixture: #{inspect(stale)}"

    for entry <- fixture["entries"] do
      expected = @expectations[entry["id"]]
      expected_transports = expected |> Map.take([:nats, :http]) |> Map.keys() |> Enum.sort()
      actual_transports = entry |> transports_for() |> Enum.sort()

      assert expected_transports == actual_transports,
             "entry #{entry["id"]}: expectation transports #{inspect(expected_transports)} " <>
               "do not match fixture transports #{inspect(actual_transports)}"

      assert Map.has_key?(expected, :worker),
             "entry #{entry["id"]}: expectation has no worker outcome"
    end

    assert length(@known_disagreements) == 5
  end

  test "every fixture entry maps to the decision table on each supported transport", %{
    fixture: fixture
  } do
    for entry <- fixture["entries"], transport <- transports_for(entry) do
      expected = @expectations |> Map.fetch!(entry["id"]) |> Map.fetch!(transport)

      {observed, raw_status, raw_code, raw_reason} =
        case observe(entry, transport) do
          {observed, raw_status, raw_code, raw_reason} ->
            {observed, raw_status, raw_code, raw_reason}

          {observed, raw_status, raw_code} ->
            {observed, raw_status, raw_code, nil}

          observed ->
            {observed, nil, nil, nil}
        end

      assert observed == expected,
             "#{entry["id"]} #{transport}: expected #{inspect(expected)}, " <>
               "observed #{inspect(observed)}"

      if raw_status != nil do
        assert raw_status == entry["nats"]["status"],
               "#{entry["id"]} #{transport}: raw status #{inspect(raw_status)}"

        assert raw_code == signal_data_code(entry),
               "#{entry["id"]} #{transport}: raw data.code #{inspect(raw_code)}"
      end

      decision = decision_for(observed, raw_code, raw_reason)

      assert decision_matches_fixture(entry, observed, raw_code, raw_reason),
             "#{entry["id"]} #{transport}: SDK outcome #{inspect(observed)} maps to " <>
               "#{decision}, table says #{entry["safe_action"]}"
    end
  end

  test "worker handling is asserted for every fixture entry", %{fixture: fixture} do
    for entry <- fixture["entries"] do
      worker_expectation =
        @expectations
        |> Map.fetch!(entry["id"])
        |> Map.get(:worker, :not_applicable)

      assert_worker(entry, worker_expectation)
    end
  end

  test "version mismatch reason selects correct_request on both transports", %{
    fixture: fixture
  } do
    entry = entry!(fixture, "lease_conflict_task_acquire_version_mismatch")
    assert entry["safe_action"] == "correct_request"

    for transport <- transports_for(entry) do
      {observed, _raw_status, _raw_code, raw_reason} = observe(entry, transport)

      assert observed == {:error_tuple, 409}
      assert raw_reason == "version_mismatch"
      assert decision_for(observed, nil, raw_reason) == :correct_request
    end
  end

  test "unknown task reasons and ambiguous ownership conflicts keep reconcile", %{
    fixture: fixture
  } do
    base = entry!(fixture, "lease_conflict_task_acquire_version_mismatch")

    unknown_reason =
      base
      |> update_in(["nats"], &Map.delete(&1, "data_reason"))
      |> update_in(["http"], &Map.delete(&1, "message_prefix"))

    for transport <- transports_for(unknown_reason) do
      {observed, _raw_status, _raw_code, raw_reason} = observe(unknown_reason, transport)

      assert observed == {:error_tuple, 409}
      assert raw_reason == nil
      assert decision_for(observed, nil, raw_reason) == :reconcile
    end

    for id <- ["lease_conflict_fulfill", "lease_conflict_suspend"] do
      entry = entry!(fixture, id)
      assert entry["safe_action"] == "reconcile"

      for transport <- transports_for(entry) do
        {observed, _raw_status, _raw_code, raw_reason} = observe(entry, transport)

        assert raw_reason == nil
        assert decision_for(observed, nil, raw_reason) == :reconcile
      end
    end

    ambiguous = entry!(fixture, "unknown_future_error")
    assert ambiguous["ambiguous"] == true

    for transport <- transports_for(ambiguous) do
      {observed, _raw_status, _raw_code, raw_reason} = observe(ambiguous, transport)
      assert decision_for(observed, nil, raw_reason) == :reconcile
    end
  end

  describe "unrecognized replies never authorize an irreversible effect" do
    test "an unknown HTTP Connect code is neither success nor retryable for a settle", %{
      fixture: fixture
    } do
      entry = entry!(fixture, "unknown_future_error")
      {status, body} = http_reply(entry)
      server = TestHTTPServer.start(fn _request -> {status, body} end)
      counter = :counters.new(1, [])

      try do
        client = http_client(server.port, 30_000)

        {calls, result} =
          retry_while_infrastructure(fn ->
            :counters.add(counter, 1, 1)
            Client.resolve_promise(client, "p", %{result: 1})
          end)

        assert calls == 1
        assert :counters.get(counter, 1) == 1

        assert {:error, {:unrecognized_reply, %{code: "future_code", transport: :http}}} =
                 result

        assert Client.unrecognized_reply?(elem(result, 1))
        refute Client.infrastructure_error?(elem(result, 1))
      after
        TestHTTPServer.stop(server)
      end
    end

    test "a malformed HTTP error body is neither success nor retryable", %{
      fixture: fixture
    } do
      _entry = entry!(fixture, "malformed_input_request")
      server = TestHTTPServer.start(fn _request -> {400, "{not json"} end)
      counter = :counters.new(1, [])

      try do
        client = http_client(server.port, 30_000)

        {calls, result} =
          retry_while_infrastructure(fn ->
            :counters.add(counter, 1, 1)
            Client.resolve_promise(client, "p", %{})
          end)

        assert calls == 1
        assert :counters.get(counter, 1) == 1

        assert {:error, {:unrecognized_reply, %{reason: :malformed_json, transport: :http}}} =
                 result

        assert Client.unrecognized_reply?(elem(result, 1))
        refute Client.infrastructure_error?(elem(result, 1))
      after
        TestHTTPServer.stop(server)
      end
    end

    test "an unknown HTTP status is neither success nor retryable with a known code", %{
      fixture: fixture
    } do
      _entry = entry!(fixture, "unknown_future_error")

      server =
        TestHTTPServer.start(fn _request ->
          {418, %{"code" => "invalid_argument", "message" => "teapot"}}
        end)

      counter = :counters.new(1, [])

      try do
        client = http_client(server.port, 30_000)

        {calls, result} =
          retry_while_infrastructure(fn ->
            :counters.add(counter, 1, 1)
            Client.resolve_promise(client, "p", %{})
          end)

        assert calls == 1
        assert :counters.get(counter, 1) == 1
        assert {:error, {:unrecognized_reply, %{status: 418, transport: :http}}} = result
        assert Client.unrecognized_reply?(elem(result, 1))
        refute Client.infrastructure_error?(elem(result, 1))
      after
        TestHTTPServer.stop(server)
      end
    end

    test "an unknown NATS status is neither success nor retryable", %{fixture: fixture} do
      _entry = entry!(fixture, "unknown_future_error")

      {:ok, nats} =
        FakeNats.start_link(
          {:body,
           Jason.encode!(%{
             "kind" => "promise.settle",
             "head" => %{"corrId" => "c", "status" => 418, "version" => "2026-04-01"},
             "data" => "future"
           })}
        )

      counter = :counters.new(1, [])

      try do
        client = nats_client(nats, 100)

        {calls, result} =
          retry_while_infrastructure(fn ->
            :counters.add(counter, 1, 1)
            NatsTransport.request(client, "promise.settle", %{"id" => "p"}, 100)
          end)

        assert calls == 1
        assert :counters.get(counter, 1) == 1
        assert {:error, {418, "promise.settle", "future"}} = result
        assert Client.unrecognized_reply?(elem(result, 1))
        refute Client.infrastructure_error?(elem(result, 1))
      after
        GenServer.stop(nats)
      end
    end

    test "an unknown NATS status in the server error range is not retryable" do
      {:ok, nats} =
        FakeNats.start_link(
          {:body,
           Jason.encode!(%{
             "kind" => "promise.settle",
             "head" => %{"corrId" => "c", "status" => 599, "version" => "2026-04-01"},
             "data" => "future"
           })}
        )

      counter = :counters.new(1, [])

      try do
        client = nats_client(nats, 100)

        {calls, result} =
          retry_while_infrastructure(fn ->
            :counters.add(counter, 1, 1)
            NatsTransport.request(client, "promise.settle", %{"id" => "p"}, 100)
          end)

        assert calls == 1
        assert :counters.get(counter, 1) == 1
        assert {:error, {599, "promise.settle", "future"}} = result
        assert Client.unrecognized_reply?(elem(result, 1))
        refute Client.infrastructure_error?(elem(result, 1))
      after
        GenServer.stop(nats)
      end
    end

    test "a malformed NATS body is not reported as success or retried", %{
      fixture: fixture
    } do
      _entry = entry!(fixture, "malformed_input_envelope")
      {:ok, nats} = FakeNats.start_link({:body, "{not json"})
      counter = :counters.new(1, [])

      try do
        client = nats_client(nats, 100)

        {calls, result} =
          retry_while_infrastructure(fn ->
            :counters.add(counter, 1, 1)
            NatsTransport.request(client, "promise.get", %{"id" => "p"}, 100)
          end)

        assert calls == 1
        assert :counters.get(counter, 1) == 1
        assert {:error, {:malformed_reply, _reason}} = result
        assert Client.unrecognized_reply?(elem(result, 1))
        refute Client.infrastructure_error?(elem(result, 1))
      after
        GenServer.stop(nats)
      end
    end

    test "a NATS envelope without a head is not reported as success", %{fixture: fixture} do
      _entry = entry!(fixture, "malformed_input_envelope")

      {:ok, nats} =
        FakeNats.start_link({:body, Jason.encode!(%{"kind" => "promise.get", "data" => %{}})})

      try do
        client = nats_client(nats, 100)
        result = NatsTransport.request(client, "promise.get", %{"id" => "p"}, 100)

        assert {:error, {:malformed_reply, {:invalid_envelope, _raw}}} = result
        assert Client.unrecognized_reply?(elem(result, 1))
        refute Client.infrastructure_error?(elem(result, 1))
      after
        GenServer.stop(nats)
      end
    end

    test "an unknown HTTP reply to a step write does not invoke the handler again", %{
      fixture: fixture
    } do
      entry = entry!(fixture, "unknown_future_error")
      result = worker_probe(entry)

      assert result.handler_calls == 1
      refute "task.release" in result.requests
      refute Enum.any?(result.requests, &match?({:fulfilled, _state}, &1))
    end

    test "an unknown NATS-shaped reply to a step write does not invoke the handler again" do
      result =
        run_worker_probe(
          "task.fence",
          {:error, {418, "task.fence", "future"}},
          :run_child
        )

      assert result.handler_calls == 1
      refute "task.release" in result.requests
      refute Enum.any?(result.requests, &match?({:fulfilled, _state}, &1))
    end

    test "a malformed reply to a step write does not invoke the handler again" do
      result =
        run_worker_probe(
          "task.fence",
          {:error, {:malformed_reply, :bad_json}},
          :run_child
        )

      assert result.handler_calls == 1
      refute "task.release" in result.requests
      refute Enum.any?(result.requests, &match?({:fulfilled, _state}, &1))
    end

    test "an unknown reply to a recorded settle does not invoke the handler again" do
      result =
        run_worker_probe(
          "task.fence",
          {:error, {:unrecognized_reply, %{code: "future_code"}}},
          :recorded
        )

      assert result.handler_calls == 1
      refute "task.release" in result.requests
      refute Enum.any?(result.requests, &match?({:fulfilled, _state}, &1))
    end

    test "an unknown reply to task completion is not reported as success" do
      result =
        run_worker_probe(
          "task.fulfill",
          {:error, {:unrecognized_reply, %{code: "future_code"}}},
          :return_done
        )

      assert result.handler_calls == 1
      assert "task.fulfill" in result.requests
      refute "task.release" in result.requests
      refute Enum.any?(result.requests, &match?({:fulfilled, _state}, &1))
    end
  end

  describe "local wait timeouts through public APIs" do
    test "the public HTTP client surfaces a local wait timeout" do
      server =
        TestHTTPServer.start(fn _request ->
          Process.sleep(5_000)
          {200, %{}}
        end)

      try do
        client = http_client(server.port, 100)

        assert {:error, {:request_timeout, 100, "promise.get"}} =
                 Client.get_promise(client, "p")
      after
        TestHTTPServer.stop(server)
      end
    end

    test "the public NATS discovery API surfaces a local wait timeout" do
      {:ok, nats} = FakeNats.start_link(:no_reply)

      try do
        client = nats_client(nats, 50)

        assert {:error, %DurableNats.EngineUnavailableError{reason: :timeout}} =
                 Client.engine_info(client, transport: :nats)
      after
        GenServer.stop(nats)
      end
    end
  end

  describe "known disagreements with the decision table" do
    test "4xx replies have no distinct error types", %{fixture: fixture} do
      _entry = entry!(fixture, "malformed_input_request")

      for status <- [400, 403, 404, 409, 422, 501] do
        client = %Client{transport: fn _kind, _data -> {:error, {status, "promise.get", "x"}} end}

        assert {:error, {^status, "promise.get", "x"}} =
                 Client.raw_request(client, "promise.get", %{})
      end

      {:ok, ctx} =
        DurableNats.Context.start_link(
          "wf",
          1,
          [],
          %Client{transport: fn _kind, _data -> {:error, {400, "task.fence", "bad"}} end},
          "nats://workers.default"
        )

      assert_raise DurableNats.RequestError, fn ->
        DurableNats.Context.run(ctx, "child", [])
      end

      Agent.stop(ctx)
    end

    test "a 4xx step write goes through the application retry policy", %{
      fixture: fixture
    } do
      _entry = entry!(fixture, "malformed_input_request")
      result = run_worker_probe("task.fence", {:inner_status, 400}, :run_child)

      assert result.handler_calls == 2
      assert "task.release" in result.requests
      assert {:fulfilled, "rejected"} in result.requests
    end

    test "a fulfill conflict is recognized as lease loss", %{fixture: fixture} do
      _entry = entry!(fixture, "lease_conflict_fulfill")

      assert Client.lease_lost?({409, "task.fulfill", "conflict"})
      assert Client.lease_lost?({409, "task.suspend", "conflict"})
    end

    test "a heartbeat 200 is accepted even though it does not prove renewal", %{
      fixture: fixture
    } do
      entry = entry!(fixture, "lease_conflict_heartbeat")

      assert {:ok, %{head: %{status: 200}}} = http_raw_outcome(entry)

      result = heartbeat_worker_probe(http_raw_outcome(entry))

      assert result.heartbeat
      assert result.handler_calls == 1
      assert {:fulfilled, "resolved"} in result.requests
    end

    test "corrupt task input is rejected instead of parked", %{fixture: fixture} do
      _entry = entry!(fixture, "corrupt_payload_value_decode")
      result = corrupt_worker_probe()

      assert result.handler_calls == 0
      assert {:fulfilled, "rejected"} in result.requests
    end

    test "a local wait timeout releases the task for redelivery", %{fixture: fixture} do
      _entry = entry!(fixture, "local_wait_timeout")

      for reason <- [:timeout, {:request_timeout, 100, "promise.get"}] do
        result = run_worker_probe("task.fence", {:error, reason}, :run_child)

        assert result.handler_calls == 2
        assert "task.release" in result.requests
        refute Enum.any?(result.requests, &match?({:fulfilled, _state}, &1))
      end
    end
  end

  # This is the one place that maps an SDK observable outcome to the table's
  # decision vocabulary. It is intentionally small and explicit.
  defp decision_for({:error_tuple, 400}), do: :correct_request
  defp decision_for({:error_tuple, 404}), do: :reconcile
  defp decision_for({:error_tuple, 409}), do: :reconcile
  defp decision_for({:error_tuple, 429}), do: :retry_same_identity
  defp decision_for({:error_tuple, 503}), do: :retry_same_identity
  defp decision_for({:transport_error, :econnrefused}), do: :retry_same_identity
  defp decision_for({:unrecognized_code, _code}), do: :reconcile
  defp decision_for({:unrecognized_status, _status}), do: :reconcile
  defp decision_for({:unrecognized_status_header, _status}), do: :reconcile
  defp decision_for({:malformed_reply, _reason}), do: :reconcile
  defp decision_for({:ok_reply, 200}), do: :reconcile
  defp decision_for({:decode_error, _exception}), do: :park
  defp decision_for({:local_timeout, _transport}), do: :reconcile

  defp decision_for({:error_tuple, 409}, _code, "version_mismatch"), do: :correct_request
  defp decision_for(observed, code, _reason), do: decision_for(observed, code)

  defp decision_for(_observed, "expired"), do: :correct_request
  defp decision_for(_observed, "generation_closed"), do: :correct_request
  defp decision_for(_observed, "inbox_full"), do: :retry_same_identity
  defp decision_for(_observed, "conflict"), do: :reconcile
  defp decision_for(_observed, "workflow_finished"), do: :reconcile
  defp decision_for(observed, _code), do: decision_for(observed)

  defp decision_matches_fixture(entry, observed, code, reason) do
    Atom.to_string(decision_for(observed, code, reason)) == entry["safe_action"]
  end

  defp transports_for(entry) do
    Enum.filter([:nats, :http], fn transport ->
      entry[Atom.to_string(transport)] != nil
    end)
  end

  defp entry!(fixture, id) do
    Enum.find(fixture["entries"], &(&1["id"] == id)) ||
      flunk("fixture entry #{inspect(id)} is missing")
  end

  defp signal_data_code(entry) do
    described = get_in(entry, ["sdk_errors", "elixir"]) || ""

    case Regex.run(~r/data\.code ([A-Za-z0-9_]+)/, described) do
      [_, code] -> code
      _ -> nil
    end
  end

  defp observe(%{"id" => "signal_" <> _} = entry, transport) do
    result = signal_result(entry, transport)

    normalize =
      case transport do
        :nats -> normalize_nats(result)
        :http -> normalize_http(result)
      end

    with_raw_fields(result, normalize)
  end

  defp observe(%{"id" => "cancel_" <> _} = entry, :http) do
    # No SDK cancel API exists yet, and ConnectTransport routes only known
    # kinds. A raw caller posts to the Connect endpoint directly.
    {status, body} = http_reply(entry)
    server = TestHTTPServer.start(fn _request -> {status, body} end)

    try do
      {_kind, data} = request_for(entry)
      response = Req.post!("http://127.0.0.1:#{server.port}/raw", json: data)
      message = if is_map(response.body), do: response.body["message"] || "", else: ""

      raw_code =
        case Regex.run(~r/failed: ([a-z][a-z0-9_]*): /, message) do
          [_, code] -> code
          _ -> nil
        end

      observed =
        if response.status >= 400 do
          {:error_tuple, response.status}
        else
          {:ok_reply, response.status}
        end

      {observed, entry["nats"]["status"], raw_code, nil}
    after
      TestHTTPServer.stop(server)
    end
  end

  defp signal_result(entry, :nats) do
    {:body, body} = nats_reply(entry)
    {:ok, nats} = FakeNats.start_link({:body, body})

    try do
      entry
      |> signal_call(nats_client(nats, 100), :nats)
    after
      GenServer.stop(nats)
    end
  end

  defp signal_result(entry, :http) do
    {status, body} = http_reply(entry)
    server = TestHTTPServer.start(fn _request -> {status, body} end)

    try do
      signal_call(entry, http_client(server.port, 30_000), :connect)
    after
      TestHTTPServer.stop(server)
    end
  end

  defp signal_call(entry, client, transport) do
    {kind, data} = request_for(entry)
    opts = Map.put(data, "transport", transport)

    case kind do
      "signal.send" -> Signals.send(client, opts)
      "signal.receive" -> Signals.receive(client, opts)
      "signal.bind" -> Signals.bind(client, opts)
      "signal.receipt" -> Signals.receipt(client, opts)
      "signal.close" -> Signals.close(client, opts)
    end
  end

  defp observe(entry, :http) do
    case http_reply(entry) do
      :connection_refused ->
        {kind, data} = request_for(entry)
        entry_client = http_client(closed_port(), 30_000)

        result = Client.raw_request(entry_client, kind, data)
        with_raw_reason(result, normalize_http(result))

      :timeout ->
        server =
          TestHTTPServer.start(fn _request ->
            Process.sleep(5_000)
            {200, %{}}
          end)

        try do
          {kind, data} = request_for(entry)
          entry_client = http_client(server.port, 100)

          result = Client.raw_request(entry_client, kind, data)
          with_raw_reason(result, normalize_http(result))
        after
          TestHTTPServer.stop(server)
        end

      {status, body} ->
        server = TestHTTPServer.start(fn _request -> {status, body} end)

        try do
          result = call_http(entry, server.port)
          with_raw_reason(result, normalize_http(result))
        after
          TestHTTPServer.stop(server)
        end
    end
  end

  defp observe(entry, :nats) do
    case nats_reply(entry) do
      :no_reply ->
        {:ok, nats} = FakeNats.start_link(:no_reply)

        try do
          {kind, data} = request_for(entry)

          result = nats |> nats_client(100) |> NatsTransport.request(kind, data, 100)
          with_raw_reason(result, normalize_nats(result))
        after
          GenServer.stop(nats)
        end

      {:status, status, description} ->
        {:ok, nats} = FakeNats.start_link({:status, status, description})

        try do
          {kind, data} = request_for(entry)

          result = nats |> nats_client(100) |> NatsTransport.request(kind, data, 100)
          with_raw_reason(result, normalize_nats(result))
        after
          GenServer.stop(nats)
        end

      {:body, body} ->
        {:ok, nats} = FakeNats.start_link({:body, body})

        try do
          result = call_nats(entry, nats)
          with_raw_reason(result, normalize_nats(result))
        after
          GenServer.stop(nats)
        end
    end
  end

  defp with_raw_fields(result, observed) do
    {raw_status, raw_code, raw_reason} = raw_error_fields(result)
    {observed, raw_status, raw_code, raw_reason}
  end

  defp raw_error_fields({:error, {status, _kind, data}}) when is_integer(status) do
    code = if is_map(data), do: data["code"], else: nil
    reason = if is_map(data), do: data["reason"], else: nil
    {status, code, reason}
  end

  defp raw_error_fields(_result), do: {nil, nil, nil}

  defp with_raw_reason(result, observed) do
    {observed, nil, nil, raw_error_reason(result)}
  end

  defp raw_error_reason({:error, {status, _kind, data}})
       when is_integer(status) and is_map(data) do
    data["reason"]
  end

  defp raw_error_reason(_result), do: nil

  defp call_http(%{"id" => "corrupt_payload_value_decode"}, port) do
    client = http_client(port, 5_000)

    case Client.get_promise(client, "corrupt") do
      {:ok, promise} -> decode_outcome(promise.param)
      other -> other
    end
  end

  defp call_http(entry, port) do
    {kind, data} = request_for(entry)
    Client.raw_request(http_client(port, 5_000), kind, data)
  end

  defp call_nats(%{"id" => "corrupt_payload_value_decode"} = entry, nats) do
    {kind, data} = request_for(entry)
    client = nats_client(nats, 100)

    case NatsTransport.request(client, kind, data, 100) do
      {:ok, response} ->
        raw_promise = response.data["promise"] || response.data[:promise]
        decode_outcome(DurableNats.Wire.normalize_promise(raw_promise).param)

      other ->
        other
    end
  end

  defp call_nats(entry, nats) do
    {kind, data} = request_for(entry)
    NatsTransport.request(nats_client(nats, 100), kind, data, 100)
  end

  defp decode_outcome(param) do
    case Codec.decode_args_safe(param) do
      {:ok, _args} -> {:unexpected_decode_success, param}
      {:error, exception} -> {:decode_error, exception.__struct__}
    end
  end

  defp normalize_http({:error, {:unrecognized_reply, %{code: code}}}) when not is_nil(code),
    do: {:unrecognized_code, code}

  defp normalize_http({:error, {:unrecognized_reply, %{reason: reason}}}),
    do: {:unrecognized_code, reason}

  defp normalize_http({:error, {:unrecognized_reply, _details}}),
    do: {:unrecognized_code, nil}

  defp normalize_http({:error, {status, _kind, _data}}) when is_integer(status),
    do: {:error_tuple, status}

  defp normalize_http({:error, %Req.TransportError{reason: reason}}),
    do: {:transport_error, reason}

  defp normalize_http({:error, {:request_timeout, _timeout, _kind}}),
    do: {:local_timeout, :http}

  defp normalize_http({:ok, response}), do: {:ok_reply, response.head.status}
  defp normalize_http({:decode_error, _exception} = outcome), do: outcome

  defp normalize_nats({:error, {status, _kind, _data} = reason}) when is_integer(status) do
    if Client.unrecognized_reply?(reason) do
      {:unrecognized_status, status}
    else
      {:error_tuple, status}
    end
  end

  defp normalize_nats({:error, {:malformed_reply, _reason}}), do: {:malformed_reply, :nats}

  defp normalize_nats({:error, {:nats_status, status, _description}}),
    do: {:unrecognized_status_header, status}

  defp normalize_nats({:error, :timeout}), do: {:local_timeout, :nats}
  defp normalize_nats({:ok, response}), do: {:ok_reply, response.head.status}
  defp normalize_nats({:decode_error, _exception} = outcome), do: outcome

  defp http_reply(%{"id" => "unavailable_engine_http_connect"}), do: :connection_refused
  defp http_reply(%{"id" => "local_wait_timeout"}), do: :timeout

  defp http_reply(entry) do
    spec = entry["http"]

    body =
      case spec["body_shape"] do
        "connect_error" ->
          message =
            if String.starts_with?(entry["id"], "signal_") or
                 String.starts_with?(entry["id"], "cancel_") do
              case signal_data_code(entry) do
                nil -> "#{entry["operation"]} failed: not found"
                code -> "#{entry["operation"]} failed: #{code}: fixture #{entry["id"]}"
              end
            else
              (spec["message_prefix"] || "") <> "fixture #{entry["id"]}"
            end

          %{"code" => spec["code"], "message" => message}

        "object" ->
          case entry["id"] do
            "corrupt_payload_value_decode" -> %{"promise" => corrupt_promise_json()}
            "lease_conflict_heartbeat" -> %{"status" => 200}
            _ -> %{}
          end

        _ ->
          %{}
      end

    {spec["status"], body}
  end

  defp nats_reply(%{"id" => "unavailable_engine_nats_no_responder"}),
    do: {:status, "503", "no responders"}

  defp nats_reply(%{"id" => "local_wait_timeout"}), do: :no_reply

  defp nats_reply(entry) do
    spec = entry["nats"]

    data =
      case spec["data_shape"] do
        "string" ->
          "fixture #{entry["id"]}"

        "connect_error" ->
          data = %{"message" => "fixture #{entry["id"]}"}
          code = signal_data_code(entry)
          reason = spec["data_reason"]
          data = if code, do: Map.put(data, "code", code), else: data

          if reason do
            data
            |> Map.put("reason", reason)
            |> Map.put_new("code", reason)
          else
            data
          end

        "object" ->
          cond do
            entry["id"] == "corrupt_payload_value_decode" ->
              %{"promise" => corrupt_promise_json()}

            String.starts_with?(entry["id"], "signal_") or
                String.starts_with?(entry["id"], "cancel_") ->
              %{
                "code" => signal_data_code(entry),
                "message" => "fixture #{entry["id"]}"
              }

            true ->
              %{}
          end

        _ ->
          %{}
      end

    envelope = %{
      "kind" => spec["kind"] || "",
      "head" => %{
        "corrId" => spec["corrId"] || "c",
        "status" => spec["status"],
        "version" => "2026-04-01"
      },
      "data" => data
    }

    {:body, Jason.encode!(envelope)}
  end

  defp corrupt_promise_json do
    %{
      "id" => "corrupt",
      "state" => "pending",
      "param" => %{"data" => Base.url_encode64("not json", padding: false)},
      "value" => %{},
      "tags" => %{},
      "timeoutAt" => 0,
      "createdAt" => 0
    }
  end

  defp request_for(%{"operation" => "signal.send"}) do
    {"signal.send",
     %{
       "inbox" => "inbox",
       "signal" => "signal",
       "messageId" => "message",
       "payload" => %{}
     }}
  end

  defp request_for(%{"operation" => "signal.receipt"}) do
    {"signal.receipt", %{"inbox" => "inbox", "signal" => "signal", "messageId" => "message"}}
  end

  defp request_for(%{"operation" => "signal.bind"}) do
    {"signal.bind", %{"inbox" => "inbox", "generation" => 1, "taskId" => "task"}}
  end

  defp request_for(%{"operation" => "cancel.request"}) do
    {"cancel.request",
     %{
       "id" => "run",
       "cancelId" => "cancel",
       "reason" => %{"version" => 1, "code" => "stop", "detail" => ""}
     }}
  end

  defp request_for(%{"operation" => "cancel.get"}) do
    {"cancel.get", %{"id" => "run"}}
  end

  defp request_for(%{"operation" => "cancel.ack"}) do
    {"cancel.ack",
     %{
       "id" => "run",
       "pid" => "pid",
       "version" => 1,
       "effect" => %{"certainty" => "none"},
       "cleanup" => %{"outcome" => "completed"}
     }}
  end

  defp request_for(%{"operation" => "cancel.reconcile"}) do
    {"cancel.reconcile", %{"id" => "run", "outcome" => "no_effect", "evidence" => ""}}
  end

  defp request_for(%{"id" => "cancel_parent_canceled_promise_create"}) do
    {"promise.create",
     %{
       "id" => "run.0",
       "timeoutAt" => 1,
       "param" => %{},
       "tags" => %{"workflow:parent" => "run"}
     }}
  end

  defp request_for(%{"id" => "cancel_parent_canceled_task_create"}) do
    {"task.create",
     %{
       "pid" => "pid",
       "ttl" => 1000,
       "action" => %{
         "kind" => "promise.create",
         "data" => %{
           "id" => "run.0",
           "timeoutAt" => 1,
           "param" => %{},
           "tags" => %{"workflow:parent" => "run"}
         }
       }
     }}
  end

  defp request_for(%{"id" => id}) do
    case id do
      "malformed_input_request" ->
        {"promise.settle", %{"id" => "p", "state" => "bogus", "value" => %{}}}

      "malformed_input_envelope" ->
        {"promise.get", %{}}

      "quota_state_payload_limit" ->
        {"promise.create", %{"id" => "p", "timeoutAt" => 0, "param" => %{}, "tags" => %{}}}

      "missing_evidence_task_acquire" ->
        {"task.acquire", %{"id" => "missing", "version" => 0, "pid" => "p", "ttl" => 1000}}

      "lease_conflict_task_acquire_version_mismatch" ->
        {"task.acquire", %{"id" => "t", "version" => 1, "pid" => "p", "ttl" => 1000}}

      "malformed_input_function_version" ->
        {"promise.create",
         %{
           "id" => "p",
           "timeoutAt" => 0,
           "param" => %{},
           "tags" => %{"workflow:fn-version" => "bad.version"}
         }}

      "lease_conflict_fulfill" ->
        {"task.fulfill",
         %{
           "id" => "t",
           "version" => 1,
           "action" => %{
             "kind" => "promise.settle",
             "data" => %{"id" => "t", "state" => "resolved", "value" => %{}}
           }
         }}

      "lease_conflict_suspend" ->
        {"task.suspend", %{"id" => "t", "version" => 1, "actions" => []}}

      "lease_conflict_heartbeat" ->
        {"task.heartbeat", %{"pid" => "p", "tasks" => [%{"id" => "t", "version" => 1}]}}

      _ ->
        {"promise.get", %{"id" => "p"}}
    end
  end

  defp http_client(port, timeout_ms) do
    %Client{
      http_url: "http://127.0.0.1:#{port}",
      origin: "test",
      request_timeout_ms: timeout_ms
    }
  end

  defp nats_client(nats, timeout_ms) do
    %Client{
      origin: "test",
      lazy_nats: nats,
      request_timeout_ms: timeout_ms
    }
  end

  defp closed_port do
    {:ok, socket} = :gen_tcp.listen(0, [:binary, active: false, reuseaddr: true])
    {:ok, port} = :inet.port(socket)
    :gen_tcp.close(socket)
    port
  end

  defp http_raw_outcome(entry) do
    case http_reply(entry) do
      :connection_refused ->
        {kind, data} = request_for(entry)
        Client.raw_request(http_client(closed_port(), 30_000), kind, data)

      :timeout ->
        server =
          TestHTTPServer.start(fn _request ->
            Process.sleep(5_000)
            {200, %{}}
          end)

        try do
          {kind, data} = request_for(entry)
          Client.raw_request(http_client(server.port, 100), kind, data)
        after
          TestHTTPServer.stop(server)
        end

      {status, body} ->
        server = TestHTTPServer.start(fn _request -> {status, body} end)

        try do
          {kind, data} = request_for(entry)
          Client.raw_request(http_client(server.port, 30_000), kind, data)
        after
          TestHTTPServer.stop(server)
        end
    end
  end

  defp worker_probe(%{"id" => "missing_evidence_task_acquire"} = entry) do
    acquire_worker_probe(http_raw_outcome(entry))
  end

  defp worker_probe(%{"id" => "lease_conflict_task_acquire_version_mismatch"} = entry) do
    acquire_worker_probe(http_raw_outcome(entry))
  end

  defp worker_probe(%{"id" => "corrupt_payload_value_decode"}) do
    corrupt_worker_probe()
  end

  defp worker_probe(%{"id" => "lease_conflict_heartbeat"} = entry) do
    heartbeat_worker_probe(http_raw_outcome(entry))
  end

  defp worker_probe(entry) do
    id = entry["id"]
    raw = http_raw_outcome(entry)
    {target, injected} = worker_injection(id, raw)

    handler =
      if id in ["missing_evidence_promise_get", "lease_conflict_fulfill"] do
        :return_done
      else
        :run_child
      end

    run_worker_probe(target, injected, handler)
  end

  defp worker_injection(id, raw)
       when id in [
              "malformed_input_request",
              "quota_state_payload_limit",
              "malformed_input_function_version"
            ] do
    {:error, {status, _kind, _data}} = raw
    {"task.fence", {:inner_status, status}}
  end

  defp worker_injection("missing_evidence_promise_get", raw), do: {"promise.get", raw}
  defp worker_injection("lease_conflict_fulfill", raw), do: {"task.fulfill", raw}
  defp worker_injection("lease_conflict_suspend", raw), do: {"task.suspend", raw}
  defp worker_injection(_id, raw), do: {"task.fence", raw}

  defp run_worker_probe(target, injected, handler_kind) do
    parent = self()
    counter = :counters.new(1, [])
    handler = worker_handler(handler_kind, counter)
    transport = worker_transport(parent, target, injected)
    state = worker_state(transport, handler)
    promise = %{id: "wf", tags: %{"workflow:fn" => "wf"}, param: %{}}

    drain()
    Worker.run_function("wf", 1, promise, [], state)
    first = drain()

    if "task.release" in first do
      Worker.run_function("wf", 1, promise, [], state)
    end

    %{requests: first ++ drain(), handler_calls: :counters.get(counter, 1)}
  end

  defp worker_handler(:run_child, counter) do
    fn ctx, _args ->
      :counters.add(counter, 1, 1)
      DurableNats.Context.run(ctx, "child", [])
    end
  end

  defp worker_handler(:return_done, counter) do
    fn _ctx, _args ->
      :counters.add(counter, 1, 1)
      :done
    end
  end

  defp worker_handler(:recorded, counter) do
    fn ctx, _args ->
      :counters.add(counter, 1, 1)
      DurableNats.Context.now(ctx)
    end
  end

  defp worker_transport(parent, target, injected) do
    fn kind, data ->
      send(parent, {:request, kind})

      cond do
        kind == target ->
          case injected do
            {:inner_status, status} ->
              {:ok, %{data: %{action: %{head: %{status: status}, data: %{promise: %{}}}}}}

            other ->
              other
          end

        kind == "promise.get" ->
          {:error, {404, "promise.get", "not found"}}

        kind == "task.fence" ->
          {:ok, %{data: %{}}}

        kind == "task.suspend" ->
          {:ok, %{head: %{status: 200}, data: %{}}}

        kind == "task.fulfill" ->
          send(parent, {:fulfilled, data["action"]["data"]["state"]})
          {:ok, %{data: %{}}}

        kind == "task.release" ->
          {:ok, %{data: %{}}}

        true ->
          {:ok, %{data: %{}}}
      end
    end
  end

  defp worker_state(transport, handler) do
    %{
      client: %Client{group: "default", origin: "default", transport: transport},
      functions: %{
        "wf" => {handler, retry: RetryPolicy.constant(max_attempts: 2, delay_ms: 0)}
      },
      worker_address: "nats://workers.default",
      attempts: Attempts.new()
    }
  end

  defp acquire_worker_probe(raw) do
    parent = self()
    counter = :counters.new(1, [])
    {:ok, nats} = FakeNats.start_link(:no_reply)

    transport = fn kind, _data ->
      send(parent, {:request, kind})

      case kind do
        "task.acquire" -> raw
        _ -> {:ok, %{data: %{}}}
      end
    end

    client = %Client{
      group: "g",
      origin: "g",
      lazy_nats: nats,
      transport: transport,
      request_timeout_ms: 100
    }

    {:ok, worker} =
      Worker.start_link(client, %{
        "wf" => {fn _ctx, _args -> :counters.add(counter, 1, 1) end, []}
      })

    body = Jason.encode!(%{kind: "execute", data: %{task: %{id: "wf", version: 0}}})
    send(worker, {:msg, %{body: body}})
    :ok = Worker.stop(worker, 30_000)

    %{requests: drain(), handler_calls: :counters.get(counter, 1)}
  end

  defp corrupt_worker_probe do
    parent = self()
    counter = :counters.new(1, [])

    transport = fn
      "task.fulfill", data ->
        send(parent, {:request, "task.fulfill"})
        send(parent, {:fulfilled, data["action"]["data"]["state"]})
        {:ok, %{data: %{}}}

      "promise.get", _data ->
        {:error, {404, "promise.get", "not found"}}

      kind, _data ->
        send(parent, {:request, kind})
        {:ok, %{data: %{}}}
    end

    state = worker_state(transport, fn _ctx, _args -> :counters.add(counter, 1, 1) end)

    promise = %{
      id: "wf",
      tags: %{"workflow:fn" => "wf"},
      param: %{"data" => Base.url_encode64("not json", padding: false)}
    }

    drain()
    Worker.run_function("wf", 1, promise, [], state)
    %{requests: drain(), handler_calls: :counters.get(counter, 1)}
  end

  defp heartbeat_worker_probe(raw) do
    parent = self()
    counter = :counters.new(1, [])
    {:ok, nats} = FakeNats.start_link(:no_reply)

    transport = fn
      "task.acquire", _data ->
        send(parent, {:request, "task.acquire"})

        {:ok,
         %{
           data: %{
             task: %{version: 1},
             promise: %{id: "wf", tags: %{"workflow:fn" => "wf"}, param: %{}},
             preload: []
           }
         }}

      "task.heartbeat", _data ->
        send(parent, {:request, "task.heartbeat"})
        send(parent, :heartbeat)
        raw

      "task.fulfill", data ->
        send(parent, {:request, "task.fulfill"})
        send(parent, {:fulfilled, data["action"]["data"]["state"]})
        {:ok, %{data: %{}}}

      "promise.get", _data ->
        {:error, {404, "promise.get", "not found"}}

      kind, _data ->
        send(parent, {:request, kind})
        {:ok, %{data: %{}}}
    end

    client = %Client{
      group: "g",
      origin: "g",
      lazy_nats: nats,
      transport: transport,
      request_timeout_ms: 100
    }

    handler = fn _ctx, _args ->
      :counters.add(counter, 1, 1)
      send(parent, {:handler_waiting, self()})

      receive do
        :finish -> :done
      after
        60_000 -> :timeout
      end
    end

    {:ok, worker} = Worker.start_link(client, %{"wf" => {handler, []}}, ttl: 2_000)
    body = Jason.encode!(%{kind: "execute", data: %{task: %{id: "wf", version: 0}}})
    send(worker, {:msg, %{body: body}})

    assert_receive {:handler_waiting, handler_pid}, 30_000
    assert_receive :heartbeat, 30_000
    send(handler_pid, :finish)
    assert_receive {:fulfilled, fulfilled_state}, 30_000
    :ok = Worker.stop(worker, 30_000)

    %{
      requests: [{:fulfilled, fulfilled_state} | drain()],
      heartbeat: true,
      handler_calls: :counters.get(counter, 1)
    }
  end

  defp assert_worker(_entry, :not_applicable), do: :ok

  defp assert_worker(entry, {:application_retry, expected_calls}) do
    result = worker_probe(entry)

    assert result.handler_calls == expected_calls,
           "#{entry["id"]}: expected #{expected_calls} handler calls, got #{result.handler_calls}"

    assert "task.release" in result.requests
    assert {:fulfilled, "rejected"} in result.requests
  end

  defp assert_worker(entry, {:transport_release, expected_calls}) do
    result = worker_probe(entry)

    assert result.handler_calls == expected_calls,
           "#{entry["id"]}: expected #{expected_calls} handler calls, got #{result.handler_calls}"

    assert "task.release" in result.requests
    refute Enum.any?(result.requests, &match?({:fulfilled, _state}, &1))
  end

  defp assert_worker(entry, {:fulfilled_resolved, expected_calls}) do
    result = worker_probe(entry)

    assert result.handler_calls == expected_calls,
           "#{entry["id"]}: expected #{expected_calls} handler calls, got #{result.handler_calls}"

    assert {:fulfilled, "resolved"} in result.requests
    refute "task.release" in result.requests
  end

  defp assert_worker(entry, {:no_retry, expected_calls}) do
    result = worker_probe(entry)

    assert result.handler_calls == expected_calls,
           "#{entry["id"]}: expected #{expected_calls} handler calls, got #{result.handler_calls}"

    refute "task.release" in result.requests
    refute Enum.any?(result.requests, &match?({:fulfilled, _state}, &1))
  end

  defp assert_worker(entry, {:abandoned, expected_calls}) do
    result = worker_probe(entry)

    assert result.handler_calls == expected_calls,
           "#{entry["id"]}: expected #{expected_calls} handler calls, got #{result.handler_calls}"

    assert "task.suspend" in result.requests
    refute "task.release" in result.requests
    refute Enum.any?(result.requests, &match?({:fulfilled, _state}, &1))
  end

  defp assert_worker(entry, {:parked, expected_calls}) do
    result = worker_probe(entry)

    assert result.handler_calls == expected_calls,
           "#{entry["id"]}: expected #{expected_calls} handler calls, got #{result.handler_calls}"

    refute "task.release" in result.requests
    refute Enum.any?(result.requests, &match?({:fulfilled, _state}, &1))
  end

  defp assert_worker(entry, {:auto_reject, expected_calls}) do
    result = worker_probe(entry)

    assert result.handler_calls == expected_calls,
           "#{entry["id"]}: expected #{expected_calls} handler calls, got #{result.handler_calls}"

    assert {:fulfilled, "rejected"} in result.requests
  end

  defp assert_worker(entry, {:no_handler, expected_calls}) do
    result = worker_probe(entry)

    assert result.handler_calls == expected_calls,
           "#{entry["id"]}: expected #{expected_calls} handler calls, got #{result.handler_calls}"

    refute "task.release" in result.requests
    refute Enum.any?(result.requests, &match?({:fulfilled, _state}, &1))
  end

  defp assert_worker(entry, {:heartbeat_ok, expected_calls}) do
    result = worker_probe(entry)

    assert result.handler_calls == expected_calls,
           "#{entry["id"]}: expected #{expected_calls} handler calls, got #{result.handler_calls}"

    assert result.heartbeat
    assert {:fulfilled, "resolved"} in result.requests
  end

  defp retry_while_infrastructure(fun) do
    Enum.reduce_while(1..3, {0, nil}, fn _attempt, {calls, _result} ->
      result = fun.()
      calls = calls + 1

      case result do
        {:error, reason} ->
          if Client.infrastructure_error?(reason) do
            {:cont, {calls, result}}
          else
            {:halt, {calls, result}}
          end

        _ ->
          {:halt, {calls, result}}
      end
    end)
  end

  defp drain(acc \\ []) do
    receive do
      {:request, kind} -> drain([kind | acc])
      {:fulfilled, state} -> drain([{:fulfilled, state} | acc])
      :heartbeat -> drain(acc)
    after
      0 -> Enum.reverse(acc)
    end
  end
end
