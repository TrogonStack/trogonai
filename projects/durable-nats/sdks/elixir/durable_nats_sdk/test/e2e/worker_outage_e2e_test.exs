defmodule DurableNats.WorkerOutageE2ETest do
  use DurableNats.LiveCase

  test "worker recovers from engine outages while idle and with a task in flight", context do
    %{nats_url: nats_url, http_url: http_url, live_engine: engine} = context
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "e2e-outage-#{suffix}"
    owner = self()
    {:ok, invocations} = Agent.start_link(fn -> 0 end)

    on_exit(fn -> if Process.alive?(invocations), do: Agent.stop(invocations) end)

    workflow =
      fn _ctx, [value] ->
        if value == 7 do
          invocation = Agent.get_and_update(invocations, &{&1 + 1, &1 + 1})
          send(owner, {:outage_handler_started, self(), invocation})

          if invocation == 1 do
            receive do
              :release_handler -> :ok
            after
              30_000 -> :ok
            end
          end
        end

        value * 2
      end

    {:ok, client} =
      DurableNats.Client.connect(nats_url, http_url,
        group: group,
        request_timeout_ms: 500
      )

    on_exit(fn ->
      try do
        DurableNats.Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    {:ok, worker} =
      DurableNats.Worker.start_link(client, %{"outage_workflow" => workflow},
        group: group,
        pid: "outage-#{suffix}",
        ttl: 120_000
      )

    on_exit(fn -> stop_worker(worker) end)

    assert {:ok, 42} = run_workflow(client, group, "before", 21)

    assert wait_until(
             fn -> DurableNats.Worker.readiness(worker) == %{state: :healthy} end,
             30_000
           )

    :ok = DurableNats.LiveHarness.stop_engine(engine)
    force_probe(worker)

    assert wait_until(
             fn ->
               DurableNats.Worker.readiness(worker) ==
                 %{state: :degraded, transport: :request}
             end,
             15_000
           )

    assert Process.alive?(worker)
    :ok = DurableNats.LiveHarness.start_engine(engine)
    force_probe(worker)

    assert wait_until(
             fn -> DurableNats.Worker.readiness(worker) == %{state: :healthy} end,
             30_000
           )

    assert Process.alive?(worker)
    assert {:ok, 42} = run_workflow(client, group, "after-idle", 21)

    {:ok, promise} =
      DurableNats.Client.start_workflow(client, "#{group}-in-flight", "outage_workflow",
        param: DurableNats.Codec.encode([7])
      )

    handle = DurableNats.Handle.new(promise.id, client)

    assert_receive {:outage_handler_started, handler, 1}, 30_000

    :ok = DurableNats.LiveHarness.stop_engine(engine)
    force_probe(worker)

    assert wait_until(
             fn ->
               DurableNats.Worker.readiness(worker) ==
                 %{state: :degraded, transport: :request}
             end,
             15_000
           )

    :ok = DurableNats.LiveHarness.start_engine(engine)
    force_probe(worker)

    assert wait_until(
             fn -> DurableNats.Worker.readiness(worker) == %{state: :healthy} end,
             30_000
           )

    send(handler, :release_handler)

    assert {:ok, settled} = DurableNats.Handle.result(handle, 30_000)
    assert settled.state == "resolved"
    assert DurableNats.Codec.decode(settled.value) == 14
    assert Agent.get(invocations, & &1) == 1
    assert Process.alive?(worker)
    assert DurableNats.Worker.readiness(worker) == %{state: :healthy}
  end

  defp run_workflow(client, group, label, value) do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    workflow_id = "#{group}-#{label}-#{suffix}"

    case DurableNats.Client.start_workflow(client, workflow_id, "outage_workflow",
           param: DurableNats.Codec.encode([value])
         ) do
      {:ok, promise} ->
        case DurableNats.Handle.result(DurableNats.Handle.new(promise.id, client), 30_000) do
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

  defp force_probe(worker) do
    state = :sys.get_state(worker)

    if state.probe_timer do
      Process.cancel_timer(state.probe_timer)
    end

    send(worker, :run_request_probe)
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
