defmodule DurableNats.WorkflowE2ETest do
  use DurableNats.LiveCase

  test "two-step workflow with sleep completes and returns computed value",
       %{nats_url: nats_url, http_url: http_url} do
    {:ok, client} =
      DurableNats.Client.connect(nats_url, http_url, group: "e2e-test")

    on_exit(fn ->
      try do
        DurableNats.Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    step_a = fn _ctx, args ->
      [x] = args
      x * 2
    end

    step_b = fn _ctx, args ->
      [x] = args
      x + 10
    end

    workflow = fn ctx, args ->
      [input] = args
      {:ok, a} = DurableNats.Context.run(ctx, "step_a", [input])
      {:ok, _} = DurableNats.Context.sleep(ctx, 200)
      {:ok, b} = DurableNats.Context.run(ctx, "step_b", [a])
      b
    end

    functions = %{
      "step_a" => step_a,
      "step_b" => step_b,
      "e2e_workflow" => workflow
    }

    {:ok, _worker} =
      DurableNats.Worker.start_link(client, functions, group: "e2e-test")

    workflow_id = "e2e-test-#{:crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)}"
    encoded_args = DurableNats.Codec.encode([5])

    {:ok, promise} =
      DurableNats.Client.start_workflow(client, workflow_id, "e2e_workflow", param: encoded_args)

    handle = DurableNats.Handle.new(promise.id, client)

    {:ok, settled} = DurableNats.Handle.result(handle, 30_000)

    assert settled.state == "resolved"
    result = DurableNats.Codec.decode(settled.value)
    assert result == 20
  end

  test "engine discovery agrees over Connect and NATS and admits a gated worker",
       %{nats_url: nats_url, http_url: http_url} do
    {:ok, client} = DurableNats.Client.connect(nats_url, http_url, group: "e2e-discovery")

    on_exit(fn ->
      try do
        DurableNats.Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    assert {:ok, connect_info} = DurableNats.Client.engine_info(client)
    assert {:ok, nats_info} = DurableNats.Client.engine_info(client, transport: :nats)

    assert connect_info == nats_info
    assert connect_info.scope == DurableNats.EngineInfo.scope()
    assert MapSet.member?(connect_info.capabilities, DurableNats.EngineInfo.capability())

    workflow = fn _ctx, [value] -> value * 2 end

    assert {:ok, worker} =
             DurableNats.Worker.start_link(
               client,
               %{"discovery_workflow" => workflow},
               required_capabilities: [DurableNats.EngineInfo.capability()],
               optional_capabilities: ["engine.recovery.v1"],
               discovery_transport: :nats
             )

    assert DurableNats.Worker.engine_info(worker).instance_id == connect_info.instance_id

    workflow_id = "e2e-discovery-#{:crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)}"

    assert {:ok, promise} =
             DurableNats.Client.start_workflow(client, workflow_id, "discovery_workflow",
               param: DurableNats.Codec.encode([21])
             )

    assert {:ok, settled} =
             DurableNats.Handle.result(DurableNats.Handle.new(promise.id, client), 30_000)

    assert settled.state == "resolved"
    assert DurableNats.Codec.decode(settled.value) == 42
  end

  test "a refused inner action of a successful task.fence reply is raised as a request error",
       %{nats_url: nats_url, http_url: http_url} do
    {:ok, client} = DurableNats.Client.connect(nats_url, http_url, group: "e2e-inner")

    on_exit(fn ->
      try do
        DurableNats.Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    workflow = fn ctx, _args ->
      %{task_id: task_id, task_version: version} = Agent.get(ctx, & &1)

      missing = %{
        "id" => "#{task_id}/0",
        "state" => "pending",
        "param" => %{},
        "value" => %{},
        "tags" => %{"workflow:fn" => DurableNats.Registry.now_name()},
        "timeoutAt" => 9_223_372_036_854_775_807,
        "createdAt" => 0
      }

      {:ok, probe} =
        DurableNats.Context.start_link(task_id, version, [missing], client, "nats://none")

      try do
        DurableNats.Context.now(probe)
        :accepted
      rescue
        e in DurableNats.RequestError -> elem(e.reason, 0)
      end
    end

    {:ok, _worker} =
      DurableNats.Worker.start_link(client, %{"inner_workflow" => workflow}, group: "e2e-inner")

    workflow_id = "e2e-inner-#{:crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)}"

    {:ok, promise} = DurableNats.Client.start_workflow(client, workflow_id, "inner_workflow")

    {:ok, settled} =
      DurableNats.Handle.result(DurableNats.Handle.new(promise.id, client), 30_000)

    assert settled.state == "resolved"
    assert DurableNats.Codec.decode(settled.value) == 404
  end

  test "approval settled while no worker is running resumes on a replacement worker",
       %{nats_url: nats_url, http_url: http_url} do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "e2e-approval-#{suffix}"
    workflow_id = "order-#{suffix}"
    approval_id = "#{workflow_id}/approval"

    {:ok, client} = DurableNats.Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        DurableNats.Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    workflow = fn ctx, [wait_id] ->
      case DurableNats.Context.external(ctx, wait_id) do
        {:ok, %{"approved_by" => approved_by}} ->
          %{"status" => "approved", "approved_by" => approved_by}

        {:error, error} ->
          raise error
      end
    end

    functions = %{"approval_workflow" => workflow}

    {:ok, worker_a} =
      DurableNats.Worker.start_link(client, functions, group: group, pid: "worker-a-#{suffix}")

    on_exit(fn -> stop_worker(worker_a) end)

    {:ok, promise} =
      DurableNats.Client.start_workflow(client, workflow_id, "approval_workflow",
        param: DurableNats.Codec.encode([approval_id])
      )

    assert wait_until(fn -> task_state(client, workflow_id) == "suspended" end, 15_000)
    :ok = DurableNats.Worker.stop(worker_a)

    assert {:ok, approval} =
             DurableNats.Client.resolve_external(client, approval_id, %{
               approved_by: "release-manager"
             })

    assert approval.state == "resolved"
    assert {:ok, %{state: "pending"}} = DurableNats.Client.get_workflow(client, workflow_id)

    {:ok, worker_b} =
      DurableNats.Worker.start_link(client, functions, group: group, pid: "worker-b-#{suffix}")

    on_exit(fn -> stop_worker(worker_b) end)

    handle = DurableNats.Handle.new(promise.id, client)
    assert {:ok, settled} = DurableNats.Handle.result(handle, 30_000)
    assert settled.state == "resolved"

    assert DurableNats.Codec.decode(settled.value) == %{
             "status" => "approved",
             "approved_by" => "release-manager"
           }
  end

  test "a replacement worker completes a task after the first worker exits abruptly",
       %{nats_url: nats_url, http_url: http_url} do
    test_pid = self()
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "e2e-takeover-#{suffix}"
    workflow_id = "takeover-#{suffix}"

    {:ok, client} = DurableNats.Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        DurableNats.Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    blocked = fn _ctx, _args ->
      send(test_pid, {:victim_handler_started, self()})

      receive do
        :unreachable -> :ok
      end
    end

    {:ok, first_worker} =
      DurableNats.Worker.start_link(
        client,
        %{"takeover_workflow" => blocked},
        group: group,
        pid: "victim-#{suffix}",
        ttl: 5_000
      )

    Process.unlink(first_worker)

    on_exit(fn ->
      if Process.alive?(first_worker), do: Process.exit(first_worker, :kill)
    end)

    {:ok, promise} =
      DurableNats.Client.start_workflow(client, workflow_id, "takeover_workflow")

    assert_receive {:victim_handler_started, victim_handler}, 10_000
    victim_monitor = Process.monitor(victim_handler)
    assert task_state(client, workflow_id) == "acquired"

    replacement = fn _ctx, _args -> "completed-by-replacement" end

    {:ok, replacement_worker} =
      DurableNats.Worker.start_link(
        client,
        %{"takeover_workflow" => replacement},
        group: group,
        pid: "replacement-#{suffix}",
        ttl: 5_000
      )

    on_exit(fn -> stop_worker(replacement_worker) end)

    Process.exit(first_worker, :kill)

    assert_receive {:DOWN, ^victim_monitor, :process, ^victim_handler, _reason}, 5_000

    handle = DurableNats.Handle.new(promise.id, client)
    assert {:ok, settled} = DurableNats.Handle.result(handle, 30_000)
    assert settled.state == "resolved"
    assert DurableNats.Codec.decode(settled.value) == "completed-by-replacement"
    assert task_state(client, workflow_id) == "fulfilled"
  end

  test "a replacement worker continues the run-wide application retry budget",
       %{nats_url: nats_url, http_url: http_url} do
    test_pid = self()
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "e2e-retry-#{suffix}"
    workflow_id = "retry-#{suffix}"

    {:ok, client} = DurableNats.Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        DurableNats.Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    {:ok, victim_seen} = Agent.start_link(fn -> [] end)
    {:ok, replacement_seen} = Agent.start_link(fn -> [] end)

    victim = fn ctx, _args ->
      attempt = DurableNats.Context.retry_attempt(ctx)
      Agent.update(victim_seen, &[attempt | &1])
      if attempt < 2, do: raise("application failure")

      send(test_pid, {:victim_blocked, self()})

      receive do
        :unreachable -> :ok
      end
    end

    retry = DurableNats.RetryPolicy.constant(max_attempts: 3, delay_ms: 10)

    {:ok, first_worker} =
      DurableNats.Worker.start_link(
        client,
        %{"flaky" => {victim, retry: retry}},
        group: group,
        pid: "victim-#{suffix}",
        ttl: 1_000
      )

    Process.unlink(first_worker)

    on_exit(fn ->
      if Process.alive?(first_worker), do: Process.exit(first_worker, :kill)
    end)

    {:ok, promise} =
      DurableNats.Client.start_workflow(client, workflow_id, "flaky")

    assert_receive {:victim_blocked, victim_handler}, 20_000
    victim_monitor = Process.monitor(victim_handler)
    assert task_state(client, workflow_id) == "acquired"

    Process.exit(first_worker, :kill)
    assert_receive {:DOWN, ^victim_monitor, :process, ^victim_handler, _reason}, 5_000

    replacement = fn ctx, _args ->
      attempt = DurableNats.Context.retry_attempt(ctx)
      Agent.update(replacement_seen, &[attempt | &1])
      if attempt < 2, do: raise("application failure"), else: "done"
    end

    {:ok, replacement_worker} =
      DurableNats.Worker.start_link(
        client,
        %{"flaky" => {replacement, retry: retry}},
        group: group,
        pid: "replacement-#{suffix}",
        ttl: 1_000
      )

    on_exit(fn -> stop_worker(replacement_worker) end)

    handle = DurableNats.Handle.new(promise.id, client)
    assert {:ok, settled} = DurableNats.Handle.result(handle, 30_000)
    assert settled.state == "resolved"
    assert DurableNats.Codec.decode(settled.value) == "done"

    assert Enum.reverse(Agent.get(victim_seen, & &1)) == [0, 1, 2]
    assert Enum.reverse(Agent.get(replacement_seen, & &1)) == [2]
  end

  defp stop_worker(worker) do
    if Process.alive?(worker) do
      try do
        DurableNats.Worker.stop(worker, 1_000)
      catch
        :exit, _ -> :ok
      end
    end

    :ok
  end

  defp task_state(client, task_id) do
    case DurableNats.Client.raw_request(client, "task.get", %{"id" => task_id}) do
      {:ok, resp} -> get_in(resp.data, [:task, :state])
      {:error, _} -> nil
    end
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
        Process.sleep(200)
        do_wait_until(fun, deadline)
    end
  end
end
