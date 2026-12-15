defmodule DurableNats.EngineDiscoveryTest do
  use ExUnit.Case, async: true

  alias DurableNats.{
    Client,
    ConnectTransport,
    EngineIncompatibleError,
    EngineInfo,
    EngineUnavailableError,
    Worker
  }

  @capability EngineInfo.capability()
  @receive_timeout 5_000

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(owner), do: GenServer.start_link(__MODULE__, owner)

    @impl true
    def init(owner), do: {:ok, %{owner: owner, subscriptions: 0}}

    @impl true
    def handle_call({:subscribe, subject, group}, _from, state) do
      send(state.owner, {:subscribe, subject, group})
      {:reply, {:ok, make_ref()}, %{state | subscriptions: state.subscriptions + 1}}
    end

    def handle_call({:unsubscribe, _subscription_id}, _from, state) do
      {:reply, :ok, state}
    end

    def handle_call(:subscriptions, _from, state) do
      {:reply, state.subscriptions, state}
    end
  end

  defmodule FakeNatsTransport do
    @moduledoc false
    use GenServer

    def start_link(owner, response), do: GenServer.start_link(__MODULE__, {owner, response})

    @impl true
    def init({owner, response}), do: {:ok, %{owner: owner, response: response}}

    @impl true
    def handle_call({:subscribe, _subject, _group}, _from, state) do
      {:reply, {:ok, make_ref()}, state}
    end

    def handle_call({:publish, subject, payload, opts}, {caller, _tag}, state) do
      send(state.owner, {:published, subject, payload, opts})

      inbox =
        Enum.find_value(opts[:headers] || [], fn
          {"Workflow-Reply-To", value} -> value
          _ -> nil
        end)

      send(caller, {:msg, %{topic: inbox, body: Jason.encode!(state.response)}})
      {:reply, :ok, state}
    end

    def handle_call({:unsubscribe, _subscription_id}, _from, state) do
      {:reply, :ok, state}
    end

    def handle_call(:max_payload, _from, state),
      do: {:reply, {:ok, 1_048_576}, state}
  end

  defp info(capabilities \\ [@capability], instance_id \\ "engine-test-instance") do
    %{
      "protocolVersion" => "2026-04-01",
      "engineVersion" => "0.1.0",
      "instanceId" => instance_id,
      "capabilities" => capabilities,
      "scope" => EngineInfo.scope()
    }
  end

  defp client(transport, nats \\ nil) do
    %Client{
      group: "discovery",
      origin: "discovery",
      request_timeout_ms: @receive_timeout,
      transport: transport,
      lazy_nats: nats
    }
  end

  defp start_fake_nats do
    {:ok, nats} = FakeNats.start_link(self())
    nats
  end

  defp subscriptions(nats), do: GenServer.call(nats, :subscriptions)

  describe "Client.engine_info/2" do
    test "returns the responding instance contract through the public client entry point" do
      parent = self()

      transport = fn kind, data ->
        send(parent, {:request, kind, data})
        {:ok, %{data: info()}}
      end

      assert {:ok, %EngineInfo{} = engine_info} =
               Client.engine_info(client(transport))

      assert engine_info.protocol_version == "2026-04-01"
      assert engine_info.engine_version == "0.1.0"
      assert engine_info.instance_id == "engine-test-instance"
      assert engine_info.capabilities == MapSet.new([@capability])
      assert engine_info.scope == EngineInfo.scope()
      assert_receive {:request, "engine.info", %{}}, @receive_timeout
    end

    test "discovery stays scoped to each answering instance" do
      transport_a = fn _kind, _data -> {:ok, %{data: info([@capability], "engine-a")}} end
      transport_b = fn _kind, _data -> {:ok, %{data: info([@capability], "engine-b")}} end

      assert {:ok, %EngineInfo{instance_id: "engine-a", scope: "responding_instance"}} =
               Client.engine_info(client(transport_a))

      assert {:ok, %EngineInfo{instance_id: "engine-b", scope: "responding_instance"}} =
               Client.engine_info(client(transport_b))
    end

    test "uses the Connect EngineService endpoint" do
      assert ConnectTransport.endpoint("engine.info") == {"EngineService", "Info"}

      assert ConnectTransport.build_http_body("engine.info", "discovery", %{}) ==
               %{"origin" => "discovery"}
    end

    test "reads the same instance contract over the NATS request transport" do
      response = %{
        kind: "engine.info",
        head: %{corrId: "c1", status: 200, version: "2026-04-01"},
        data: info()
      }

      {:ok, nats} = FakeNatsTransport.start_link(self(), response)
      engine_client = %{client(nil) | lazy_nats: nats}

      assert {:ok, %EngineInfo{instance_id: "engine-test-instance"}} =
               Client.engine_info(engine_client, transport: :nats)

      assert_receive {:published, subject, payload, opts}, @receive_timeout
      assert subject == Client.publish_subject("discovery")
      assert subject == "workflow.requests.ZGlzY292ZXJ5"

      assert %{
               "kind" => "engine.info",
               "head" => %{
                 "corrId" => corr_id,
                 "version" => "2026-04-01",
                 "workflow:origin" => "discovery"
               },
               "data" => %{}
             } = Jason.decode!(payload)

      assert is_binary(corr_id)
      assert [{"Workflow-Reply-To", "_INBOX.durable." <> _}] = opts[:headers]
    end

    test "keeps the real HTTP 501 unimplemented status for an old engine" do
      response = ConnectTransport.reconstruct_response("engine.info", "c1", 501, %{})
      assert response.head.status == 501

      transport = fn _kind, _data ->
        {:error, {response.head.status, "engine.info", response.data}}
      end

      assert {:error, %EngineIncompatibleError{status: 501} = error} =
               Client.engine_info(client(transport))

      assert Exception.message(error) =~ "does not support engine.info"
    end

    test "maps the legacy NATS bad-request response to incompatibility" do
      transport = fn _kind, _data -> {:error, {400, "engine.info", "bad request"}} end

      assert {:error, %EngineIncompatibleError{status: 400}} =
               Client.engine_info(client(transport))
    end

    test "preserves access denial from the transport" do
      for status <- [401, 403] do
        transport = fn _kind, _data -> {:error, {status, "engine.info", "access denied"}} end

        assert {:error, {^status, "engine.info", "access denied"}} =
                 Client.engine_info(client(transport))
      end
    end

    test "classifies rate limiting and server unavailability as recoverable" do
      for status <- [408, 429, 503] do
        transport = fn _kind, _data -> {:error, {status, "engine.info", "retry later"}} end

        assert {:error, %EngineUnavailableError{status: ^status}} =
                 Client.engine_info(client(transport))
      end
    end

    test "a timeout can recover on the next discovery call" do
      {:ok, attempts} = Agent.start_link(fn -> 0 end)

      transport = fn _kind, _data ->
        attempt = Agent.get_and_update(attempts, fn count -> {count, count + 1} end)

        if attempt == 0 do
          {:error, {:request_timeout, 10, "engine.info"}}
        else
          {:ok, %{data: info()}}
        end
      end

      engine_client = client(transport)

      assert {:error, %EngineUnavailableError{reason: {:request_timeout, 10, "engine.info"}}} =
               Client.engine_info(engine_client)

      assert {:ok, %EngineInfo{instance_id: "engine-test-instance"}} =
               Client.engine_info(engine_client)
    end

    test "invalid discovery data is incompatible" do
      transport = fn _kind, _data -> {:ok, %{data: %{"capabilities" => ["engine.info.v1"]}}} end

      assert {:error, %EngineIncompatibleError{}} = Client.engine_info(client(transport))
    end

    test "actual Connect HTTP status is retained when the error body has no Connect code" do
      {port, server, listener} = serve_once(501, "{}")

      on_exit(fn ->
        if Process.alive?(server), do: Process.exit(server, :kill)
        :gen_tcp.close(listener)
      end)

      http_client = %Client{
        http_url: "http://127.0.0.1:#{port}",
        origin: "discovery",
        request_timeout_ms: @receive_timeout
      }

      assert {:error, %EngineIncompatibleError{status: 501}} =
               Client.engine_info(http_client)
    end

    test "actual Connect access denial remains a transport error" do
      body = ~s({"code":"permission_denied","message":"access denied"})
      {port, server, listener} = serve_once(403, body)

      on_exit(fn ->
        if Process.alive?(server), do: Process.exit(server, :kill)
        :gen_tcp.close(listener)
      end)

      http_client = %Client{
        http_url: "http://127.0.0.1:#{port}",
        origin: "discovery",
        request_timeout_ms: @receive_timeout
      }

      assert {:error, {403, "engine.info", "access denied"}} =
               Client.engine_info(http_client)
    end
  end

  describe "Worker admission" do
    test "default workers do not probe and subscribe normally" do
      nats = start_fake_nats()
      parent = self()

      transport = fn kind, _data ->
        send(parent, {:unexpected_request, kind})
        {:error, :unexpected}
      end

      assert {:ok, worker} = Worker.start_link(client(transport, nats), %{})
      assert Worker.engine_info(worker) == nil
      assert subscriptions(nats) == 1
      assert_receive {:subscribe, "workers.discovery", "workflow-consumers"}, @receive_timeout
      refute_received {:unexpected_request, _}
      assert :ok = Worker.stop(worker)
    end

    test "required and optional capabilities are checked before subscription" do
      nats = start_fake_nats()
      parent = self()

      transport = fn "engine.info", %{} ->
        send(parent, :engine_info_requested)
        {:ok, %{data: info([@capability])}}
      end

      assert {:ok, worker} =
               Worker.start_link(client(transport, nats), %{},
                 required_capabilities: [@capability],
                 optional_capabilities: ["engine.recovery.v1"]
               )

      assert_receive :engine_info_requested, @receive_timeout
      assert_receive {:subscribe, "workers.discovery", "workflow-consumers"}, @receive_timeout
      assert %EngineInfo{instance_id: "engine-test-instance"} = Worker.engine_info(worker)
      assert :ok = Worker.stop(worker)
    end

    test "a missing required capability fails before subscription or user code" do
      nats = start_fake_nats()
      parent = self()

      transport = fn "engine.info", %{} -> {:ok, %{data: info([])}} end

      user_code = fn _ctx, _args ->
        send(parent, :user_code_ran)
        :unreachable
      end

      assert {:error, %EngineIncompatibleError{} = error} =
               Worker.start_link(client(transport, nats), %{"user_code" => user_code},
                 required_capabilities: ["engine.recovery.v1"]
               )

      assert error.missing_capabilities == MapSet.new(["engine.recovery.v1"])
      assert %EngineInfo{} = error.engine_info
      assert subscriptions(nats) == 0
      refute_received {:subscribe, _, _}
      refute_received :user_code_ran
    end

    test "an old engine fails required admission before subscription" do
      for status <- [400, 501] do
        nats = start_fake_nats()
        transport = fn _kind, _data -> {:error, {status, "engine.info", "not supported"}} end

        assert {:error, %EngineIncompatibleError{status: ^status}} =
                 Worker.start_link(client(transport, nats), %{},
                   required_capabilities: [@capability]
                 )

        assert subscriptions(nats) == 0
      end
    end

    test "access denial is not converted into a discovery error" do
      nats = start_fake_nats()
      transport = fn _kind, _data -> {:error, {403, "engine.info", "access denied"}} end

      assert {:error, {403, "engine.info", "access denied"}} =
               Worker.start_link(client(transport, nats), %{},
                 required_capabilities: [@capability]
               )

      assert subscriptions(nats) == 0
    end

    test "required admission can recover after rate limiting and a timeout" do
      nats = start_fake_nats()
      {:ok, attempts} = Agent.start_link(fn -> 0 end)

      transport = fn _kind, _data ->
        attempt = Agent.get_and_update(attempts, fn count -> {count, count + 1} end)

        case attempt do
          0 -> {:error, {429, "engine.info", "rate limited"}}
          1 -> {:error, {:request_timeout, 10, "engine.info"}}
          _ -> {:ok, %{data: info()}}
        end
      end

      admission_client = client(transport, nats)

      assert {:error, %EngineUnavailableError{status: 429}} =
               Worker.start_link(admission_client, %{}, required_capabilities: [@capability])

      assert subscriptions(nats) == 0

      assert {:error, %EngineUnavailableError{reason: {:request_timeout, 10, "engine.info"}}} =
               Worker.start_link(admission_client, %{}, required_capabilities: [@capability])

      assert subscriptions(nats) == 0

      assert {:ok, worker} =
               Worker.start_link(admission_client, %{}, required_capabilities: [@capability])

      assert subscriptions(nats) == 1
      assert :ok = Worker.stop(worker)
    end

    test "a missing optional capability does not block the worker" do
      nats = start_fake_nats()
      transport = fn "engine.info", %{} -> {:ok, %{data: info([])}} end

      assert {:ok, worker} =
               Worker.start_link(client(transport, nats), %{},
                 optional_capabilities: [@capability]
               )

      assert %EngineInfo{} = Worker.engine_info(worker)
      assert subscriptions(nats) == 1
      assert :ok = Worker.stop(worker)
    end

    test "optional-only discovery can proceed when discovery is unavailable or absent" do
      for reason <- [
            {:request_timeout, 10, "engine.info"},
            {501, "engine.info", "not implemented"}
          ] do
        nats = start_fake_nats()
        transport = fn _kind, _data -> {:error, reason} end

        assert {:ok, worker} =
                 Worker.start_link(client(transport, nats), %{},
                   optional_capabilities: [@capability]
                 )

        assert Worker.engine_info(worker) == nil
        assert subscriptions(nats) == 1
        assert :ok = Worker.stop(worker)
      end
    end

    test "optional-only access denial still preserves the transport error" do
      nats = start_fake_nats()
      transport = fn _kind, _data -> {:error, {403, "engine.info", "access denied"}} end

      assert {:error, {403, "engine.info", "access denied"}} =
               Worker.start_link(client(transport, nats), %{},
                 optional_capabilities: [@capability]
               )

      assert subscriptions(nats) == 0
    end
  end

  defp serve_once(status, body) do
    {:ok, listener} = :gen_tcp.listen(0, [:binary, active: false, reuseaddr: true])
    {:ok, {_address, port}} = :inet.sockname(listener)

    server =
      spawn(fn ->
        case :gen_tcp.accept(listener) do
          {:ok, socket} ->
            {:ok, _request} = :gen_tcp.recv(socket, 0)

            response = [
              "HTTP/1.1 #{status} Test\r\n",
              "content-type: application/json\r\n",
              "content-length: #{byte_size(body)}\r\n",
              "connection: close\r\n\r\n",
              body
            ]

            :gen_tcp.send(socket, response)
            :gen_tcp.close(socket)

          {:error, :closed} ->
            :ok
        end
      end)

    {port, server, listener}
  end
end
