defmodule DurableNats.LiveHarness.Runtime do
  @moduledoc false

  defstruct cmd: nil,
            monotonic_ms: nil,
            sleep_ms: nil,
            pid_alive?: nil,
            process_command: nil,
            random_bytes: nil,
            now_ns: nil,
            temp_dir: nil,
            get_env: nil,
            open_port: nil,
            code_paths: nil,
            cleanup_record: nil,
            remove_dir: nil,
            snapshot_result: nil,
            probe_account: nil

  def cmd(%__MODULE__{} = runtime, executable, args, opts) do
    runner = runtime.cmd || fn exe, argv, cmd_opts -> System.cmd(exe, argv, cmd_opts) end
    runner.(executable, args, opts)
  end

  def monotonic_ms(%__MODULE__{} = runtime) do
    (runtime.monotonic_ms || fn -> System.monotonic_time(:millisecond) end).()
  end

  def sleep_ms(%__MODULE__{} = runtime, milliseconds) do
    (runtime.sleep_ms || fn ms -> Process.sleep(ms) end).(milliseconds)
  end

  def random_bytes(%__MODULE__{} = runtime, count) do
    (runtime.random_bytes || fn size -> :crypto.strong_rand_bytes(size) end).(count)
  end

  def now_ns(%__MODULE__{} = runtime) do
    (runtime.now_ns || fn -> System.system_time(:nanosecond) end).()
  end

  def temp_dir(%__MODULE__{} = runtime) do
    (runtime.temp_dir || fn -> System.tmp_dir!() end).()
  end

  def get_env(%__MODULE__{} = runtime, name) do
    (runtime.get_env || fn key -> System.get_env(key) end).(name)
  end

  def open_port(%__MODULE__{} = runtime, executable, args, opts) do
    opener =
      runtime.open_port ||
        fn exe, argv, port_opts ->
          Port.open({:spawn_executable, exe}, [{:args, argv} | port_opts])
        end

    opener.(executable, args, opts)
  end

  def code_paths(%__MODULE__{} = runtime) do
    (runtime.code_paths || fn -> :code.get_path() end).()
  end

  def cleanup_record(%__MODULE__{} = runtime, record) do
    if runtime.cleanup_record do
      runtime.cleanup_record.(record, runtime)
    else
      DurableNats.LiveHarness.cleanup_from_record(record, runtime)
    end
  end

  def remove_dir(%__MODULE__{} = runtime, path) do
    if runtime.remove_dir do
      runtime.remove_dir.(path)
    else
      File.rm_rf(path)
    end
  end

  def snapshot_result(%__MODULE__{} = runtime, url, credentials) do
    if runtime.snapshot_result do
      runtime.snapshot_result.(url, credentials)
    else
      DurableNats.LiveHarness.Broker.snapshot_result(url, credentials, runtime)
    end
  end

  def probe_account(%__MODULE__{} = runtime, url, credentials, marker) do
    if runtime.probe_account do
      runtime.probe_account.(url, credentials, marker)
    else
      DurableNats.LiveHarness.Broker.probe_account!(url, credentials, marker, runtime)
    end
  end

  def pid_alive?(%__MODULE__{} = runtime, pid) when is_integer(pid) and pid > 0 do
    if runtime.pid_alive? do
      runtime.pid_alive?.(pid)
    else
      case cmd(runtime, "ps", ["-p", Integer.to_string(pid), "-o", "stat="],
             stderr_to_stdout: true
           ) do
        {output, 0} ->
          stat = String.trim(output)
          stat != "" and not String.starts_with?(stat, "Z")

        _ ->
          false
      end
    end
  rescue
    _ -> false
  end

  def pid_alive?(%__MODULE__{}, _pid), do: false

  def process_command(%__MODULE__{} = runtime, pid) do
    if runtime.process_command do
      runtime.process_command.(pid)
    else
      case cmd(runtime, "ps", ["-p", Integer.to_string(pid), "-o", "command="],
             stderr_to_stdout: true
           ) do
        {output, 0} -> String.trim(output)
        _ -> ""
      end
    end
  rescue
    _ -> ""
  end

  def process_group(%__MODULE__{} = runtime, pid) do
    case cmd(runtime, "ps", ["-p", Integer.to_string(pid), "-o", "pgid="], stderr_to_stdout: true) do
      {output, 0} ->
        case Integer.parse(String.trim(output)) do
          {pgid, _} -> pgid
          :error -> pid
        end

      _ ->
        pid
    end
  rescue
    _ -> pid
  end

  def signal_group(%__MODULE__{} = runtime, pgid, signal) when is_integer(pgid) do
    cmd(runtime, "kill", [signal, "--", "-#{pgid}"], stderr_to_stdout: true)
  rescue
    _ -> {"", 1}
  end

  def wait_until(%__MODULE__{} = runtime, timeout_ms, fun) do
    deadline = monotonic_ms(runtime) + timeout_ms
    do_wait_until(runtime, deadline, fun)
  end

  defp do_wait_until(runtime, deadline, fun) do
    if fun.() do
      :ok
    else
      if monotonic_ms(runtime) >= deadline do
        :timeout
      else
        sleep_ms(runtime, 50)
        do_wait_until(runtime, deadline, fun)
      end
    end
  end
end
