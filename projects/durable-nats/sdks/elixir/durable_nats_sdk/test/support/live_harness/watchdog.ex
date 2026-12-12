defmodule DurableNats.LiveHarness.Watchdog do
  @moduledoc false

  alias DurableNats.LiveHarness.Record
  alias DurableNats.LiveHarness.Runtime

  def main(argv) do
    case argv do
      [record_path, parent_text] ->
        case Integer.parse(parent_text) do
          {parent_pid, ""} ->
            case run(record_path, parent_pid, %Runtime{}) do
              :ok -> System.halt(0)
              {:error, _reason} -> System.halt(1)
            end

          _ ->
            System.halt(2)
        end

      _ ->
        System.halt(2)
    end
  end

  def run(record_path, parent_pid, %Runtime{} = runtime) do
    record = Record.read(record_path)

    cond do
      record["cleanup_complete"] == true ->
        :ok

      Runtime.pid_alive?(runtime, parent_pid) ->
        Runtime.sleep_ms(runtime, DurableNats.LiveHarness.watchdog_poll_ms())
        run(record_path, parent_pid, runtime)

      true ->
        cleanup(record_path, record, runtime)
    end
  end

  def cleanup(record_path, record, %Runtime{} = runtime) do
    result =
      try do
        Runtime.cleanup_record(runtime, record)
      rescue
        error -> {:error, Exception.message(error)}
      end

    case result do
      :ok ->
        _record = Record.mark_cleanup(record_path, record, true, nil)

        if record["record_directory_owned"] == true do
          Runtime.remove_dir(runtime, Path.dirname(record_path))
        end

        :ok

      {:error, reason} ->
        _record = Record.mark_cleanup(record_path, record, false, reason)
        {:error, reason}

      other ->
        _record = Record.mark_cleanup(record_path, record, false, inspect(other))
        {:error, inspect(other)}
    end
  end
end
