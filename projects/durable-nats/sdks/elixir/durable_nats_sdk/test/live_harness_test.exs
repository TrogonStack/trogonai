defmodule DurableNats.LiveHarnessTest do
  use ExUnit.Case, async: false

  alias DurableNats.LiveHarness
  alias DurableNats.LiveHarness.Broker
  alias DurableNats.LiveHarness.IsolationError
  alias DurableNats.LiveHarness.PrerequisiteError
  alias DurableNats.LiveHarness.Record
  alias DurableNats.LiveHarness.Runtime
  alias DurableNats.LiveHarness.Watchdog

  @moduletag :tmp_dir

  defp runtime(env, opts) do
    struct!(
      Runtime,
      Keyword.merge(
        [get_env: fn name -> Map.get(env, name) end],
        opts
      )
    )
  end

  defp quiet_docker do
    fn
      "docker", ["info" | _], _opts -> {"1", 0}
      "docker", ["inspect" | _], _opts -> {"", 1}
      "docker", ["volume", "inspect" | _], _opts -> {"", 1}
      "docker", _args, _opts -> {"", 0}
      _exe, _args, _opts -> {"", 0}
    end
  end

  test "run ids are unique and names carry the run id", %{tmp_dir: tmp} do
    runtime = runtime(%{}, temp_dir: fn -> tmp end)
    ids = for _ <- 1..1_000, do: LiveHarness.new_run_id(runtime)

    assert length(Enum.uniq(ids)) == 1_000

    Enum.each(ids, fn id ->
      assert id =~ ~r/^[0-9a-f]+-[0-9]+-[0-9a-f]{8}$/
      assert Record.container_name(id) == "durable-elixir-live-#{id}"
      assert Record.volume_name(id) == "durable-elixir-live-data-#{id}"
    end)
  end

  test "e2e environment variable does not enable live tests" do
    runtime = runtime(%{"DURABLE_NATS_E2E" => "1"}, [])

    assert LiveHarness.live_selected?() ==
             :e2e in Keyword.get(ExUnit.configuration(), :include, [])

    assert LiveHarness.startup_skip_reason(runtime: runtime, selected: false) == nil
  end

  test "startup skip reason follows required mode and profile" do
    reason = "engine binary missing or not executable: DURABLE_NATS_E2E_BINARY"
    runtime = runtime(%{"DURABLE_NATS_E2E_BINARY" => "/nonexistent"}, [])

    assert LiveHarness.startup_skip_reason(runtime: runtime, selected: true, print: false) ==
             reason

    required =
      runtime(
        %{
          "DURABLE_NATS_E2E_BINARY" => "/nonexistent",
          "DURABLE_NATS_LIVE_REQUIRED" => "1"
        },
        []
      )

    assert LiveHarness.startup_skip_reason(runtime: required, selected: true) == nil

    broker_only =
      runtime(
        %{"DURABLE_NATS_E2E_BINARY" => "/nonexistent"},
        cmd: quiet_docker()
      )

    assert LiveHarness.preflight(broker_only, :broker_only) == :ok
    assert LiveHarness.preflight(broker_only, :full) == {:error, reason}

    no_docker =
      runtime(
        %{"DURABLE_NATS_E2E_BINARY" => "/bin/echo"},
        cmd: fn _exe, _args, _opts -> {"", 1} end
      )

    assert LiveHarness.preflight(no_docker) ==
             {:error, "container runtime unavailable: docker CLI or daemon not reachable"}
  end

  test "required mode uses the same reason for skip and fail", %{tmp_dir: tmp} do
    reason = "engine binary missing or not executable: DURABLE_NATS_E2E_BINARY"
    env = %{"DURABLE_NATS_E2E_BINARY" => "/nonexistent/durable-nats"}

    skipped_runtime =
      runtime(Map.put(env, "DURABLE_NATS_LIVE_RECORD", Path.join(tmp, "skip.json")),
        cmd: quiet_docker()
      )

    assert {:skip, ^reason} = LiveHarness.start(runtime: skipped_runtime)

    required_runtime =
      runtime(
        env
        |> Map.put("DURABLE_NATS_LIVE_RECORD", Path.join(tmp, "required.json"))
        |> Map.put("DURABLE_NATS_LIVE_REQUIRED", "1"),
        cmd: quiet_docker()
      )

    assert_raise PrerequisiteError, reason, fn ->
      LiveHarness.start(runtime: required_runtime)
    end
  end

  test "a configured record is kept after successful cleanup", %{tmp_dir: tmp} do
    record_path = Path.join(tmp, "configured/run.json")

    runtime =
      runtime(
        %{
          "DURABLE_NATS_E2E_BINARY" => "/bin/echo",
          "DURABLE_NATS_LIVE_RECORD" => record_path
        },
        cmd: quiet_docker()
      )

    {:ok, pid} =
      GenServer.start(LiveHarness, runtime: runtime, mode: :full, run_id: "configured")

    engine = %LiveHarness.Engine{harness: pid}
    assert :ok = LiveHarness.close(engine)
    assert :ok = LiveHarness.close(engine)

    assert %{"cleanup_complete" => true, "cleanup_attempts" => 1} =
             Record.read(record_path)

    assert File.exists?(record_path)
    GenServer.stop(pid)
  end

  test "engine start recovers when its port is taken by another listener", %{tmp_dir: tmp} do
    record_path = Path.join(tmp, "stolen/run.json")
    {:ok, attempts} = Agent.start_link(fn -> [] end)

    open_port = fn _exe, args, _opts ->
      address = args |> Enum.drop_while(&(&1 != "--http-addr")) |> Enum.at(1)
      first? = Agent.get_and_update(attempts, fn seen -> {seen == [], [address | seen]} end)

      script =
        if first? do
          # Another process holds the port, so the engine exits on its failed bind.
          [_host, port] = String.split(address, ":")

          {:ok, _thief} =
            :gen_tcp.listen(String.to_integer(port), [:binary, {:ip, {127, 0, 0, 1}}])

          "echo address already in use; exit 1"
        else
          "echo 'Server started. NATS transport + Connect-RPC HTTP on x.'; exec sleep 30"
        end

      Port.open({:spawn_executable, "/bin/sh"}, [
        {:args, ["-c", script]},
        :binary,
        :exit_status,
        :stderr_to_stdout
      ])
    end

    runtime =
      runtime(
        %{
          "DURABLE_NATS_E2E_BINARY" => "/bin/echo",
          "DURABLE_NATS_LIVE_RECORD" => record_path
        },
        cmd: quiet_docker(),
        open_port: open_port
      )

    {:ok, pid} =
      GenServer.start(LiveHarness, runtime: runtime, mode: :broker_only, run_id: "stolen")

    engine = %LiveHarness.Engine{harness: pid}
    assert :ok = LiveHarness.start_engine(engine)

    assert [second, first] = Agent.get(attempts, & &1)
    assert first != second
    assert %{"http_addr" => ^second, "engine_pid" => engine_pid} = Record.read(record_path)

    System.cmd("kill", [Integer.to_string(engine_pid)])
    GenServer.stop(pid)
  end

  test "record identity is written before each docker create", %{tmp_dir: tmp} do
    record_path = Path.join(tmp, "order/run.json")
    {:ok, events} = Agent.start_link(fn -> [] end)
    clock = :atomics.new(1, [])

    cmd =
      fn
        "docker", ["info" | _], _opts ->
          {"1", 0}

        "docker", ["volume", "create" | _], _opts ->
          Agent.update(events, &[{:volume_record, Record.read(record_path)} | &1])
          {"volume-id", 0}

        "docker", ["run" | _], _opts ->
          Agent.update(events, &[{:container_record, Record.read(record_path)} | &1])
          {"container-id", 0}

        "docker", ["inspect" | _], _opts ->
          {"", 1}

        "docker", ["volume", "inspect" | _], _opts ->
          {"", 1}

        _exe, _args, _opts ->
          {"", 0}
      end

    runtime =
      runtime(
        %{
          "DURABLE_NATS_E2E_BINARY" => "/bin/echo",
          "DURABLE_NATS_LIVE_RECORD" => record_path
        },
        cmd: cmd,
        monotonic_ms: fn -> :atomics.add_get(clock, 1, 100_000) end,
        sleep_ms: fn _ -> :ok end
      )

    assert {:skip, _reason} = LiveHarness.start(runtime: runtime)

    events = Agent.get(events, &Enum.reverse/1)
    volume_index = Enum.find_index(events, &match?({:volume_record, _}, &1))
    container_index = Enum.find_index(events, &match?({:container_record, _}, &1))

    assert is_integer(volume_index)
    assert is_integer(container_index)
    assert volume_index < container_index

    {:volume_record, volume_record} = Enum.at(events, volume_index)
    {:container_record, container_record} = Enum.at(events, container_index)

    assert volume_record["volume_name"] == Record.volume_name(volume_record["run_id"])
    assert volume_record["volume_created"] == false

    assert container_record["container_name"] ==
             Record.container_name(container_record["run_id"])

    assert container_record["container_id"] == nil
    assert is_integer(container_record["broker_port"])
    assert %{"cleanup_complete" => true} = Record.read(record_path)
  end

  test "container ownership requires both name and label", %{tmp_dir: tmp} do
    record = %{"container_name" => "owned", "run_id" => "run-1", "volume_name" => nil}

    for {name, label, removed?} <- [
          {"owned", "run-1", true},
          {"other", "run-1", false},
          {"owned", "run-2", false}
        ] do
      {:ok, calls} = Agent.start_link(fn -> [] end)

      cmd =
        fn
          "docker", ["inspect", "--format", _format, "owned"], _opts ->
            {"abc\t/#{name}\t#{label}\n", 0}

          "docker", ["rm", "-f", "abc"], _opts ->
            Agent.update(calls, &["rm" | &1])
            {"", 0}

          _exe, _args, _opts ->
            {"", 0}
        end

      runtime = runtime(%{"DURABLE_NATS_LIVE_RECORD" => Path.join(tmp, "x.json")}, cmd: cmd)
      assert :ok = LiveHarness.remove_owned_container(record, runtime)
      assert "rm" in Agent.get(calls, & &1) == removed?
    end
  end

  test "volume ownership requires both name and label", %{tmp_dir: tmp} do
    for label <- ["run-1", "run-2"] do
      {:ok, calls} = Agent.start_link(fn -> [] end)
      name = "volume"

      cmd =
        fn
          "docker", ["volume", "inspect", "--format", _format, ^name], _opts ->
            {"#{name}\t#{label}\n", 0}

          "docker", ["volume", "rm", ^name], _opts ->
            Agent.update(calls, &["rm" | &1])
            {"", 0}

          _exe, _args, _opts ->
            {"", 0}
        end

      record = %{"volume_name" => name, "run_id" => "run-1"}
      runtime = runtime(%{"DURABLE_NATS_LIVE_RECORD" => Path.join(tmp, "x.json")}, cmd: cmd)
      assert :ok = LiveHarness.remove_owned_volume(record, runtime)
      assert "rm" in Agent.get(calls, & &1) == (label == "run-1")
    end
  end

  test "process ownership needs binary and connect-serve marker" do
    address = "127.0.0.1:45678"
    binary = "/opt/durable-nats"

    for {command, expected} <- [
          {"/opt/durable-nats connect-serve --http-addr 127.0.0.1:45678", true},
          {"/opt/durable-nats", false},
          {"/opt/durable-nats --http-addr 127.0.0.1:45678", false},
          {"/opt/durable-nats connect-serve", false},
          {"other connect-serve --http-addr 127.0.0.1:45678", false}
        ] do
      runtime = runtime(%{}, process_command: fn _pid -> command end)
      assert LiveHarness.process_matches?(123, binary, address, runtime) == expected
    end
  end

  test "engine termination sends TERM then escalates to KILL" do
    {:ok, state} = Agent.start_link(fn -> %{alive: true, signals: []} end)
    clock = :atomics.new(1, [])

    cmd =
      fn
        "kill", [signal, "--", "-123"], _opts ->
          Agent.update(state, fn current ->
            alive = if signal == "-KILL", do: false, else: current.alive
            %{current | alive: alive, signals: current.signals ++ [signal]}
          end)

          {"", 0}

        _exe, _args, _opts ->
          {"", 0}
      end

    runtime =
      runtime(%{},
        cmd: cmd,
        process_command: fn _pid ->
          "/opt/durable-nats connect-serve --http-addr 127.0.0.1:9999"
        end,
        pid_alive?: fn _pid -> Agent.get(state, & &1.alive) end,
        monotonic_ms: fn -> :atomics.add_get(clock, 1, 10_000) end,
        sleep_ms: fn _ -> :ok end
      )

    record = %{
      "engine_pid" => 123,
      "engine_pgid" => 123,
      "engine_binary" => "/opt/durable-nats",
      "http_addr" => "127.0.0.1:9999",
      "profile" => "existing"
    }

    assert {:error, _reason} = LiveHarness.cleanup_from_record(record, runtime)
    assert Agent.get(state, & &1.signals) == ["-TERM", "-KILL"]
  end

  test "engine termination does not signal a foreign process" do
    {:ok, state} = Agent.start_link(fn -> %{alive: true, signals: []} end)

    runtime =
      runtime(%{},
        cmd: fn
          "kill", [signal, "--", "-123"], _opts ->
            Agent.update(state, &%{&1 | signals: &1.signals ++ [signal]})
            {"", 0}

          _exe, _args, _opts ->
            {"", 0}
        end,
        process_command: fn _pid -> "sleep 60" end,
        pid_alive?: fn _pid -> Agent.get(state, & &1.alive) end
      )

    record = %{
      "engine_pid" => 123,
      "engine_pgid" => 123,
      "engine_binary" => "/opt/durable-nats",
      "http_addr" => "127.0.0.1:9999",
      "profile" => "existing"
    }

    assert {:error, _reason} = LiveHarness.cleanup_from_record(record, runtime)
    assert Agent.get(state, & &1.signals) == []
  end

  test "engine termination stops after TERM when the process exits" do
    {:ok, state} = Agent.start_link(fn -> %{alive: true, signals: []} end)
    clock = :atomics.new(1, [])

    runtime =
      runtime(%{},
        cmd: fn
          "kill", [signal, "--", "-123"], _opts ->
            Agent.update(state, fn current ->
              %{current | alive: false, signals: current.signals ++ [signal]}
            end)

            {"", 0}

          _exe, _args, _opts ->
            {"", 0}
        end,
        process_command: fn _pid ->
          "/opt/durable-nats connect-serve --http-addr 127.0.0.1:9999"
        end,
        pid_alive?: fn _pid -> Agent.get(state, & &1.alive) end,
        monotonic_ms: fn -> :atomics.add_get(clock, 1, 10_000) end,
        sleep_ms: fn _ -> :ok end
      )

    record = %{
      "engine_pid" => 123,
      "engine_pgid" => 123,
      "engine_binary" => "/opt/durable-nats",
      "http_addr" => "127.0.0.1:9999",
      "profile" => "existing"
    }

    assert {:error, _reason} = LiveHarness.cleanup_from_record(record, runtime)
    assert Agent.get(state, & &1.signals) == ["-TERM"]
  end

  test "engine termination fails when the process will not die" do
    {:ok, state} = Agent.start_link(fn -> [] end)
    clock = :atomics.new(1, [])

    runtime =
      runtime(%{},
        cmd: fn
          "kill", [signal, "--", "-123"], _opts ->
            Agent.update(state, &[signal | &1])
            {"", 0}

          _exe, _args, _opts ->
            {"", 0}
        end,
        process_command: fn _pid ->
          "/opt/durable-nats connect-serve --http-addr 127.0.0.1:9999"
        end,
        pid_alive?: fn _pid -> true end,
        monotonic_ms: fn -> :atomics.add_get(clock, 1, 10_000) end,
        sleep_ms: fn _ -> :ok end
      )

    record = %{
      "engine_pid" => 123,
      "engine_pgid" => 123,
      "engine_binary" => "/opt/durable-nats",
      "http_addr" => "127.0.0.1:9999",
      "profile" => "existing"
    }

    assert {:error, "engine process did not stop"} =
             LiveHarness.cleanup_from_record(record, runtime)

    assert Enum.reverse(Agent.get(state, & &1)) == ["-TERM", "-KILL"]
  end

  test "cleanup refuses a record without a broker snapshot or profile" do
    runtime = runtime(%{}, [])

    assert {:error, "run record has no broker snapshot"} =
             LiveHarness.cleanup_from_record(%{"profile" => "existing"}, runtime)

    assert {:error, "unknown run profile"} =
             LiveHarness.cleanup_from_record(%{"profile" => "other"}, runtime)
  end

  test "cleanup fails when an owned volume cannot be removed" do
    runtime =
      runtime(%{},
        cmd: fn
          "docker", ["volume", "inspect", "--format", _format, "volume"], _opts ->
            {"volume\trun-1\n", 0}

          "docker", ["volume", "rm", "volume"], _opts ->
            {"boom", 1}

          _exe, _args, _opts ->
            {"", 1}
        end,
        pid_alive?: fn _pid -> false end
      )

    record = %{
      "profile" => "disposable",
      "run_id" => "run-1",
      "volume_name" => "volume",
      "engine_pid" => nil
    }

    assert {:error, "broker volume failed to remove"} =
             LiveHarness.cleanup_from_record(record, runtime)
  end

  test "credentials are read by path and never rendered" do
    path =
      Path.join(System.tmp_dir!(), "durable-creds-#{System.unique_integer([:positive])}.json")

    File.write!(path, Jason.encode!(%{"user" => "run", "password" => "secret-value"}))

    try do
      {credentials, "file"} = Broker.load_credentials("nats://127.0.0.1:4222", path)
      assert credentials.user == "run"
      refute inspect(credentials) =~ "secret-value"

      assert Broker.redact_url("nats://run:secret-value@127.0.0.1:4222") ==
               "nats://127.0.0.1:4222"

      {url_credentials, "url"} =
        Broker.load_credentials("nats://run:secret-value@127.0.0.1:4222", nil)

      assert url_credentials.user == "run"
      assert url_credentials.password == "secret-value"
      refute inspect(url_credentials) =~ "secret-value"
    after
      File.rm(path)
    end
  end

  test "token credentials and invalid credential files are handled" do
    token_path =
      Path.join(System.tmp_dir!(), "durable-token-#{System.unique_integer([:positive])}.json")

    File.write!(token_path, Jason.encode!(%{"token" => "secret-token"}))

    try do
      {credentials, "file"} = Broker.load_credentials("nats://127.0.0.1:4222", token_path)
      assert credentials.token == "secret-token"
      refute inspect(credentials) =~ "secret-token"
    after
      File.write!(token_path, "{")

      assert_raise PrerequisiteError,
                   "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS",
                   fn ->
                     Broker.load_credentials("nats://127.0.0.1:4222", token_path)
                   end

      File.rm(token_path)
    end

    assert_raise PrerequisiteError,
                 "credentials file unreadable: DURABLE_NATS_LIVE_NATS_CREDS",
                 fn ->
                   Broker.load_credentials("nats://127.0.0.1:4222", token_path)
                 end
  end

  test "engine resource detection covers fixed streams subjects and consumers" do
    snapshot = %{
      "streams" => %{
        "WORKFLOW" => %{"config" => %{"subjects" => []}, "consumers" => %{}},
        "KV_WORKFLOW_STATE" => %{"config" => %{"subjects" => []}, "consumers" => %{}},
        "OTHER" => %{
          "config" => %{"subjects" => ["workflow.requests.>"]},
          "consumers" => %{"workflow-consumer-0" => %{}}
        }
      }
    }

    found = Broker.engine_resources(snapshot)
    assert "stream WORKFLOW" in found
    assert "stream KV_WORKFLOW_STATE" in found
    assert "subjects on stream OTHER" in found
    assert "consumer workflow-consumer-0 on stream OTHER" in found
    refute "consumer foreign on stream OTHER" in found
    assert LiveHarness.existing_snapshot_reason(snapshot) =~ "already has engine resources"
    assert LiveHarness.existing_snapshot_reason(%{"streams" => %{}}) == nil
  end

  test "existing broker preflight refuses engine resources and missing isolation" do
    env = %{
      "DURABLE_NATS_E2E_BINARY" => "/bin/echo",
      "DURABLE_NATS_LIVE_NATS_URL" => "nats://127.0.0.1:4222",
      "DURABLE_NATS_LIVE_NATS_ANONYMOUS" => "1"
    }

    runtime =
      runtime(env,
        snapshot_result: fn _url, _credentials ->
          {:ok,
           %{
             "streams" => %{
               "WORKFLOW" => %{"config" => %{"subjects" => []}, "consumers" => %{}}
             }
           }}
        end
      )

    assert {:error, reason} = LiveHarness.preflight(runtime)
    assert reason =~ "already has engine resources"

    missing_isolation =
      runtime(
        %{
          "DURABLE_NATS_E2E_BINARY" => "/bin/echo",
          "DURABLE_NATS_LIVE_NATS_URL" => "nats://127.0.0.1:4222"
        },
        []
      )

    assert {:error, reason} = LiveHarness.preflight(missing_isolation)
    assert reason =~ "DURABLE_NATS_LIVE_NATS_CREDS"
  end

  test "broker deletion ownership checks require engine names and prior absence" do
    assert Broker.stream_delete_owned?("WORKFLOW", [])
    refute Broker.stream_delete_owned?("WORKFLOW", ["WORKFLOW"])
    refute Broker.stream_delete_owned?("FOREIGN", [])

    before_consumers = %{"workflow-consumer-0" => %{}}
    assert Broker.consumer_delete_owned?("A", "workflow-consumer-1", ["A"], before_consumers)
    refute Broker.consumer_delete_owned?("A", "workflow-consumer-0", ["A"], before_consumers)
    refute Broker.consumer_delete_owned?("A", "foreign", ["A"], before_consumers)
    refute Broker.consumer_delete_owned?("B", "workflow-consumer-1", ["A"], before_consumers)
    refute Broker.consumer_delete_owned?(nil, "workflow-consumer-1", ["A"], before_consumers)
    refute Broker.consumer_delete_owned?("A", nil, ["A"], before_consumers)
  end

  test "snapshot diff names changed streams without values" do
    before = %{
      "streams" => %{
        "A" => %{
          "config" => %{"subjects" => ["a"]},
          "state" => %{},
          "consumers" => %{},
          "messages" => [%{"data" => "c2VjcmV0"}]
        }
      }
    }

    after_snapshot =
      put_in(before, ["streams", "A", "messages"], [%{"data" => "b3RoZXI="}])

    diff = Broker.snapshot_diff(before, after_snapshot)
    assert diff =~ "stream A changed"
    refute diff =~ "c2VjcmV0"
    refute diff =~ "b3RoZXI="
  end

  test "created resources excludes foreign streams and consumers" do
    before = %{"streams" => %{}}

    after_snapshot = %{
      "streams" => %{
        "WORKFLOW" => %{
          "config" => %{"subjects" => []},
          "consumers" => %{"workflow-consumer-0" => %{}, "foreign" => %{}}
        },
        "KV_WORKFLOW_STATE" => %{"config" => %{"subjects" => []}, "consumers" => %{}},
        "FOREIGN" => %{"config" => %{"subjects" => []}, "consumers" => %{}}
      }
    }

    assert {streams, consumers} = Broker.created_resources(before, after_snapshot)
    assert streams == ["KV_WORKFLOW_STATE", "WORKFLOW"]
    assert consumers == [%{"stream" => "WORKFLOW", "name" => "workflow-consumer-0"}]
  end

  test "created resources excludes consumers that already existed" do
    before = %{
      "streams" => %{
        "WORKFLOW" => %{
          "config" => %{"subjects" => []},
          "consumers" => %{"workflow-consumer-0" => %{}}
        }
      }
    }

    after_snapshot =
      put_in(before, ["streams", "WORKFLOW", "consumers", "workflow-consumer-1"], %{})

    assert {[], [%{"stream" => "WORKFLOW", "name" => "workflow-consumer-1"}]} =
             Broker.created_resources(before, after_snapshot)
  end

  test "snapshot collections are bounded" do
    assert :ok = Broker.ensure_stream_bound!(64, 64)
    assert :ok = Broker.ensure_consumer_bound!(256)

    assert 10_000 =
             Broker.message_span!(
               %{"messages" => 10_000, "first_seq" => 1, "last_seq" => 10_000},
               0
             )

    assert_raise IsolationError, "broker state too large to snapshot", fn ->
      Broker.ensure_stream_bound!(65, 0)
    end

    assert_raise IsolationError, "broker state too large to snapshot", fn ->
      Broker.ensure_stream_bound!(0, 65)
    end

    assert_raise IsolationError, "broker state too large to snapshot", fn ->
      Broker.ensure_consumer_bound!(257)
    end

    assert_raise IsolationError, "broker state too large to snapshot", fn ->
      Broker.message_span!(%{"messages" => 1, "first_seq" => 1, "last_seq" => 1}, 10_000)
    end
  end

  test "request failures require an error without success" do
    assert Broker.request_failed?(%{"error" => %{"code" => 500}})
    refute Broker.request_failed?(%{})
    refute Broker.request_failed?(%{"success" => false})
    refute Broker.request_failed?(%{"error" => %{"code" => 500}, "success" => true})
  end

  test "not-found errors are recognized for idempotent cleanup" do
    assert Broker.not_found?(%{"error" => %{"err_code" => 10059}}, [10059])
    assert Broker.not_found?(%{"error" => %{"err_code" => 10014}}, [10014])
    assert Broker.not_found?(%{"error" => %{"code" => 404}}, [])
    refute Broker.not_found?(%{"error" => %{"err_code" => 10059}}, [10014])
    refute Broker.not_found?(%{"error" => %{"code" => 500}}, [])
  end

  test "process liveness rejects zombies and invalid pids" do
    runtime =
      runtime(%{},
        cmd: fn
          "ps", ["-p", pid, "-o", "stat="], _opts ->
            if pid == "123", do: {"Z", 0}, else: {"S", 0}
        end
      )

    refute Runtime.pid_alive?(runtime, 123)
    refute Runtime.pid_alive?(runtime, 0)

    alive =
      runtime(%{},
        cmd: fn _exe, _args, _opts -> {"S", 0} end
      )

    assert Runtime.pid_alive?(alive, 123)
  end

  test "connect options keep credentials out of the command line" do
    anonymous = Broker.connect_options(nil)
    refute Map.has_key?(anonymous, "user")
    refute Map.has_key?(anonymous, "auth_token")

    user = Broker.connect_options(%Broker.Credentials{user: "run", password: "pw"})
    assert user["user"] == "run"
    assert user["pass"] == "pw"

    token = Broker.connect_options(%Broker.Credentials{token: "token"})
    assert token["auth_token"] == "token"
    refute Map.has_key?(token, "user")
  end

  test "record directory ownership follows the configured path", %{tmp_dir: tmp} do
    {path, owned} = Record.path_for("run-1", runtime(%{}, temp_dir: fn -> tmp end))
    assert owned
    assert Path.dirname(path) == Path.join(tmp, "durable-elixir-live-run-1")
    assert File.dir?(Path.dirname(path))

    {path, owned} =
      Record.path_for(
        "run-2",
        runtime(%{"DURABLE_NATS_LIVE_RECORD" => ""}, temp_dir: fn -> tmp end)
      )

    assert owned
    assert Path.dirname(path) == Path.join(tmp, "durable-elixir-live-run-2")

    configured = Path.join(tmp, "configured")
    File.mkdir_p!(configured)

    {path, owned} =
      Record.path_for(
        "run-1",
        runtime(%{"DURABLE_NATS_LIVE_RECORD" => configured}, temp_dir: fn -> tmp end)
      )

    refute owned
    assert Path.dirname(path) == configured
  end

  test "a configured record file keeps its parent directory", %{tmp_dir: tmp} do
    configured = Path.join(tmp, "records/run.json")

    {path, owned} =
      Record.path_for(
        "run-1",
        runtime(%{"DURABLE_NATS_LIVE_RECORD" => configured}, temp_dir: fn -> tmp end)
      )

    refute owned
    assert path == configured
    assert File.dir?(Path.dirname(configured))
  end

  test "watchdog exits without cleanup when record is already clean", %{tmp_dir: tmp} do
    path = Path.join(tmp, "run.json")
    Record.write!(path, %{"cleanup_complete" => true, "record_directory_owned" => true})
    {:ok, calls} = Agent.start_link(fn -> [] end)

    runtime =
      runtime(%{},
        pid_alive?: fn _ -> false end,
        cleanup_record: fn record, _runtime ->
          Agent.update(calls, &[record | &1])
          :ok
        end
      )

    assert :ok = Watchdog.run(path, 999, runtime)
    assert Agent.get(calls, & &1) == []
  end

  test "watchdog waits while parent is alive", %{tmp_dir: tmp} do
    path = Path.join(tmp, "run.json")
    Record.write!(path, %{"cleanup_complete" => false, "record_directory_owned" => true})
    {:ok, calls} = Agent.start_link(fn -> [] end)

    runtime =
      runtime(%{},
        pid_alive?: fn _ -> true end,
        sleep_ms: fn _ -> :ok end,
        cleanup_record: fn record, _runtime ->
          Agent.update(calls, &[record | &1])
          :ok
        end
      )

    task = Task.async(fn -> Watchdog.run(path, 123, runtime) end)
    Process.sleep(20)
    assert Agent.get(calls, & &1) == []
    Record.write!(path, %{"cleanup_complete" => true, "record_directory_owned" => true})
    assert :ok = Task.await(task, 1_000)
    assert Agent.get(calls, & &1) == []
  end

  test "watchdog removes a run directory it owns after cleanup", %{tmp_dir: tmp} do
    directory = Path.join(tmp, "owned-run")
    File.mkdir_p!(directory)
    path = Path.join(directory, "run.json")
    Record.write!(path, %{"cleanup_complete" => false, "record_directory_owned" => true})

    runtime =
      runtime(%{},
        pid_alive?: fn _ -> false end,
        cleanup_record: fn _record, _runtime -> :ok end
      )

    assert :ok = Watchdog.run(path, 999, runtime)
    refute File.exists?(directory)
  end

  test "watchdog keeps a configured record after cleanup", %{tmp_dir: tmp} do
    path = Path.join(tmp, "configured.json")
    Record.write!(path, %{"cleanup_complete" => false, "record_directory_owned" => false})

    runtime =
      runtime(%{},
        pid_alive?: fn _ -> false end,
        cleanup_record: fn _record, _runtime -> :ok end
      )

    assert :ok = Watchdog.run(path, 999, runtime)
    assert %{"cleanup_complete" => true, "cleanup_attempts" => 1} = Record.read(path)
  end

  test "watchdog keeps the run directory when cleanup fails", %{tmp_dir: tmp} do
    directory = Path.join(tmp, "failed-run")
    File.mkdir_p!(directory)
    path = Path.join(directory, "run.json")
    Record.write!(path, %{"cleanup_complete" => false, "record_directory_owned" => true})

    runtime =
      runtime(%{},
        pid_alive?: fn _ -> false end,
        cleanup_record: fn _record, _runtime -> {:error, "boom"} end
      )

    assert {:error, "boom"} = Watchdog.run(path, 999, runtime)
    assert File.dir?(directory)
    assert %{"cleanup_complete" => false, "cleanup_error" => "boom"} = Record.read(path)
  end

  test "a watchdog from another run is not reaped as this run's watchdog", %{tmp_dir: tmp} do
    record_path = Path.join(tmp, "owned/run.json")

    foreign_command =
      "elixir -e DurableNats.LiveHarness.Watchdog.main(System.argv()) -- " <>
        Path.join(tmp, "other-run/run.json") <> " 999"

    {:ok, signals} = Agent.start_link(fn -> [] end)

    runtime =
      runtime(
        %{"DURABLE_NATS_LIVE_RECORD" => record_path},
        cmd: fn
          "kill", [signal, "--", "-4242"], _opts ->
            Agent.update(signals, &[signal | &1])
            {"", 0}

          _exe, _args, _opts ->
            {"", 0}
        end,
        process_command: fn 4242 -> foreign_command end,
        pid_alive?: fn _pid -> false end
      )

    {:ok, pid} =
      GenServer.start(LiveHarness, runtime: runtime, mode: :full, run_id: "owned-run")

    port = Port.open({:spawn_executable, "/bin/cat"}, [:binary])

    :sys.replace_state(pid, fn state ->
      %{
        state
        | profile: :existing,
          watchdog_port: port,
          watchdog_pid: 4242,
          watchdog_starts: 1
      }
    end)

    engine = %LiveHarness.Engine{harness: pid}

    assert {:error, "watchdog did not exit"} = LiveHarness.close(engine)
    assert Agent.get(signals, & &1) == []

    Port.close(port)
    GenServer.stop(pid)
  end

  test "watchdog records unexpected cleanup results and exceptions", %{tmp_dir: tmp} do
    for {result, expected} <- [
          {:unexpected, ":unexpected"},
          {fn _record, _runtime -> raise "boom" end, "boom"}
        ] do
      path = Path.join(tmp, "watchdog-#{System.unique_integer([:positive])}.json")
      Record.write!(path, %{"cleanup_complete" => false, "record_directory_owned" => true})

      cleanup =
        if is_function(result) do
          result
        else
          fn _record, _runtime -> result end
        end

      runtime =
        runtime(%{},
          pid_alive?: fn _ -> false end,
          cleanup_record: cleanup
        )

      assert {:error, ^expected} = Watchdog.cleanup(path, Record.read(path), runtime)
      assert %{"cleanup_complete" => false, "cleanup_error" => ^expected} = Record.read(path)
    end
  end
end
