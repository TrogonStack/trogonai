defmodule DurableNats.SignalsTest do
  use ExUnit.Case, async: true

  alias DurableNats.{
    Attempts,
    Client,
    ConnectTransport,
    Context,
    Local,
    Replay,
    Signals,
    SignalSuspendError,
    Worker
  }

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
        {:body, body} -> send(caller, {:msg, %{topic: inbox, body: body}})
        :no_reply -> :ok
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

  defp http_client(port) do
    %Client{
      http_url: "http://127.0.0.1:#{port}",
      origin: "test",
      request_timeout_ms: 5_000
    }
  end

  defp nats_client(nats) do
    %Client{origin: "test", lazy_nats: nats, request_timeout_ms: 5_000}
  end

  defp nats_reply(kind, status, data) do
    Jason.encode!(%{
      "kind" => kind,
      "head" => %{"corrId" => "c", "status" => status, "version" => "2026-04-01"},
      "data" => data
    })
  end

  defp receipt(overrides) do
    Map.merge(
      %{
        "inbox" => "inbox",
        "signal" => "approval",
        "messageId" => "m-1",
        "sequence" => 1,
        "state" => "accepted",
        "payloadHash" => "hash",
        "acceptedAt" => 123,
        "deliveryCount" => 0,
        "generation" => 0
      },
      overrides
    )
  end

  defp delivery do
    receipt(%{
      "state" => "delivered",
      "deliveredAt" => 124,
      "deliveryCount" => 1,
      "generation" => 1
    })
    |> Map.put("payload", %{"data" => "aGVsbG8="})
  end

  defp request_capture do
    parent = self()
    {parent, fn kind, data -> send(parent, {:request, kind, data}) end}
  end

  defp capture_reply(reply) do
    fn _kind, _data -> reply end
  end

  describe "Connect endpoint and request bodies" do
    test "maps every signal kind to SignalService" do
      assert ConnectTransport.endpoint("signal.send") == {"SignalService", "Send"}
      assert ConnectTransport.endpoint("signal.receive") == {"SignalService", "Receive"}
      assert ConnectTransport.endpoint("signal.bind") == {"SignalService", "Bind"}
      assert ConnectTransport.endpoint("signal.receipt") == {"SignalService", "Receipt"}
      assert ConnectTransport.endpoint("signal.close") == {"SignalService", "Close"}
    end

    test "builds a send body with every option" do
      body =
        ConnectTransport.build_http_body("signal.send", "origin", %{
          "inbox" => "inbox",
          "signal" => "approval",
          "messageId" => "m-1",
          "payload" => %{"data" => "aGVsbG8="},
          "timeoutAt" => 1_700_000_000_000,
          "generation" => 2,
          "inboxCapacity" => 16,
          "signalCapacity" => 8
        })

      assert body == %{
               "origin" => "origin",
               "inbox" => "inbox",
               "signal" => "approval",
               "messageId" => "m-1",
               "payload" => %{"data" => "aGVsbG8="},
               "timeoutAt" => 1_700_000_000_000,
               "generation" => 2,
               "inboxCapacity" => 16,
               "signalCapacity" => 8
             }
    end

    test "omits absent send options and defaults the payload" do
      body =
        ConnectTransport.build_http_body("signal.send", "origin", %{
          "inbox" => "inbox",
          "signal" => "approval",
          "messageId" => "m-1"
        })

      assert body == %{
               "origin" => "origin",
               "inbox" => "inbox",
               "signal" => "approval",
               "messageId" => "m-1",
               "payload" => %{}
             }
    end

    test "omits explicit nil send options" do
      body =
        ConnectTransport.build_http_body("signal.send", "origin", %{
          "inbox" => "inbox",
          "signal" => "approval",
          "messageId" => "m-1",
          "timeoutAt" => nil,
          "generation" => nil,
          "inboxCapacity" => nil,
          "signalCapacity" => nil
        })

      assert body == %{
               "origin" => "origin",
               "inbox" => "inbox",
               "signal" => "approval",
               "messageId" => "m-1",
               "payload" => %{}
             }
    end

    test "builds receive defaults and copies task fields" do
      assert ConnectTransport.build_http_body("signal.receive", "origin", %{
               "inbox" => "inbox",
               "signal" => "approval"
             }) == %{
               "origin" => "origin",
               "inbox" => "inbox",
               "signal" => "approval",
               "cursor" => 0,
               "wait" => false
             }

      body =
        ConnectTransport.build_http_body("signal.receive", "origin", %{
          "inbox" => "inbox",
          "signal" => "approval",
          "taskId" => "task-a",
          "version" => 7,
          "generation" => 2,
          "cursor" => 3,
          "wait" => true
        })

      assert body == %{
               "origin" => "origin",
               "inbox" => "inbox",
               "signal" => "approval",
               "cursor" => 3,
               "wait" => true,
               "taskId" => "task-a",
               "version" => 7,
               "generation" => 2
             }
    end

    test "builds bind, receipt, and close bodies" do
      assert ConnectTransport.build_http_body("signal.bind", "origin", %{
               "inbox" => "inbox",
               "generation" => 2,
               "taskId" => "task-b"
             }) == %{
               "origin" => "origin",
               "inbox" => "inbox",
               "generation" => 2,
               "taskId" => "task-b"
             }

      assert ConnectTransport.build_http_body("signal.receipt", "origin", %{
               "inbox" => "inbox",
               "signal" => "approval",
               "messageId" => "m-1"
             }) == %{
               "origin" => "origin",
               "inbox" => "inbox",
               "signal" => "approval",
               "messageId" => "m-1"
             }

      assert ConnectTransport.build_http_body("signal.close", "origin", %{
               "inbox" => "inbox"
             }) == %{"origin" => "origin", "inbox" => "inbox"}
    end
  end

  describe "response normalization" do
    test "normalizes proto int64 receipt fields" do
      resp =
        ConnectTransport.reconstruct_response("signal.send", "c", 200, %{
          "receipt" =>
            receipt(%{
              "sequence" => "1",
              "acceptedAt" => "123",
              "deliveryCount" => "0",
              "generation" => "0",
              "timeoutAt" => "1700000000000"
            }),
          "duplicate" => true,
          "activeGeneration" => "2"
        })

      assert resp.head.status == 200
      assert resp.data.receipt.sequence == 1
      assert resp.data.receipt.acceptedAt == 123
      assert resp.data.receipt.timeoutAt == 1_700_000_000_000
      assert resp.data.duplicate == true
      assert resp.data.activeGeneration == 2
    end

    test "normalizes a nested Connect delivery" do
      resp =
        ConnectTransport.reconstruct_response("signal.receive", "c", 200, %{
          "message" => %{
            "receipt" => %{
              "inbox" => "inbox",
              "signal" => "approval",
              "messageId" => "m-1",
              "sequence" => "1",
              "state" => "delivered",
              "payloadHash" => "hash",
              "acceptedAt" => "123",
              "deliveredAt" => "124",
              "deliveryCount" => "1",
              "generation" => "1"
            },
            "payload" => %{"data" => "aGVsbG8="}
          },
          "waiting" => false,
          "replay" => false,
          "activeGeneration" => "1"
        })

      assert resp.data.message.receipt.messageId == "m-1"
      assert resp.data.message.receipt.sequence == 1
      assert resp.data.message.receipt.deliveryCount == 1
      assert resp.data.message.payload == %{data: "aGVsbG8="}
      assert resp.data.activeGeneration == 1
    end

    test "normalizes bind, receipt, and close responses" do
      bind =
        ConnectTransport.reconstruct_response("signal.bind", "c", 200, %{
          "inbox" => "inbox",
          "activeGeneration" => "2",
          "taskId" => "task-b"
        })

      assert bind.data == %{inbox: "inbox", activeGeneration: 2, taskId: "task-b"}

      lookup =
        ConnectTransport.reconstruct_response("signal.receipt", "c", 200, %{
          "receipt" => receipt(%{"sequence" => "1"}),
          "activeGeneration" => "0"
        })

      assert lookup.data.receipt.sequence == 1
      assert lookup.data.activeGeneration == 0

      close =
        ConnectTransport.reconstruct_response("signal.close", "c", 200, %{
          "inbox" => "inbox",
          "state" => "terminal"
        })

      assert close.data == %{inbox: "inbox", state: "terminal"}
    end

    test "normalizes the flattened NATS delivery through the client API" do
      {:ok, nats} =
        FakeNats.start_link(
          {:body,
           nats_reply("signal.receive", 200, %{
             "message" => delivery(),
             "waiting" => false,
             "replay" => true,
             "activeGeneration" => 1
           })}
        )

      try do
        assert {:ok, result} =
                 Signals.receive(nats_client(nats),
                   inbox: "inbox",
                   signal: "approval",
                   transport: :nats
                 )

        assert result.message.receipt.messageId == "m-1"
        assert result.message.receipt.deliveryCount == 1
        assert result.message.payload == %{data: "aGVsbG8="}
        assert result.replay == true
        assert result.activeGeneration == 1
      after
        GenServer.stop(nats)
      end
    end

    test "a success reply without its required receipt is malformed" do
      {:ok, nats} =
        FakeNats.start_link({:body, nats_reply("signal.send", 200, %{"duplicate" => false})})

      try do
        assert {:error, {:malformed_reply, _reason}} =
                 Signals.send(nats_client(nats),
                   inbox: "inbox",
                   signal: "approval",
                   message_id: "m-1",
                   transport: :nats
                 )
      after
        GenServer.stop(nats)
      end
    end
  end

  describe "signal refusals" do
    @refusals [
      {"conflict", 409, %{"receipt" => %{"sequence" => 1}}},
      {"workflow_finished", 409, %{}},
      {"generation_closed", 409, %{"activeGeneration" => 3}},
      {"expired", 410, %{}},
      {"inbox_full", 429, %{"retryable" => true}}
    ]

    for {code, status, extra} <- @refusals do
      test "NATS keeps #{code} and the rest of the data map" do
        data =
          Map.merge(
            %{"code" => unquote(code), "message" => "refused"},
            unquote(Macro.escape(extra))
          )

        {:ok, nats} =
          FakeNats.start_link({:body, nats_reply("signal.send", unquote(status), data)})

        try do
          assert {:error, {unquote(status), "signal.send", error_data}} =
                   Signals.send(nats_client(nats),
                     inbox: "inbox",
                     signal: "approval",
                     message_id: "m-1",
                     transport: :nats
                   )

          assert error_data["code"] == unquote(code)
          assert error_data["message"] == "refused"

          for {key, value} <- unquote(Macro.escape(extra)) do
            assert error_data[key] == value
          end

          refute Client.unrecognized_reply?({unquote(status), "signal.send", error_data})
        after
          GenServer.stop(nats)
        end
      end
    end

    @connect_refusals [
      {"conflict", 409, "already_exists", 409},
      {"workflow_finished", 409, "already_exists", 409},
      {"generation_closed", 409, "aborted", 409},
      {"expired", 400, "failed_precondition", 410},
      {"inbox_full", 429, "resource_exhausted", 429}
    ]

    for {code, http_status, connect_code, engine_status} <- @connect_refusals do
      test "Connect recovers #{code} with the engine status" do
        message = "signal.send failed: #{unquote(code)}: detail"

        server =
          TestHTTPServer.start(fn _request ->
            {unquote(http_status), %{"code" => unquote(connect_code), "message" => message}}
          end)

        try do
          assert {:error, {unquote(engine_status), "signal.send", error_data}} =
                   Signals.send(http_client(server.port),
                     inbox: "inbox",
                     signal: "approval",
                     message_id: "m-1"
                   )

          assert error_data == %{"code" => unquote(code), "message" => message}

          refute Client.unrecognized_reply?({unquote(engine_status), "signal.send", error_data})
        after
          TestHTTPServer.stop(server)
        end
      end
    end

    test "Connect prefers typed signal details over the formatted message" do
      value =
        "Cghjb25mbGljdBIRZGlmZmVyZW50IHBheWxvYWQaMQoFaW5ib3gSCGFwcHJvdmFs" <>
          "GgNtLTEgByoIYWNjZXB0ZWQyBGhhc2g4pA1Ae1AAWAIgASgDMgZ0YXNrLWE"

      server =
        TestHTTPServer.start(fn _request ->
          {409,
           %{
             "code" => "already_exists",
             "message" => "formatted text that must not be needed",
             "details" => [
               %{
                 "type" => "durable_nats.v1.SignalErrorDetail",
                 "value" => value
               }
             ]
           }}
        end)

      try do
        assert {:error, {409, "signal.send", error_data}} =
                 Signals.send(http_client(server.port),
                   inbox: "inbox",
                   signal: "approval",
                   message_id: "m-1"
                 )

        assert error_data["code"] == "conflict"
        assert error_data["message"] == "different payload"
        assert error_data["receipt"]["messageId"] == "m-1"
        assert error_data["receipt"]["sequence"] == 7
        assert error_data["receipt"]["timeoutAt"] == 1700
        assert error_data["receipt"]["acceptedAt"] == 123
        assert error_data["retryable"] == true
        assert error_data["activeGeneration"] == 3
        assert error_data["taskId"] == "task-a"
      after
        TestHTTPServer.stop(server)
      end
    end

    test "Connect prefers structured signal debug data over the message" do
      server =
        TestHTTPServer.start(fn _request ->
          {429,
           %{
             "code" => "resource_exhausted",
             "message" => "formatted text that must not be needed",
             "details" => [
               %{
                 "type" => "type.googleapis.com/durable_nats.v1.SignalErrorDetail",
                 "debug" => %{
                   "code" => "inbox_full",
                   "message" => "full",
                   "retryable" => true,
                   "activeGeneration" => 2
                 }
               }
             ]
           }}
        end)

      try do
        assert {:error, {429, "signal.send", error_data}} =
                 Signals.send(http_client(server.port),
                   inbox: "inbox",
                   signal: "approval",
                   message_id: "m-1"
                 )

        assert error_data == %{
                 "code" => "inbox_full",
                 "message" => "full",
                 "retryable" => true,
                 "activeGeneration" => 2
               }
      after
        TestHTTPServer.stop(server)
      end
    end

    test "Connect rejects signal details with an unrelated status" do
      server =
        TestHTTPServer.start(fn _request ->
          {500,
           %{
             "code" => "internal",
             "message" => "internal failure",
             "details" => [
               %{
                 "type" => "durable_nats.v1.SignalErrorDetail",
                 "debug" => %{"code" => "conflict", "message" => "wrong status"}
               }
             ]
           }}
        end)

      try do
        assert {:error, {:unrecognized_reply, details}} =
                 Signals.send(http_client(server.port),
                   inbox: "inbox",
                   signal: "approval",
                   message_id: "m-1"
                 )

        assert details.status == 500
        assert details.reason == :signal_detail_status_mismatch
      after
        TestHTTPServer.stop(server)
      end
    end

    test "a missing receipt stays a status-only 404 on Connect" do
      server =
        TestHTTPServer.start(fn _request ->
          {404,
           %{
             "code" => "not_found",
             "message" => "signal.receipt failed: not found"
           }}
        end)

      try do
        assert {:error, {404, "signal.receipt", "signal.receipt failed: not found"}} =
                 Signals.receipt(http_client(server.port),
                   inbox: "inbox",
                   signal: "approval",
                   message_id: "missing"
                 )
      after
        TestHTTPServer.stop(server)
      end
    end

    test "Connect does not recover an engine code without the operation prefix" do
      server =
        TestHTTPServer.start(fn _request ->
          {400,
           %{
             "code" => "failed_precondition",
             "message" => "expired: deadline passed"
           }}
        end)

      try do
        assert {:error, {400, "signal.send", "expired: deadline passed"}} =
                 Signals.send(http_client(server.port),
                   inbox: "inbox",
                   signal: "approval",
                   message_id: "m-1"
                 )
      after
        TestHTTPServer.stop(server)
      end
    end

    test "Connect rejects an unknown code" do
      server =
        TestHTTPServer.start(fn _request ->
          {400, %{"code" => "future_code", "message" => "future"}}
        end)

      try do
        assert {:error, {:unrecognized_reply, %{reason: :unknown_connect_code}}} =
                 Signals.send(http_client(server.port),
                   inbox: "inbox",
                   signal: "approval",
                   message_id: "m-1"
                 )
      after
        TestHTTPServer.stop(server)
      end
    end

    test "Connect rejects a code and HTTP status mismatch" do
      server =
        TestHTTPServer.start(fn _request ->
          {422, %{"code" => "failed_precondition", "message" => "mismatch"}}
        end)

      try do
        assert {:error, {:unrecognized_reply, %{reason: :connect_status_mismatch}}} =
                 Signals.send(http_client(server.port),
                   inbox: "inbox",
                   signal: "approval",
                   message_id: "m-1"
                 )
      after
        TestHTTPServer.stop(server)
      end
    end

    test "a mapped 410 is a known engine status" do
      refute Client.unrecognized_reply?({410, "signal.send", %{"code" => "expired"}})
      refute Client.infrastructure_error?({410, "signal.send", %{"code" => "expired"}})
      assert Client.recognized_status?(410)
    end
  end

  describe "context helpers" do
    test "signal_bind refuses generation zero without sending" do
      {_parent, transport} = request_capture()
      {:ok, ctx} = Context.start_link("task-a", 7, [], %Client{transport: transport}, "")

      assert_raise FunctionClauseError, fn ->
        Context.signal_bind(ctx, "inbox", 0)
      end

      refute_received {:request, _, _}
    end

    test "signal_receive refuses an explicit generation zero without sending" do
      {_parent, transport} = request_capture()
      {:ok, ctx} = Context.start_link("task-a", 7, [], %Client{transport: transport}, "")

      assert {:error, {:invalid_signal_option, :generation}} =
               Context.signal_receive(ctx, "inbox", "approval", generation: 0)

      refute_received {:request, _, _}
    end

    test "signal_bind uses the current lease task id" do
      {parent, transport} = request_capture()

      transport =
        fn kind, data ->
          transport.(kind, data)
          {:ok, %{data: %{"inbox" => "inbox", "activeGeneration" => 2, "taskId" => "task-a"}}}
        end

      {:ok, ctx} = Context.start_link("task-a", 7, [], %Client{transport: transport}, "")

      assert {:ok, %{activeGeneration: 2, taskId: "task-a"}} =
               Context.signal_bind(ctx, "inbox", 2)

      assert_receive {:request, "signal.bind", data}
      assert data == %{"inbox" => "inbox", "generation" => 2, "taskId" => "task-a"}
      assert parent == self()
    end

    test "signal_receive uses the lease task id and acquisition version" do
      {parent, transport} = request_capture()

      transport =
        fn kind, data ->
          transport.(kind, data)

          {:ok, %{data: %{"message" => nil, "waiting" => false, "activeGeneration" => 1}}}
        end

      {:ok, ctx} = Context.start_link("task-a", 7, [], %Client{transport: transport}, "")

      assert {:ok, %{message: nil}} =
               Context.signal_receive(ctx, "inbox", "approval",
                 generation: 1,
                 cursor: 0
               )

      assert_receive {:request, "signal.receive", data}

      assert data == %{
               "inbox" => "inbox",
               "signal" => "approval",
               "wait" => false,
               "taskId" => "task-a",
               "version" => 7,
               "generation" => 1,
               "cursor" => 0
             }

      assert parent == self()
    end

    test "a waiting receive raises the already-suspended signal error" do
      transport =
        capture_reply(
          {:ok, %{data: %{"message" => nil, "waiting" => true, "activeGeneration" => 1}}}
        )

      {:ok, ctx} = Context.start_link("task-a", 7, [], %Client{transport: transport}, "")

      assert_raise SignalSuspendError, fn ->
        Context.signal_receive(ctx, "inbox", "approval", wait: true)
      end
    end

    test "read-only replay stops at signal calls without sending them" do
      {:ok, local} = Local.start_link(now_ms: 1_000)
      on_exit(fn -> Local.stop(local) end)
      client = Local.client(local)

      {:ok, _root} =
        Client.start_workflow(client, "signal-replay", "wf", param: DurableNats.Codec.encode([]))

      parent = self()

      bind_workflow = fn ctx, _args -> Context.signal_bind(ctx, "inbox", 1) end

      assert {:ok, bind_report} =
               Replay.replay(client, %{"wf" => bind_workflow}, "signal-replay",
                 spy: fn kind, _data -> send(parent, {:spy, kind}) end
               )

      assert {:new_effect, %{kind: :signal_bind}} = bind_report.outcome

      receive_workflow = fn ctx, _args ->
        Context.signal_receive(ctx, "inbox", "approval", wait: true)
      end

      assert {:ok, receive_report} =
               Replay.replay(client, %{"wf" => receive_workflow}, "signal-replay")

      assert {:new_effect, %{kind: :signal_receive}} = receive_report.outcome

      spied = collect_spy([])
      refute "signal.bind" in spied
      refute "signal.receive" in spied
    end
  end

  describe "generation validation" do
    test "bind/2 and bind/5 reject generation zero before transport" do
      {_parent, transport} = request_capture()
      client = %Client{transport: transport}

      assert {:error, {:invalid_signal_option, :generation}} =
               Signals.bind(client, inbox: "inbox", generation: 0, task_id: "task-a")

      assert {:error, {:invalid_signal_option, :generation}} =
               Signals.bind(client, "inbox", 0, "task-a")

      refute_received {:request, _, _}
    end

    test "receive rejects an explicit generation zero before transport" do
      {_parent, transport} = request_capture()
      client = %Client{transport: transport}

      assert {:error, {:invalid_signal_option, :generation}} =
               Signals.receive(client,
                 inbox: "inbox",
                 signal: "approval",
                 generation: 0
               )

      refute_received {:request, _, _}
    end
  end

  describe "local backend" do
    test "signal operations return the typed unsupported error" do
      {:ok, local} = Local.start_link()
      on_exit(fn -> Local.stop(local) end)
      client = Local.client(local)

      assert {:error,
              %Local.UnsupportedOperationError{
                operation: "signal.send",
                capability: :signal_inbox
              }} =
               Signals.send(client,
                 inbox: "inbox",
                 signal: "approval",
                 message_id: "m-1"
               )

      assert Local.operation_capability("signal.send") == :signal_inbox
      refute Local.capability?("signal.send")
      refute Local.capability?(:signal_inbox)
      refute Local.capability?("signal.inbox.v1")
    end
  end

  describe "worker suspension" do
    test "a waiting receive does not send task.suspend again" do
      parent = self()

      transport =
        fn kind, _data ->
          send(parent, {:request, kind})

          case kind do
            "promise.get" ->
              {:error, {404, kind, "not found"}}

            "signal.receive" ->
              {:ok,
               %{
                 data: %{
                   "message" => nil,
                   "waiting" => true,
                   "replay" => false,
                   "activeGeneration" => 1
                 }
               }}

            _ ->
              {:ok, %{data: %{}}}
          end
        end

      handler = fn ctx, _args ->
        Context.signal_receive(ctx, "inbox", "approval", wait: true)
      end

      state = %{
        client: %Client{group: "g", origin: "g", transport: transport},
        functions: %{"wf" => handler},
        worker_address: "nats://workers.g",
        attempts: Attempts.new()
      }

      promise = %{id: "wf", tags: %{"workflow:fn" => "wf"}, param: %{}}

      assert :ok = Worker.run_function("wf", 1, promise, [], state)
      assert_receive {:request, "signal.receive"}
      refute_receive {:request, "task.suspend"}
    end
  end

  defp collect_spy(acc) do
    receive do
      {:spy, kind} -> collect_spy([kind | acc])
    after
      0 -> Enum.reverse(acc)
    end
  end
end
