defmodule DurableNats.LiveHarnessE2ETest do
  use DurableNats.LiveCase, provision: false

  alias DurableNats.LiveHarness
  alias DurableNats.LiveHarness.Broker
  alias DurableNats.LiveHarness.Record
  alias DurableNats.LiveHarness.Runtime

  @moduletag :tmp_dir

  setup %{tmp_dir: tmp} do
    {:ok, tmp_dir: tmp, runtime: %Runtime{}}
  end

  test "two disposable runs are isolated", %{tmp_dir: tmp} do
    tasks =
      for _ <- 1..2 do
        Task.async(fn ->
          {:ok, engine} = LiveHarness.start()
          :ok = LiveHarness.close!(engine)
          record = LiveHarness.record(engine) |> Map.put("record_path", engine.record_path)
          :ok = LiveHarness.stop(engine)
          record
        end)
      end

    records = Task.await_many(tasks, 120_000)
    assert length(Enum.uniq(Enum.map(records, & &1["run_id"]))) == 2
    assert length(Enum.uniq(Enum.map(records, & &1["container_name"]))) == 2

    Enum.each(records, fn record ->
      assert record["cleanup_complete"] == true
      assert record["run_id"] =~ ~r/^[0-9a-f]+-[0-9]+-[0-9a-f]{8}$/
      assert String.starts_with?(record["container_name"], "durable-elixir-live-")
      refute container_exists?(record["container_name"])
      refute volume_exists?(record["volume_name"])
      refute os_pid_alive?(record["engine_pid"])
      refute os_pid_alive?(record["watchdog_pid"])
      refute File.exists?(Path.dirname(record["record_path"]))
    end)

    assert File.dir?(tmp)
  end

  test "the watchdog starts only once", %{tmp_dir: tmp} do
    {:ok, engine} = LiveHarness.start()
    first = LiveHarness.record(engine)
    :ok = LiveHarness.ensure_watchdog(engine)
    :ok = LiveHarness.ensure_watchdog(engine)
    second = LiveHarness.record(engine)

    assert first["watchdog_pid"] == second["watchdog_pid"]
    assert :sys.get_state(engine.harness).watchdog_starts == 1
    assert File.dir?(tmp)

    :ok = LiveHarness.close!(engine)
    :ok = LiveHarness.stop(engine)
  end

  test "a failed child cleans up", %{tmp_dir: tmp} do
    out = Path.join(tmp, "failed-ready.json")
    record_path = Path.join(tmp, "failed-record.json")
    {output, status} = run_probe("fail", out, record_path)

    assert status != 0, output
    assert File.exists?(record_path), output

    record = Record.read(record_path)
    assert record["cleanup_complete"] == true
    assert record["record_directory_owned"] == false
    refute container_exists?(record["container_name"])
    refute volume_exists?(record["volume_name"])
    refute os_pid_alive?(record["engine_pid"])
    refute os_pid_alive?(record["watchdog_pid"])
  end

  # Worst case is the 120 s hang-probe readiness wait, the 30 s child reap, and
  # the 30 s record-directory wait, plus docker inspections. Concurrent live
  # suites share docker and the host, so the default 60 s is not enough.
  @tag timeout: 240_000
  test "a killed child is reaped by the watchdog", %{tmp_dir: tmp} do
    out = Path.join(tmp, "killed-ready.json")
    {elixir, args, env} = probe_command("hang", out, nil)
    task = Task.async(fn -> System.cmd(elixir, args, env: env, stderr_to_stdout: true) end)

    try do
      wait_until!(fn -> File.exists?(out) end, 120_000)
      payload = Jason.decode!(File.read!(out))
      record = payload["record"]
      record_path = payload["record_path"]

      assert record["cleanup_complete"] == false
      assert File.exists?(record_path)

      {_, 0} = System.cmd("kill", ["-KILL", Integer.to_string(payload["vm_pid"])])
      {_, _status} = Task.await(task, 30_000)

      wait_until!(fn -> not File.exists?(Path.dirname(record_path)) end, 30_000)
      refute container_exists?(record["container_name"])
      refute volume_exists?(record["volume_name"])
      refute os_pid_alive?(record["engine_pid"])
      refute os_pid_alive?(record["watchdog_pid"])
    after
      if Process.alive?(task.pid) do
        Task.shutdown(task, :brutal_kill)
      end
    end
  end

  test "an existing broker keeps a foreign stream untouched", %{tmp_dir: tmp} do
    previous =
      preserve_env([
        "DURABLE_NATS_LIVE_NATS_URL",
        "DURABLE_NATS_LIVE_NATS_CREDS",
        "DURABLE_NATS_LIVE_NATS_ANONYMOUS"
      ])

    runtime = %Runtime{}

    {:ok, broker} = LiveHarness.start(mode: :broker_only)
    broker_record = LiveHarness.record(broker)

    try do
      :ok =
        Broker.create_stream!(broker.nats_url, nil, "PROTECTED", ["protected.events"], runtime)

      before = Broker.snapshot!(broker.nats_url, nil, runtime)
      System.put_env("DURABLE_NATS_LIVE_NATS_URL", broker.nats_url)
      System.put_env("DURABLE_NATS_LIVE_NATS_ANONYMOUS", "1")
      System.delete_env("DURABLE_NATS_LIVE_NATS_CREDS")

      {:ok, existing} = LiveHarness.start()
      :ok = LiveHarness.close!(existing)
      :ok = LiveHarness.stop(existing)

      after_snapshot = Broker.snapshot!(broker.nats_url, nil, runtime)
      assert after_snapshot == before
      assert Map.has_key?(after_snapshot["streams"], "PROTECTED")
      refute Map.has_key?(after_snapshot["streams"], "WORKFLOW")
      refute Map.has_key?(after_snapshot["streams"], "KV_WORKFLOW_STATE")
    after
      restore_env(previous)
      LiveHarness.close!(broker)
      LiveHarness.stop(broker)
      refute volume_exists?(broker_record["volume_name"])
      assert File.dir?(tmp)
    end
  end

  test "an engine startup failure cleans up", %{tmp_dir: tmp} do
    previous = preserve_env(["DURABLE_NATS_LIVE_RECORD"])
    record_path = Path.join(tmp, "setup-failure.json")
    System.put_env("DURABLE_NATS_LIVE_RECORD", record_path)

    try do
      result =
        try do
          LiveHarness.start(engine_args: ["--definitely-invalid"])
        rescue
          error -> {:error, error}
        end

      assert match?({:error, %LiveHarness.PrerequisiteError{}}, result) or
               match?({:skip, _reason}, result)
    after
      restore_env(previous)
    end

    record = Record.read(record_path)
    assert record["cleanup_complete"] == true
    refute container_exists?(record["container_name"])
    refute volume_exists?(record["volume_name"])
    refute os_pid_alive?(record["engine_pid"])
    refute os_pid_alive?(record["watchdog_pid"])
  end

  test "an existing broker detects state changes", %{tmp_dir: tmp} do
    previous =
      preserve_env([
        "DURABLE_NATS_LIVE_NATS_URL",
        "DURABLE_NATS_LIVE_NATS_CREDS",
        "DURABLE_NATS_LIVE_NATS_ANONYMOUS"
      ])

    runtime = %Runtime{}
    {:ok, broker} = LiveHarness.start(mode: :broker_only)

    try do
      System.put_env("DURABLE_NATS_LIVE_NATS_URL", broker.nats_url)
      System.put_env("DURABLE_NATS_LIVE_NATS_ANONYMOUS", "1")
      System.delete_env("DURABLE_NATS_LIVE_NATS_CREDS")

      {:ok, existing} = LiveHarness.start()

      :ok =
        Broker.create_stream!(
          broker.nats_url,
          nil,
          "FOREIGN_STREAM",
          ["foreign.events"],
          runtime
        )

      error =
        assert_raise DurableNats.LiveHarness.IsolationError, fn ->
          LiveHarness.close!(existing)
        end

      assert error.reason =~ "existing broker state changed during the run"
      record = LiveHarness.record(existing)

      snapshot = Broker.snapshot!(broker.nats_url, nil, runtime)
      assert Map.has_key?(snapshot["streams"], "FOREIGN_STREAM")
      refute Map.has_key?(snapshot["streams"], "WORKFLOW")
      refute Map.has_key?(snapshot["streams"], "KV_WORKFLOW_STATE")

      :ok = Broker.delete_stream!(broker.nats_url, nil, "FOREIGN_STREAM", runtime)
      assert :ok = LiveHarness.cleanup_from_record(record, runtime)
      record = Record.mark_cleanup(record["record_path"], record, true, nil)
      wait_until!(fn -> not os_pid_alive?(record["watchdog_pid"]) end, 10_000)
      File.rm_rf(Path.dirname(record["record_path"]))
      LiveHarness.stop(existing)
    after
      restore_env(previous)
      LiveHarness.close!(broker)
      LiveHarness.stop(broker)
      assert File.dir?(tmp)
    end
  end

  test "an existing broker does not claim engine resources when the engine never started", %{
    tmp_dir: tmp
  } do
    previous =
      preserve_env([
        "DURABLE_NATS_LIVE_NATS_URL",
        "DURABLE_NATS_LIVE_NATS_CREDS",
        "DURABLE_NATS_LIVE_NATS_ANONYMOUS",
        "DURABLE_NATS_LIVE_RECORD"
      ])

    runtime = %Runtime{}
    {:ok, broker} = LiveHarness.start(mode: :broker_only)
    broker_record = LiveHarness.record(broker)

    try do
      System.put_env("DURABLE_NATS_LIVE_NATS_URL", broker.nats_url)
      System.put_env("DURABLE_NATS_LIVE_NATS_ANONYMOUS", "1")
      System.delete_env("DURABLE_NATS_LIVE_NATS_CREDS")
      System.put_env("DURABLE_NATS_LIVE_RECORD", Path.join(tmp, "existing/run.json"))

      {:ok, pid} =
        GenServer.start(LiveHarness,
          runtime: runtime,
          mode: :full,
          run_id: "engine-never-started"
        )

      engine = %LiveHarness.Engine{harness: pid}
      before = Broker.snapshot!(broker.nats_url, nil, runtime)

      :sys.replace_state(pid, fn state ->
        %{state | nats_url: broker.nats_url, before_snapshot: before}
      end)

      :ok =
        Broker.create_stream!(
          broker.nats_url,
          nil,
          "WORKFLOW",
          ["workflow.requests.>"],
          runtime
        )

      assert {:error, reason} = LiveHarness.close(engine)
      assert reason =~ "existing broker state changed during the run"
      assert %{"broker_resources" => []} = LiveHarness.record(engine)

      snapshot = Broker.snapshot!(broker.nats_url, nil, runtime)
      assert Map.has_key?(snapshot["streams"], "WORKFLOW")

      :ok = Broker.delete_stream!(broker.nats_url, nil, "WORKFLOW", runtime)
      :ok = LiveHarness.stop(engine)
    after
      restore_env(previous)
      LiveHarness.close!(broker)
      LiveHarness.stop(broker)
      refute volume_exists?(broker_record["volume_name"])
    end
  end

  test "cleanup from a record discovers resources only with an engine pid and record path", %{
    tmp_dir: tmp
  } do
    previous =
      preserve_env([
        "DURABLE_NATS_LIVE_NATS_URL",
        "DURABLE_NATS_LIVE_NATS_CREDS",
        "DURABLE_NATS_LIVE_NATS_ANONYMOUS"
      ])

    runtime = %Runtime{}
    {:ok, broker} = LiveHarness.start(mode: :broker_only)
    broker_record = LiveHarness.record(broker)
    record_path = Path.join(tmp, "record/run.json")
    before = %{"streams" => %{}}

    File.mkdir_p!(Path.dirname(record_path))

    base_record = %{
      "run_id" => "record-guard",
      "profile" => "existing",
      "record_path" => record_path,
      "nats_url" => broker.nats_url,
      "before_digest" => Record.digest(before),
      "before_streams" => [],
      "before_consumers" => %{},
      "engine_binary" => "/bin/echo",
      "engine_pgid" => nil,
      "http_addr" => nil,
      "broker_resources" => [],
      "broker_consumers" => []
    }

    try do
      System.put_env("DURABLE_NATS_LIVE_NATS_URL", broker.nats_url)
      System.put_env("DURABLE_NATS_LIVE_NATS_ANONYMOUS", "1")
      System.delete_env("DURABLE_NATS_LIVE_NATS_CREDS")

      :ok =
        Broker.create_stream!(
          broker.nats_url,
          nil,
          "WORKFLOW",
          ["workflow.requests.>"],
          runtime
        )

      without_engine = Map.put(base_record, "engine_pid", nil)
      Record.write!(record_path, without_engine)

      assert {:error, "existing broker state changed during the run"} =
               LiveHarness.cleanup_from_record(without_engine, runtime)

      assert %{"broker_resources" => []} = Record.read(record_path)

      without_record_path =
        base_record
        |> Map.put("engine_pid", 999_999)
        |> Map.put("record_path", nil)

      assert {:error, "existing broker state changed during the run"} =
               LiveHarness.cleanup_from_record(without_record_path, runtime)

      snapshot = Broker.snapshot!(broker.nats_url, nil, runtime)
      assert Map.has_key?(snapshot["streams"], "WORKFLOW")

      :ok = Broker.delete_stream!(broker.nats_url, nil, "WORKFLOW", runtime)
    after
      restore_env(previous)
      LiveHarness.close!(broker)
      LiveHarness.stop(broker)
      refute volume_exists?(broker_record["volume_name"])
    end
  end

  defp probe_command(mode, out, record_path) do
    elixir = System.find_executable("elixir")
    probe = Path.expand("../support/live_harness_probe.exs", __DIR__)
    code_paths = Enum.flat_map(:code.get_path(), fn path -> ["-pa", to_string(path)] end)

    env = [
      {"DURABLE_NATS_LIVE_REQUIRED", "1"},
      {"DURABLE_NATS_E2E_BINARY", LiveHarness.engine_binary(%Runtime{})},
      {"DURABLE_NATS_LIVE_PROBE_MODE", mode},
      {"DURABLE_NATS_LIVE_PROBE_OUT", out},
      {"DURABLE_NATS_LIVE_NATS_URL", nil},
      {"DURABLE_NATS_LIVE_NATS_CREDS", nil},
      {"DURABLE_NATS_LIVE_NATS_ANONYMOUS", nil},
      {"DURABLE_NATS_LIVE_RECORD", record_path},
      {"TMPDIR", System.tmp_dir!()}
    ]

    {elixir, code_paths ++ [probe], env}
  end

  defp run_probe(mode, out, record_path) do
    {elixir, args, env} = probe_command(mode, out, record_path)
    System.cmd(elixir, args, env: env, stderr_to_stdout: true)
  end

  defp wait_until!(fun, timeout_ms) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_until(fun, deadline)
  end

  defp do_wait_until(fun, deadline) do
    cond do
      fun.() ->
        :ok

      System.monotonic_time(:millisecond) >= deadline ->
        flunk("condition was not met before timeout")

      true ->
        Process.sleep(100)
        do_wait_until(fun, deadline)
    end
  end

  defp container_exists?(name) do
    case System.cmd("docker", ["inspect", name], stderr_to_stdout: true) do
      {_, 0} -> true
      _ -> false
    end
  end

  defp volume_exists?(name) do
    case System.cmd("docker", ["volume", "inspect", name], stderr_to_stdout: true) do
      {_, 0} -> true
      _ -> false
    end
  end

  defp os_pid_alive?(pid) when is_integer(pid) do
    case System.cmd("ps", ["-p", Integer.to_string(pid), "-o", "stat="], stderr_to_stdout: true) do
      {output, 0} ->
        stat = String.trim(output)
        stat != "" and not String.starts_with?(stat, "Z")

      _ ->
        false
    end
  end

  defp os_pid_alive?(_pid), do: false

  defp preserve_env(names) do
    Map.new(names, fn name -> {name, System.get_env(name)} end)
  end

  defp restore_env(previous) do
    Enum.each(previous, fn
      {name, nil} -> System.delete_env(name)
      {name, value} -> System.put_env(name, value)
    end)
  end
end
