defmodule DurableNats.LiveHarness.Record do
  @moduledoc false

  alias DurableNats.LiveHarness.Runtime

  @container_label "durable-elixir-live-run"

  def container_label, do: @container_label

  def container_name(run_id), do: "durable-elixir-live-#{run_id}"

  def volume_name(run_id), do: "durable-elixir-live-data-#{run_id}"

  def path_for(run_id, %Runtime{} = runtime) do
    case Runtime.get_env(runtime, "DURABLE_NATS_LIVE_RECORD") do
      configured when configured in [nil, ""] ->
        directory = Path.join(Runtime.temp_dir(runtime), "durable-elixir-live-#{run_id}")
        File.mkdir_p!(directory)
        {Path.join(directory, "#{run_id}.json"), true}

      configured ->
        if File.dir?(configured) do
          {Path.join(configured, "#{run_id}.json"), false}
        else
          File.mkdir_p!(Path.dirname(configured))
          {configured, false}
        end
    end
  end

  def new(run_id, profile, binary, record_directory_owned, %Runtime{} = runtime) do
    disposable = profile == :disposable

    %{
      "run_id" => run_id,
      "profile" => Atom.to_string(profile),
      "parent_pid" => String.to_integer(System.pid()),
      "created_at_ns" => Runtime.now_ns(runtime),
      "container_name" => if(disposable, do: container_name(run_id), else: nil),
      "container_id" => nil,
      "volume_name" => if(disposable, do: volume_name(run_id), else: nil),
      "volume_created" => false,
      "engine_binary" => binary,
      "engine_pid" => nil,
      "engine_pgid" => nil,
      "engine_group_owned" => false,
      "engine_exit_status" => nil,
      "http_addr" => nil,
      "nats_url" => nil,
      "credentials_source" => nil,
      "before_streams" => [],
      "before_consumers" => %{},
      "before_digest" => nil,
      "broker_resources" => [],
      "broker_consumers" => [],
      "phase" => "new",
      "cleanup_complete" => false,
      "cleanup_attempts" => 0,
      "cleanup_error" => nil,
      "record_directory_owned" => record_directory_owned
    }
  end

  def write!(path, record) when is_binary(path) and is_map(record) do
    temporary = path <> ".tmp"
    File.write!(temporary, Jason.encode!(record))
    File.chmod!(temporary, 0o600)
    File.rename!(temporary, path)
    record
  end

  def read(path) when is_binary(path) do
    case File.read(path) do
      {:ok, contents} ->
        case Jason.decode(contents) do
          {:ok, record} when is_map(record) -> record
          _ -> %{}
        end

      {:error, _} ->
        %{}
    end
  end

  def update!(path, record, changes) when is_map(changes) do
    updated = Map.merge(record, changes)
    write!(path, updated)
  end

  def digest(snapshot) when is_map(snapshot) do
    :crypto.hash(:sha256, :erlang.term_to_binary(snapshot, [:deterministic]))
    |> Base.encode16(case: :lower)
  end

  def mark_cleanup(path, record, complete, error) do
    record =
      record
      |> Map.put("cleanup_attempts", (record["cleanup_attempts"] || 0) + 1)
      |> Map.put("cleanup_complete", complete)
      |> Map.put("cleanup_error", error)
      |> Map.put("phase", if(complete, do: "cleaned", else: "cleanup-failed"))

    write!(path, record)
  end
end
