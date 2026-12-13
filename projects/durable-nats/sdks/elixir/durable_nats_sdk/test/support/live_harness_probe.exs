ExUnit.start()

defmodule DurableNats.LiveHarnessProbe do
  use ExUnit.Case, async: false

  setup_all do
    case DurableNats.LiveHarness.start() do
      {:ok, engine} ->
        on_exit(fn ->
          try do
            DurableNats.LiveHarness.close!(engine)
          after
            DurableNats.LiveHarness.stop(engine)
          end
        end)

        {:ok, engine: engine}

      {:skip, reason} ->
        raise reason
    end
  end

  if System.get_env("DURABLE_NATS_LIVE_PROBE_MODE") == "fail" do
    test "fails after start", %{engine: engine} do
      write_ready(engine)
      flunk("deliberate failure")
    end
  else
    test "hangs after start", %{engine: engine} do
      write_ready(engine)
      Process.sleep(:infinity)
    end
  end

  defp write_ready(engine) do
    output = System.fetch_env!("DURABLE_NATS_LIVE_PROBE_OUT")

    payload = %{
      "vm_pid" => String.to_integer(System.pid()),
      "record_path" => engine.record_path,
      "record" => DurableNats.LiveHarness.record(engine)
    }

    File.write!(output, Jason.encode!(payload))
  end
end
