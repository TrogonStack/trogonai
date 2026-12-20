defmodule DurableNats.LiveHarness.Engine do
  @moduledoc false

  defstruct [
    :run_id,
    :profile,
    :nats_url,
    :http_url,
    :http_addr,
    :binary,
    :record_path,
    :container_name,
    :nats_port,
    :harness
  ]
end

defmodule DurableNats.LiveHarness do
  @moduledoc false

  use GenServer

  alias DurableNats.LiveHarness.Broker
  alias DurableNats.LiveHarness.Engine
  alias DurableNats.LiveHarness.IsolationError
  alias DurableNats.LiveHarness.PrerequisiteError
  alias DurableNats.LiveHarness.Record
  alias DurableNats.LiveHarness.Runtime
  @default_image "nats:2.14.6"
  @engine_start_timeout_ms 30_000
  @engine_start_attempts 3
  @engine_ready_banner "Server started."
  @engine_banner_window_bytes 4_096
  @engine_stop_timeout_ms 5_000
  @watchdog_exit_timeout_ms 5_000
  @watchdog_poll_ms 200
  @sdk_root Path.expand("../..", __DIR__)
  @project_root Path.expand("../../..", @sdk_root)
  @default_binary Path.join(@project_root, "target/debug/durable-nats")

  defstruct runtime: nil,
            mode: :full,
            run_id: nil,
            profile: :disposable,
            record_path: nil,
            record_directory_owned: false,
            record: %{},
            credentials: nil,
            nats_url: nil,
            before_snapshot: nil,
            before_digest: nil,
            created_streams: [],
            created_consumers: [],
            engine_args: [],
            broker_config: nil,
            engine_port: nil,
            engine_log: nil,
            engine_exit_status: nil,
            watchdog_port: nil,
            watchdog_pid: nil,
            watchdog_exit_status: nil,
            watchdog_starts: 0,
            closed: false

  def default_binary, do: @default_binary
  def default_image, do: @default_image
  def watchdog_poll_ms, do: @watchdog_poll_ms

  def required_mode?(%Runtime{} = runtime) do
    Runtime.get_env(runtime, "DURABLE_NATS_LIVE_REQUIRED") == "1"
  end

  def required_mode?, do: required_mode?(%Runtime{})

  def live_selected? do
    :e2e in Keyword.get(ExUnit.configuration(), :include, [])
  end

  def startup_skip_reason(opts \\ []) do
    runtime = Keyword.get(opts, :runtime, %Runtime{})
    selected = Keyword.get(opts, :selected, live_selected?())
    print = Keyword.get(opts, :print, true)

    cond do
      not selected ->
        nil

      required_mode?(runtime) ->
        nil

      true ->
        case preflight(runtime, :full) do
          :ok ->
            nil

          {:error, reason} ->
            if print, do: print_skip_reason(reason)
            reason
        end
    end
  end

  defp print_skip_reason(reason) do
    key = {__MODULE__, :printed_skip_reason}

    unless :persistent_term.get(key, false) do
      :persistent_term.put(key, true)
      IO.puts(:stderr, reason)
    end
  end

  def preflight(%Runtime{} = runtime, mode \\ :full) do
    with :ok <- require_engine_binary(runtime, mode),
         :ok <- require_runtime(runtime, mode) do
      :ok
    else
      {:error, reason} -> {:error, reason}
    end
  rescue
    error in PrerequisiteError -> {:error, error.reason}
    error -> {:error, Exception.message(error)}
  end

  defp require_engine_binary(_runtime, :broker_only), do: :ok

  defp require_engine_binary(runtime, :full) do
    binary = engine_binary(runtime)

    if executable?(binary) do
      :ok
    else
      {:error, "engine binary missing or not executable: DURABLE_NATS_E2E_BINARY"}
    end
  end

  defp require_runtime(runtime, :broker_only) do
    if docker_available?(runtime) do
      :ok
    else
      {:error, "container runtime unavailable: docker CLI or daemon not reachable"}
    end
  end

  defp require_runtime(runtime, :full) do
    case profile(runtime) do
      :disposable ->
        if docker_available?(runtime) do
          :ok
        else
          {:error, "container runtime unavailable: docker CLI or daemon not reachable"}
        end

      :existing ->
        preflight_existing(runtime)
    end
  end

  def existing_snapshot_reason(snapshot) do
    case Broker.engine_resources(snapshot) do
      [] ->
        nil

      found ->
        "isolation not satisfiable: broker account already has engine resources (" <>
          Enum.join(found, ", ") <>
          "); supply a dedicated broker account via DURABLE_NATS_LIVE_NATS_CREDS"
    end
  end

  defp preflight_existing(runtime) do
    url = Runtime.get_env(runtime, "DURABLE_NATS_LIVE_NATS_URL")
    credentials_path = Runtime.get_env(runtime, "DURABLE_NATS_LIVE_NATS_CREDS")
    {credentials, _source} = Broker.load_credentials(url, credentials_path)

    if is_nil(credentials) and Runtime.get_env(runtime, "DURABLE_NATS_LIVE_NATS_ANONYMOUS") != "1" do
      {:error,
       "isolation not satisfiable: existing broker profile requires a dedicated account; set DURABLE_NATS_LIVE_NATS_CREDS or DURABLE_NATS_LIVE_NATS_ANONYMOUS=1"}
    else
      case Runtime.snapshot_result(runtime, url, credentials) do
        {:ok, snapshot} ->
          case existing_snapshot_reason(snapshot) do
            nil ->
              if credentials do
                Runtime.probe_account(runtime, url, credentials, probe_name(runtime))
              end

              :ok

            reason ->
              {:error, reason}
          end

        {:error, {:connect, _reason}} ->
          {:error, "broker unreachable: DURABLE_NATS_LIVE_NATS_URL"}

        {:error, {:inspect, _reason}} ->
          {:error, "isolation not satisfiable: cannot inspect broker account"}
      end
    end
  rescue
    error in PrerequisiteError -> {:error, error.reason}
  end

  def probe_name(runtime) do
    suffix = runtime |> Runtime.random_bytes(8) |> Base.encode16(case: :lower)
    "durable-elixir-live-probe-#{suffix}"
  end

  def start(opts \\ []) do
    runtime = Keyword.get(opts, :runtime, %Runtime{})
    mode = Keyword.get(opts, :mode, :full)

    init_opts =
      opts
      |> Keyword.put(:runtime, runtime)
      |> Keyword.put(:mode, mode)

    case GenServer.start(__MODULE__, init_opts) do
      {:ok, pid} ->
        case GenServer.call(pid, :provision, 120_000) do
          {:ok, engine} ->
            {:ok, engine}

          {:skip, reason} ->
            GenServer.stop(pid)

            if required_mode?(runtime) do
              raise PrerequisiteError, reason: reason
            else
              {:skip, reason}
            end
        end

      {:error, reason} ->
        if required_mode?(runtime) do
          raise PrerequisiteError, reason: "live harness failed to start: #{inspect(reason)}"
        else
          {:skip, "live harness failed to start: #{inspect(reason)}"}
        end
    end
  end

  def close(%Engine{harness: pid}) do
    if Process.alive?(pid) do
      GenServer.call(pid, :cleanup, 120_000)
    else
      :ok
    end
  catch
    :exit, _ -> :ok
  end

  def close!(%Engine{} = engine) do
    case close(engine) do
      :ok -> :ok
      {:error, reason} -> raise IsolationError, reason: reason
    end
  end

  def stop(%Engine{harness: pid}) do
    if Process.alive?(pid) do
      GenServer.stop(pid)
    else
      :ok
    end
  catch
    :exit, _ -> :ok
  end

  def record(%Engine{harness: pid}) do
    GenServer.call(pid, :record)
  end

  def ensure_watchdog(%Engine{harness: pid}) do
    GenServer.call(pid, :ensure_watchdog)
  end

  def stop_engine(%Engine{harness: pid}) do
    GenServer.call(pid, :stop_engine, 30_000)
  end

  def start_engine(%Engine{harness: pid}) do
    GenServer.call(pid, :start_engine, 120_000)
  end

  def stop_broker(%Engine{harness: pid}) do
    GenServer.call(pid, :stop_broker, 60_000)
  end

  def start_broker(%Engine{harness: pid}) do
    GenServer.call(pid, :start_broker, 60_000)
  end

  def restart_broker(%Engine{} = engine) do
    with :ok <- stop_broker(engine) do
      start_broker(engine)
    end
  end

  def cleanup_from_record(record, %Runtime{} = runtime) when is_map(record) do
    with :ok <- stop_recorded_engine(record, runtime),
         :ok <- cleanup_record_profile(record, runtime) do
      :ok
    end
  rescue
    error -> {:error, Exception.message(error)}
  end

  @impl true
  def init(opts) do
    Process.flag(:trap_exit, true)
    runtime = Keyword.fetch!(opts, :runtime)
    mode = Keyword.fetch!(opts, :mode)
    run_id = Keyword.get(opts, :run_id) || new_run_id(runtime)
    profile = if mode == :broker_only, do: :disposable, else: profile(runtime)
    binary = engine_binary(runtime)
    {record_path, owned} = Record.path_for(run_id, runtime)

    record =
      run_id
      |> Record.new(profile, binary, owned, runtime)
      |> Map.put("record_path", record_path)

    Record.write!(record_path, record)

    {:ok,
     %__MODULE__{
       runtime: runtime,
       mode: mode,
       run_id: run_id,
       profile: profile,
       record_path: record_path,
       record_directory_owned: owned,
       record: record,
       engine_args: Keyword.get(opts, :engine_args, []),
       broker_config: Keyword.get(opts, :broker_config)
     }}
  end

  @impl true
  def handle_call(:provision, _from, state) do
    case provision(state) do
      {:ok, engine, state} -> {:reply, {:ok, engine}, state}
      {:skip, reason, state} -> {:reply, {:skip, reason}, state}
    end
  end

  def handle_call(:cleanup, _from, state) do
    case cleanup(state) do
      {:ok, state} -> {:reply, :ok, state}
      {:error, reason, state} -> {:reply, {:error, reason}, state}
    end
  end

  def handle_call(:record, _from, state), do: {:reply, state.record, state}

  def handle_call(:ensure_watchdog, _from, state) do
    {:reply, :ok, start_watchdog(state)}
  end

  def handle_call(:stop_engine, _from, state) do
    case stop_engine_state(state) do
      {:ok, state} -> {:reply, :ok, state}
      {:error, reason, state} -> {:reply, {:error, reason}, state}
    end
  end

  def handle_call(:start_engine, _from, state) do
    {:reply, :ok, start_engine_state(state)}
  end

  def handle_call(:stop_broker, _from, state) do
    case stop_broker_state(state) do
      {:ok, state} -> {:reply, :ok, state}
      {:error, reason, state} -> {:reply, {:error, reason}, state}
    end
  end

  def handle_call(:start_broker, _from, state) do
    case start_broker_state(state) do
      {:ok, state} -> {:reply, :ok, state}
      {:error, reason, state} -> {:reply, {:error, reason}, state}
    end
  end

  @impl true
  def handle_info({port, {:data, data}}, state) do
    cond do
      port == state.engine_port and not is_nil(state.engine_log) ->
        IO.binwrite(state.engine_log, data)
        {:noreply, state}

      true ->
        {:noreply, state}
    end
  end

  def handle_info({port, {:exit_status, status}}, state) do
    cond do
      port == state.engine_port ->
        state = put_record(state, %{"engine_exit_status" => status, "engine_running" => false})
        {:noreply, %{state | engine_port: nil, engine_exit_status: status}}

      port == state.watchdog_port ->
        {:noreply, %{state | watchdog_port: nil, watchdog_exit_status: status}}

      true ->
        {:noreply, state}
    end
  end

  def handle_info({:EXIT, _pid, _reason}, state), do: {:noreply, state}
  def handle_info(_message, state), do: {:noreply, state}

  defp provision(state) do
    case preflight(state.runtime, state.mode) do
      :ok ->
        state =
          state
          |> start_watchdog()
          |> start_profile()

        engine = engine_from_state(state)
        {:ok, engine, state}

      {:error, reason} ->
        {:skip, reason, cleanup_after_failed_provision(state)}
    end
  rescue
    error ->
      reason =
        case error do
          %PrerequisiteError{reason: reason} -> reason
          _ -> Exception.message(error)
        end

      {:skip, reason, cleanup_after_failed_provision(state)}
  end

  defp start_profile(%{profile: :existing} = state), do: start_existing(state)
  defp start_profile(%{mode: :broker_only} = state), do: start_disposable(state)
  defp start_profile(state), do: start_disposable(state)

  defp start_existing(state) do
    runtime = state.runtime
    url = Runtime.get_env(runtime, "DURABLE_NATS_LIVE_NATS_URL")
    credentials_path = Runtime.get_env(runtime, "DURABLE_NATS_LIVE_NATS_CREDS")
    {credentials, source} = Broker.load_credentials(url, credentials_path)

    if is_nil(credentials) and Runtime.get_env(runtime, "DURABLE_NATS_LIVE_NATS_ANONYMOUS") != "1" do
      raise PrerequisiteError,
        reason:
          "isolation not satisfiable: existing broker profile requires a dedicated account; set DURABLE_NATS_LIVE_NATS_CREDS or DURABLE_NATS_LIVE_NATS_ANONYMOUS=1"
    end

    state =
      state
      |> Map.put(:credentials, credentials)
      |> Map.put(:nats_url, url)
      |> put_record(%{
        "nats_url" => Broker.redact_url(url),
        "credentials_source" => source,
        "phase" => "checking-broker"
      })

    before =
      case Broker.snapshot_result(url, credentials, runtime) do
        {:ok, snapshot} ->
          snapshot

        {:error, {:connect, _reason}} ->
          raise PrerequisiteError, reason: "broker unreachable: DURABLE_NATS_LIVE_NATS_URL"

        {:error, {:inspect, _reason}} ->
          raise PrerequisiteError,
            reason: "isolation not satisfiable: cannot inspect broker account"
      end

    case Broker.engine_resources(before) do
      [] ->
        :ok

      found ->
        raise PrerequisiteError,
          reason:
            "isolation not satisfiable: broker account already has engine resources (" <>
              Enum.join(found, ", ") <>
              "); supply a dedicated broker account via DURABLE_NATS_LIVE_NATS_CREDS"
    end

    if credentials do
      Broker.probe_account!(url, credentials, probe_name(runtime), runtime)

      case Broker.snapshot_result(url, credentials, runtime) do
        {:ok, after_probe} when after_probe == before ->
          :ok

        {:ok, _changed} ->
          raise PrerequisiteError,
            reason: "isolation not satisfiable: account probe changed broker state"

        {:error, _reason} ->
          raise PrerequisiteError,
            reason: "isolation not satisfiable: cannot inspect broker account"
      end
    end

    before_consumers =
      Map.new(before["streams"], fn {name, stream} ->
        {name, stream |> Map.get("consumers", %{}) |> Map.keys() |> Enum.sort()}
      end)

    state =
      state
      |> Map.put(:before_snapshot, before)
      |> Map.put(:before_digest, Record.digest(before))
      |> put_record(%{
        "before_streams" => before |> Map.get("streams", %{}) |> Map.keys() |> Enum.sort(),
        "before_consumers" => before_consumers,
        "before_digest" => Record.digest(before),
        "phase" => "starting-engine"
      })
      |> start_engine_state()

    after_start = Broker.snapshot!(url, credentials, runtime)

    {missing, _names} = Broker.verify_engine_streams(after_start)

    if missing != [] do
      raise PrerequisiteError,
        reason:
          "isolation not satisfiable: engine did not create its resources in the supplied broker account"
    end

    {created_streams, created_consumers} = Broker.created_resources(before, after_start)

    state =
      state
      |> Map.put(:created_streams, created_streams)
      |> Map.put(:created_consumers, created_consumers)
      |> put_record(%{
        "broker_resources" => created_streams,
        "broker_consumers" => created_consumers,
        "phase" => "ready"
      })

    state
  end

  defp start_disposable(state) do
    runtime = state.runtime
    binary = state.record["engine_binary"]
    image = Runtime.get_env(runtime, "DURABLE_NATS_LIVE_BROKER_IMAGE") || @default_image
    docker = docker_executable(runtime)

    state = start_volume(state, docker)
    state = start_container(state, docker, image)
    nats_url = "nats://127.0.0.1:#{state.record["broker_port"]}"

    state =
      state
      |> Map.put(:nats_url, nats_url)
      |> put_record(%{"nats_url" => nats_url, "phase" => "waiting-broker"})

    case Broker.wait_until_ready(nats_url, nil, runtime, @engine_start_timeout_ms) do
      :ok ->
        :ok

      {:error, _reason} ->
        raise PrerequisiteError, reason: "broker container did not become reachable"
    end

    state =
      if state.mode == :broker_only do
        put_record(state, %{"phase" => "ready"})
      else
        state = start_engine_state(state)
        snapshot = Broker.snapshot!(nats_url, nil, runtime)

        {created_streams, created_consumers} =
          Broker.created_resources(%{"streams" => %{}}, snapshot)

        state
        |> Map.put(:created_streams, created_streams)
        |> Map.put(:created_consumers, created_consumers)
        |> put_record(%{
          "broker_resources" => created_streams,
          "broker_consumers" => created_consumers,
          "engine_binary" => binary,
          "phase" => "ready"
        })
      end

    state
  end

  defp start_volume(state, docker) do
    name = state.record["volume_name"]
    runtime = state.runtime

    state =
      put_record(state, %{
        "phase" => "creating-volume",
        "volume_name" => name,
        "volume_created" => false
      })

    case Runtime.cmd(
           runtime,
           docker,
           [
             "volume",
             "create",
             "--label",
             "#{Record.container_label()}=#{state.run_id}",
             name
           ],
           stderr_to_stdout: true
         ) do
      {_output, 0} ->
        put_record(state, %{"volume_created" => true})

      _ ->
        raise PrerequisiteError, reason: "broker volume failed to create"
    end
  end

  defp start_container(state, docker, image) do
    name = state.record["container_name"]
    volume = state.record["volume_name"]

    do_start_container(state, docker, image, name, volume, 3)
  end

  defp do_start_container(_state, _docker, _image, _name, _volume, 0) do
    raise PrerequisiteError, reason: "broker container failed to start"
  end

  defp do_start_container(state, docker, image, name, volume, attempts) do
    runtime = state.runtime
    port = free_port()

    state =
      put_record(state, %{
        "phase" => "creating-container",
        "container_name" => name,
        "container_id" => nil,
        "broker_port" => port
      })

    args =
      [
        "run",
        "--detach",
        "--name",
        name,
        "--label",
        "#{Record.container_label()}=#{state.run_id}",
        "--publish",
        "127.0.0.1:#{port}:4222",
        "--mount",
        "type=volume,source=#{volume},target=/data"
      ] ++
        broker_config_mount(state.broker_config) ++
        [image | broker_command(state.broker_config)]

    case Runtime.cmd(runtime, docker, args, stderr_to_stdout: true) do
      {output, 0} ->
        container_id = String.trim(output)

        put_record(state, %{
          "container_id" => container_id,
          "broker_running" => true,
          "phase" => "broker-started"
        })

      _ ->
        _ = remove_owned_container(state.record, runtime)
        do_start_container(state, docker, image, name, volume, attempts - 1)
    end
  end

  defp broker_config_mount(nil), do: []

  defp broker_config_mount(config) when is_binary(config) do
    ["--mount", "type=bind,source=#{config},target=/nats.conf"]
  end

  defp broker_command(nil), do: ["-js", "-sd", "/data"]
  defp broker_command(config) when is_binary(config), do: ["-c", "/nats.conf", "-sd", "/data"]

  defp start_engine_state(state) do
    runtime = state.runtime

    if is_integer(state.record["engine_pid"]) and
         Runtime.pid_alive?(runtime, state.record["engine_pid"]) do
      state
    else
      # The engine binds its own port, so a port picked by free_port/0 can be
      # taken before it does. Retry a failed start on a fresh port; a pinned
      # address (an engine restart) is tried once because clients hold its URL.
      pinned? = is_binary(state.record["http_addr"])
      attempts = if pinned?, do: 1, else: @engine_start_attempts

      start_engine_attempts(state, attempts, pinned?)
    end
  end

  defp start_engine_attempts(state, attempts_left, pinned?) do
    case start_engine_once(state) do
      {:ok, state} ->
        state

      {:error, _reason, state} when attempts_left > 1 ->
        _ = stop_engine_state(state)
        retry_state = if pinned?, do: state, else: put_record(state, %{"http_addr" => nil})
        start_engine_attempts(retry_state, attempts_left - 1, pinned?)

      {:error, reason, state} ->
        _ = stop_engine_state(state)
        raise PrerequisiteError, reason: reason
    end
  end

  defp start_engine_once(state) do
    runtime = state.runtime
    binary = state.record["engine_binary"]

    http_addr = state.record["http_addr"] || "127.0.0.1:#{free_port()}"
    log_path = state.record_path <> ".engine.log"

    state =
      put_record(state, %{
        "phase" => "starting-engine",
        "http_addr" => http_addr,
        "engine_pid" => nil,
        "engine_pgid" => nil,
        "engine_group_owned" => false,
        "engine_running" => false
      })

    engine_nats_url =
      if state.profile == :existing do
        Broker.redact_url(state.nats_url)
      else
        state.nats_url
      end

    args =
      [
        "connect-serve",
        "--nats-url",
        engine_nats_url,
        "--http-addr",
        http_addr,
        "--partitions",
        "1"
      ] ++ state.engine_args

    log =
      case File.open(log_path, [:append, :binary]) do
        {:ok, io} ->
          io

        {:error, reason} ->
          raise PrerequisiteError, reason: "engine log unavailable: #{inspect(reason)}"
      end

    port =
      try do
        Runtime.open_port(runtime, binary, args, [
          :binary,
          :exit_status,
          :stderr_to_stdout,
          {:cd, @project_root}
        ])
      rescue
        _ ->
          File.close(log)
          raise PrerequisiteError, reason: "engine failed to start"
      end

    pid =
      case Port.info(port, :os_pid) do
        {:os_pid, os_pid} -> os_pid
        _ -> nil
      end

    if is_nil(pid) do
      close_port(port)
      File.close(log)
      raise PrerequisiteError, reason: "engine failed to start"
    end

    pgid = Runtime.process_group(runtime, pid)

    state =
      state
      |> Map.put(:engine_port, port)
      |> Map.put(:engine_log, log)
      |> Map.put(:engine_exit_status, nil)
      |> put_record(%{
        "engine_pid" => pid,
        "engine_pgid" => pgid,
        "engine_group_owned" => pgid == pid,
        "engine_running" => true,
        "phase" => "engine-started"
      })

    wait_for_engine!(state, port, log)
  end

  # The engine prints its banner only after it has bound its own listeners, so
  # unlike a TCP connect it cannot be satisfied by another process on the port.
  defp wait_for_engine!(state, port, log) do
    runtime = state.runtime
    deadline = Runtime.monotonic_ms(runtime) + @engine_start_timeout_ms

    wait_for_engine_loop(state, port, log, deadline, "")
  end

  defp wait_for_engine_loop(state, port, log, deadline, seen) do
    runtime = state.runtime

    receive do
      {^port, {:data, data}} ->
        IO.binwrite(log, data)
        seen = binary_part_tail(seen <> data, @engine_banner_window_bytes)

        if String.contains?(seen, @engine_ready_banner) do
          {:ok, state}
        else
          wait_for_engine_loop(state, port, log, deadline, seen)
        end

      {^port, {:exit_status, status}} ->
        {:error, "engine failed to start: exit status #{status}", state}
    after
      50 ->
        if Runtime.monotonic_ms(runtime) >= deadline do
          {:error, "engine failed to start: HTTP listener did not open", state}
        else
          wait_for_engine_loop(state, port, log, deadline, seen)
        end
    end
  end

  defp binary_part_tail(binary, limit) when byte_size(binary) <= limit, do: binary

  defp binary_part_tail(binary, limit),
    do: binary_part(binary, byte_size(binary) - limit, limit)

  defp stop_engine_state(state) do
    runtime = state.runtime
    pid = state.record["engine_pid"]
    binary = state.record["engine_binary"]
    http_addr = state.record["http_addr"] || ""

    result =
      if is_integer(pid) and Runtime.pid_alive?(runtime, pid) do
        if process_matches?(pid, binary, http_addr, runtime) do
          terminate_engine(pid, state.record["engine_pgid"], binary, http_addr, runtime)
        else
          :ok
        end
      else
        :ok
      end

    close_port(state.engine_port)
    close_log(state.engine_log)

    state =
      state
      |> Map.put(:engine_port, nil)
      |> Map.put(:engine_log, nil)
      |> put_record(%{"engine_running" => false, "phase" => "engine-stopped"})

    case result do
      :ok -> {:ok, state}
      {:error, reason} -> {:error, reason, state}
    end
  end

  defp terminate_engine(pid, pgid, _binary, _http_addr, runtime) do
    pgid = if is_integer(pgid) and pgid > 0, do: pgid, else: pid
    _ = Runtime.signal_group(runtime, pgid, "-TERM")

    case Runtime.wait_until(runtime, @engine_stop_timeout_ms, fn ->
           not Runtime.pid_alive?(runtime, pid)
         end) do
      :ok ->
        :ok

      :timeout ->
        _ = Runtime.signal_group(runtime, pgid, "-KILL")

        case Runtime.wait_until(runtime, @engine_stop_timeout_ms, fn ->
               not Runtime.pid_alive?(runtime, pid)
             end) do
          :ok -> :ok
          :timeout -> {:error, "engine process did not stop"}
        end
    end
  end

  def process_matches?(pid, binary, http_addr, runtime) do
    command = Runtime.process_command(runtime, pid)

    is_binary(binary) and binary != "" and is_binary(http_addr) and http_addr != "" and
      String.contains?(command, binary) and String.contains?(command, "connect-serve") and
      String.contains?(command, http_addr)
  end

  defp stop_recorded_engine(record, runtime) do
    pid = record["engine_pid"]
    binary = record["engine_binary"]
    http_addr = record["http_addr"] || ""

    cond do
      not is_integer(pid) or not Runtime.pid_alive?(runtime, pid) ->
        :ok

      not process_matches?(pid, binary, http_addr, runtime) ->
        :ok

      true ->
        terminate_engine(pid, record["engine_pgid"], binary, http_addr, runtime)
    end
  end

  defp stop_broker_state(state) do
    if state.profile != :disposable do
      {:error, "an existing broker is not owned by the harness", state}
    else
      case owned_container_info(state.record, state.runtime) do
        {:ok, info} ->
          case Runtime.cmd(
                 state.runtime,
                 docker_executable(state.runtime),
                 ["stop", "--time", "1", info["id"]],
                 stderr_to_stdout: true
               ) do
            {_output, 0} ->
              {:ok, put_record(state, %{"broker_running" => false})}

            _ ->
              {:error, "broker container failed to stop", state}
          end

        :not_owner ->
          {:error, "broker container is not owned by this run", state}

        :missing ->
          {:ok, put_record(state, %{"broker_running" => false})}
      end
    end
  end

  defp start_broker_state(state) do
    if state.profile != :disposable do
      {:error, "an existing broker is not owned by the harness", state}
    else
      case owned_container_info(state.record, state.runtime) do
        {:ok, info} ->
          case Runtime.cmd(
                 state.runtime,
                 docker_executable(state.runtime),
                 ["start", info["id"]],
                 stderr_to_stdout: true
               ) do
            {_output, 0} ->
              case Broker.wait_until_ready(
                     state.nats_url,
                     nil,
                     state.runtime,
                     @engine_start_timeout_ms
                   ) do
                :ok -> {:ok, put_record(state, %{"broker_running" => true})}
                {:error, _} -> {:error, "broker container did not become reachable", state}
              end

            _ ->
              {:error, "broker container failed to start", state}
          end

        :not_owner ->
          {:error, "broker container is not owned by this run", state}

        :missing ->
          {:error, "broker container is missing", state}
      end
    end
  end

  defp cleanup(state) do
    if state.closed do
      {:ok, state}
    else
      state = %{state | closed: true}
      latest = Record.read(state.record_path)

      if latest["cleanup_complete"] == true do
        {:ok, reap_and_remove(state)}
      else
        state = %{state | record: Map.merge(state.record, latest)}

        case do_cleanup_steps(state) do
          {:ok, state} ->
            state = mark_cleanup_state(state, true, nil)
            {:ok, reap_and_remove(state)}

          {:error, reason, state} ->
            state = mark_cleanup_state(state, false, reason)
            {:error, reason, state}
        end
      end
    end
  rescue
    error -> {:error, Exception.message(error), state}
  end

  defp do_cleanup_steps(state) do
    with {:ok, state} <- stop_engine_state(state), {:ok, state} <- cleanup_profile(state) do
      {:ok, state}
    end
  end

  defp cleanup_profile(%{profile: :disposable} = state) do
    case remove_owned_container(state.record, state.runtime) do
      :ok ->
        case remove_owned_volume(state.record, state.runtime) do
          :ok -> {:ok, state}
          {:error, reason} -> {:error, reason, state}
        end

      {:error, reason} ->
        {:error, reason, state}
    end
  end

  defp cleanup_profile(%{profile: :existing} = state) do
    cond do
      is_map(state.before_snapshot) ->
        state = discover_created_resources(state)

        final =
          Broker.cleanup_created!(
            state.nats_url,
            state.credentials,
            state.before_snapshot,
            state.created_streams,
            state.created_consumers,
            state.runtime
          )

        if final == state.before_snapshot do
          {:ok, state}
        else
          {:error,
           "existing broker state changed during the run: " <>
             Broker.snapshot_diff(state.before_snapshot, final), state}
        end

      is_binary(state.record["before_digest"]) ->
        case cleanup_existing_from_record(state.record, state.runtime) do
          :ok -> {:ok, state}
          {:error, reason} -> {:error, reason, state}
        end

      true ->
        {:ok, state}
    end
  rescue
    error -> {:error, Exception.message(error), state}
  end

  defp discover_created_resources(state) do
    if state.created_streams == [] and state.created_consumers == [] and
         is_integer(state.record["engine_pid"]) do
      snapshot = Broker.snapshot!(state.nats_url, state.credentials, state.runtime)
      {streams, consumers} = Broker.created_resources(state.before_snapshot, snapshot)

      state
      |> Map.put(:created_streams, streams)
      |> Map.put(:created_consumers, consumers)
      |> put_record(%{"broker_resources" => streams, "broker_consumers" => consumers})
    else
      state
    end
  end

  defp cleanup_record_profile(record, runtime) do
    case record["profile"] do
      "disposable" ->
        with :ok <- remove_owned_container(record, runtime) do
          remove_owned_volume(record, runtime)
        end

      "existing" ->
        cleanup_existing_from_record(record, runtime)

      _ ->
        {:error, "unknown run profile"}
    end
  end

  defp cleanup_existing_from_record(record, runtime) do
    if is_binary(record["before_digest"]) do
      url = record["nats_url"]
      env_url = Runtime.get_env(runtime, "DURABLE_NATS_LIVE_NATS_URL") || url
      credentials_path = Runtime.get_env(runtime, "DURABLE_NATS_LIVE_NATS_CREDS")
      {credentials, _source} = Broker.load_credentials(env_url, credentials_path)
      before_consumers = record["before_consumers"] || %{}

      before =
        %{
          "streams" =>
            Map.new(record["before_streams"] || [], fn name ->
              consumers =
                before_consumers
                |> Map.get(name, [])
                |> Map.new(fn consumer -> {consumer, %{"config" => %{}}} end)

              {name, %{"consumers" => consumers}}
            end)
        }

      created_streams = record["broker_resources"] || []
      created_consumers = record["broker_consumers"] || []

      {record, created_streams, created_consumers} =
        if created_streams == [] and created_consumers == [] and
             is_integer(record["engine_pid"]) and is_binary(record["record_path"]) do
          snapshot = Broker.snapshot!(url, credentials, runtime)
          {streams, consumers} = Broker.created_resources(before, snapshot)

          record =
            Record.update!(record["record_path"], record, %{
              "broker_resources" => streams,
              "broker_consumers" => consumers
            })

          {record, streams, consumers}
        else
          {record, created_streams, created_consumers}
        end

      final =
        Broker.cleanup_created!(
          url,
          credentials,
          before,
          created_streams,
          created_consumers,
          runtime
        )

      if Record.digest(final) == record["before_digest"] do
        :ok
      else
        {:error, "existing broker state changed during the run"}
      end
    else
      {:error, "run record has no broker snapshot"}
    end
  rescue
    error -> {:error, Exception.message(error)}
  end

  defp reap_and_remove(state) do
    state = reap_watchdog(state)

    if state.record_directory_owned do
      File.rm_rf(Path.dirname(state.record_path))
    end

    state
  end

  defp cleanup_after_failed_provision(state) do
    case do_cleanup_steps(state) do
      {:ok, state} ->
        state = mark_cleanup_state(state, true, nil)
        reap_and_remove(state)

      {:error, reason, state} ->
        state = mark_cleanup_state(state, false, reason)
        state
    end
  rescue
    error ->
      _ = mark_cleanup_state(state, false, Exception.message(error))
      state
  end

  defp mark_cleanup_state(state, complete, error) do
    record = Record.mark_cleanup(state.record_path, state.record, complete, error)
    %{state | record: record}
  end

  defp start_watchdog(%{watchdog_port: port} = state) when not is_nil(port), do: state

  defp start_watchdog(state) do
    runtime = state.runtime
    elixir = System.find_executable("elixir")

    if is_nil(elixir) do
      state
    else
      log_path = state.record_path <> ".watchdog.log"

      code_args =
        Enum.flat_map(Runtime.code_paths(runtime), fn path -> ["-pa", to_string(path)] end)

      args =
        code_args ++
          [
            "-e",
            "DurableNats.LiveHarness.Watchdog.main(System.argv())",
            "--",
            state.record_path,
            Integer.to_string(record_parent_pid(state))
          ]

      port = spawn_logged(runtime, elixir, args, log_path)

      pid =
        case Port.info(port, :os_pid) do
          {:os_pid, os_pid} -> os_pid
          _ -> nil
        end

      File.write!(state.record_path <> ".watchdog.pid", "#{pid}\n")

      state
      |> Map.put(:watchdog_port, port)
      |> Map.put(:watchdog_pid, pid)
      |> Map.put(:watchdog_starts, state.watchdog_starts + 1)
      |> put_record(%{"watchdog_pid" => pid})
    end
  end

  defp record_parent_pid(state) do
    state.record["parent_pid"] || String.to_integer(System.pid())
  end

  defp spawn_logged(runtime, executable, args, log_path) do
    script = "log=\"$1\"; shift; exec \"$0\" \"$@\" >>\"$log\" 2>&1"
    shell_args = ["-c", script, executable, log_path | args]

    Runtime.open_port(runtime, "/bin/sh", shell_args, [
      :binary,
      :exit_status,
      :stderr_to_stdout,
      {:cd, @project_root}
    ])
  end

  defp reap_watchdog(%{watchdog_starts: 0} = state), do: state

  defp reap_watchdog(state) do
    case state.watchdog_port do
      nil ->
        state

      port ->
        status =
          receive do
            {^port, {:exit_status, status}} -> status
          after
            @watchdog_exit_timeout_ms -> :timeout
          end

        case status do
          :timeout ->
            if watchdog_matches?(state.watchdog_pid, state.record_path, state.runtime) do
              _ = Runtime.signal_group(state.runtime, state.watchdog_pid, "-KILL")

              case Runtime.wait_until(state.runtime, @watchdog_exit_timeout_ms, fn ->
                     not Runtime.pid_alive?(state.runtime, state.watchdog_pid)
                   end) do
                :ok ->
                  close_port(port)
                  %{state | watchdog_port: nil}

                :timeout ->
                  raise IsolationError, reason: "watchdog did not stop"
              end
            else
              raise IsolationError, reason: "watchdog did not exit"
            end

          status ->
            close_port(port)
            %{state | watchdog_port: nil, watchdog_exit_status: status}
        end
    end
  end

  defp watchdog_matches?(pid, record_path, runtime) when is_integer(pid) do
    command = Runtime.process_command(runtime, pid)

    command != "" and String.contains?(command, "Watchdog.main") and
      String.contains?(command, record_path)
  end

  defp watchdog_matches?(_pid, _record_path, _runtime), do: false

  def remove_owned_container(record, runtime) do
    case owned_container_info(record, runtime) do
      {:ok, info} ->
        case Runtime.cmd(
               runtime,
               docker_executable(runtime),
               ["rm", "-f", info["id"]],
               stderr_to_stdout: true
             ) do
          {_output, 0} -> :ok
          _ -> {:error, "broker container failed to remove"}
        end

      :missing ->
        :ok

      :not_owner ->
        :ok
    end
  end

  def remove_owned_volume(record, runtime) do
    name = record["volume_name"]

    if is_binary(name) and name != "" do
      case owned_volume_info(name, record["run_id"], runtime) do
        {:ok, ^name} ->
          case Runtime.cmd(
                 runtime,
                 docker_executable(runtime),
                 ["volume", "rm", name],
                 stderr_to_stdout: true
               ) do
            {_output, 0} -> :ok
            _ -> {:error, "broker volume failed to remove"}
          end

        :missing ->
          :ok

        :not_owner ->
          :ok
      end
    else
      :ok
    end
  end

  defp owned_container_info(record, runtime) do
    name = record["container_name"]

    if is_binary(name) and name != "" do
      case inspect_container(name, runtime) do
        nil ->
          :missing

        info ->
          name_matches = info["name"] == name
          label_matches = info["label"] == record["run_id"]

          if name_matches and label_matches do
            {:ok, info}
          else
            :not_owner
          end
      end
    else
      :missing
    end
  end

  defp inspect_container(name, runtime) do
    format =
      "{{.Id}}\t{{.Name}}\t{{index .Config.Labels \"" <>
        Record.container_label() <> "\"}}"

    case Runtime.cmd(runtime, docker_executable(runtime), ["inspect", "--format", format, name],
           stderr_to_stdout: true
         ) do
      {output, 0} ->
        case output |> String.trim_trailing("\n") |> String.split("\t") do
          [id, container_name, label] ->
            %{"id" => id, "name" => String.trim_leading(container_name, "/"), "label" => label}

          _ ->
            nil
        end

      _ ->
        nil
    end
  end

  defp owned_volume_info(name, run_id, runtime) do
    format = "{{.Name}}\t{{index .Labels \"" <> Record.container_label() <> "\"}}"

    case Runtime.cmd(
           runtime,
           docker_executable(runtime),
           ["volume", "inspect", "--format", format, name],
           stderr_to_stdout: true
         ) do
      {output, 0} ->
        case output |> String.trim_trailing("\n") |> String.split("\t") do
          [^name, ^run_id] -> {:ok, name}
          [_other_name, _label] -> :not_owner
          _ -> nil
        end

      _ ->
        :missing
    end
  end

  defp engine_from_state(state) do
    %Engine{
      run_id: state.run_id,
      profile: state.profile,
      nats_url: state.nats_url,
      http_url: if(state.record["http_addr"], do: "http://#{state.record["http_addr"]}"),
      http_addr: state.record["http_addr"],
      binary: state.record["engine_binary"],
      record_path: state.record_path,
      container_name: state.record["container_name"],
      nats_port: if(state.nats_url, do: URI.parse(state.nats_url).port),
      harness: self()
    }
  end

  defp put_record(state, changes) do
    record = Record.update!(state.record_path, state.record, changes)
    %{state | record: record}
  end

  defp profile(runtime) do
    case Runtime.get_env(runtime, "DURABLE_NATS_LIVE_NATS_URL") do
      url when url in [nil, ""] -> :disposable
      _ -> :existing
    end
  end

  def engine_binary(runtime) do
    case Runtime.get_env(runtime, "DURABLE_NATS_E2E_BINARY") do
      path when path in [nil, ""] -> @default_binary
      path -> Path.expand(path)
    end
  end

  defp docker_executable(runtime) do
    Runtime.get_env(runtime, "DURABLE_NATS_LIVE_DOCKER") || "docker"
  end

  defp docker_available?(runtime) do
    case Runtime.cmd(
           runtime,
           docker_executable(runtime),
           ["info", "--format", "{{.ServerVersion}}"],
           stderr_to_stdout: true
         ) do
      {_output, 0} -> true
      _ -> false
    end
  rescue
    _ -> false
  end

  defp executable?(path) do
    case File.stat(path) do
      {:ok, %File.Stat{type: :regular, mode: mode}} -> Bitwise.band(mode, 0o111) != 0
      _ -> false
    end
  end

  defp free_port do
    {:ok, socket} = :gen_tcp.listen(0, [:binary, {:ip, {127, 0, 0, 1}}, active: false])
    {:ok, port} = :inet.port(socket)
    :gen_tcp.close(socket)
    port
  end

  def new_run_id(runtime) do
    random = runtime |> Runtime.random_bytes(4) |> Base.encode16(case: :lower)
    time = Runtime.now_ns(runtime) |> Integer.to_string(16) |> String.downcase()
    "#{time}-#{System.pid()}-#{random}"
  end

  defp close_port(nil), do: :ok

  defp close_port(port) when is_port(port) do
    try do
      Port.close(port)
    rescue
      ArgumentError -> :ok
    end

    :ok
  end

  defp close_log(nil), do: :ok

  defp close_log(io) when is_pid(io) do
    if Process.alive?(io), do: File.close(io), else: :ok
  end

  defp close_log(io) do
    try do
      File.close(io)
    rescue
      _ -> :ok
    end
  end
end
