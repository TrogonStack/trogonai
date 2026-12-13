defmodule DurableNats.WorkerReadinessE2ETest do
  use DurableNats.LiveCase

  test "a worker resubscribes after NATS restarts and completes a workflow on the same process",
       %{nats_url: nats_url, http_url: http_url, live_engine: engine} do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "e2e-readiness-#{suffix}"

    {:ok, client} = DurableNats.Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        DurableNats.Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    workflow = fn _ctx, [value] -> value * 2 end

    {:ok, worker} =
      DurableNats.Worker.start_link(client, %{"readiness_workflow" => workflow},
        group: group,
        pid: "readiness-#{suffix}"
      )

    on_exit(fn -> stop_worker(worker) end)

    assert {:ok, _} = run_workflow(client, group, "before", 21)

    assert wait_until(
             fn -> DurableNats.Worker.readiness(worker) == %{state: :healthy} end,
             30_000
           )

    :ok = DurableNats.LiveHarness.stop_broker(engine)

    assert wait_until(
             fn ->
               DurableNats.Worker.readiness(worker) ==
                 %{state: :degraded, transport: :delivery}
             end,
             30_000
           )

    :ok = DurableNats.LiveHarness.start_broker(engine)

    assert wait_until(
             fn -> DurableNats.Worker.readiness(worker) == %{state: :healthy} end,
             60_000
           )

    assert wait_until(
             fn -> match?({:ok, _}, DurableNats.Client.engine_info(client)) end,
             30_000
           )

    assert {:ok, 42} = run_workflow(client, group, "after", 21)
    assert DurableNats.Worker.readiness(worker) == %{state: :healthy}
  end

  defp run_workflow(client, group, label, value) do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    workflow_id = "#{group}-#{label}-#{suffix}"

    case DurableNats.Client.start_workflow(client, workflow_id, "readiness_workflow",
           param: DurableNats.Codec.encode([value])
         ) do
      {:ok, promise} ->
        handle = DurableNats.Handle.new(promise.id, client)

        case DurableNats.Handle.result(handle, 60_000) do
          {:ok, %{state: "resolved", value: encoded}} ->
            {:ok, DurableNats.Codec.decode(encoded)}

          {:ok, other} ->
            {:error, other}

          {:error, reason} ->
            {:error, reason}
        end

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp stop_worker(worker) do
    if Process.alive?(worker) do
      try do
        DurableNats.Worker.stop(worker, 5_000)
      catch
        :exit, _ -> :ok
      end
    end

    :ok
  end

  defp wait_until(fun, timeout_ms) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_until(fun, deadline)
  end

  defp do_wait_until(fun, deadline) do
    cond do
      fun.() ->
        true

      System.monotonic_time(:millisecond) >= deadline ->
        false

      true ->
        Process.sleep(100)
        do_wait_until(fun, deadline)
    end
  end
end
