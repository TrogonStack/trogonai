defmodule DurableNats.SettleConflictFencingE2ETest do
  use DurableNats.LiveCase, engine_args: ["--task-execution-limit", "1500"]

  import ExUnit.CaptureLog

  @moduletag :e2e

  @execution_limit_ms 1_500
  @heartbeat_interval_ms 1_000

  test "the old owner is fenced at the execution limit and a later acquisition completes once",
       %{nats_url: nats_url, http_url: http_url} do
    test_pid = self()
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "e2e-fencing-#{suffix}"
    workflow_id = "fencing-#{suffix}"

    {:ok, recorder} = Agent.start_link(fn -> [] end)
    {:ok, old_handler_calls} = Agent.start_link(fn -> 0 end)
    {:ok, replacement_calls} = Agent.start_link(fn -> 0 end)
    {:ok, blocker_calls} = Agent.start_link(fn -> 0 end)

    {:ok, base_client} =
      DurableNats.Client.connect(nats_url, http_url,
        group: group,
        request_timeout_ms: 5_000
      )

    old_client = %{
      base_client
      | transport: fn kind, data ->
          Agent.update(recorder, &[{kind, data, System.monotonic_time(:millisecond)} | &1])
          result = DurableNats.Client.raw_request(base_client, kind, data)

          case result do
            {:error, {409, ^kind, _reason}} ->
              send(test_pid, {:conflict, kind, data})

            _ ->
              :ok
          end

          result
        end
    }

    on_exit(fn ->
      try do
        DurableNats.Client.stop(base_client)
      catch
        :exit, _ -> :ok
      end
    end)

    old_handler = fn _ctx, _args ->
      Agent.update(old_handler_calls, &(&1 + 1))
      send(test_pid, {:old_handler_started, self()})
      Process.sleep(@execution_limit_ms * 2)
      :old_value
    end

    blocker_handler = fn _ctx, _args ->
      Agent.update(blocker_calls, &(&1 + 1))
      send(test_pid, {:blocker_started, self()})

      receive do
        :never -> :ok
      end
    end

    {:ok, old_worker} =
      DurableNats.Worker.start_link(
        old_client,
        %{
          "fencing_workflow" => old_handler,
          "blocker_workflow" => blocker_handler
        },
        group: group,
        pid: "old-#{suffix}",
        ttl: 300,
        max_concurrency: 1
      )

    Process.unlink(old_worker)

    on_exit(fn ->
      if Process.alive?(old_worker), do: Process.exit(old_worker, :kill)
    end)

    {:ok, promise} =
      DurableNats.Client.start_workflow(base_client, workflow_id, "fencing_workflow")

    assert_receive {:old_handler_started, _handler_pid}, 10_000

    blocker_id = "blocker-#{suffix}"

    {:ok, _blocker_promise} =
      DurableNats.Client.start_workflow(base_client, blocker_id, "blocker_workflow")

    wait_until(fn -> pending_deliveries(old_worker) == 1 end, 2_000)
    wait_until(fn -> pending_deliveries(old_worker) == 2 end, 3_000)

    log =
      capture_log(fn ->
        assert_receive {:conflict, "task.fulfill", conflict_data}, 10_000
        assert_receive {:blocker_started, _blocker_pid}, 5_000
        Process.sleep(200)
        send(test_pid, {:conflict_data, conflict_data})
      end)

    assert_receive {:conflict_data, conflict_data}
    assert conflict_data["version"] == 1
    assert log =~ "task owned by another worker"
    assert log =~ "task_id=#{workflow_id}"

    assert Agent.get(old_handler_calls, & &1) == 1
    assert Agent.get(blocker_calls, & &1) == 1

    requests_at_conflict = Agent.get(recorder, &length/1)

    fenced_at_conflict =
      recorder
      |> Agent.get(&Enum.reverse/1)
      |> Enum.take(requests_at_conflict)
      |> Enum.filter(&targets_task?(&1, workflow_id))

    fenced_heartbeats_at_conflict =
      Enum.count(fenced_at_conflict, fn {kind, _data, _at} -> kind == "task.heartbeat" end)

    assert fenced_heartbeats_at_conflict >= 1

    Process.sleep(@heartbeat_interval_ms + 500)

    fenced_requests =
      recorder
      |> Agent.get(&Enum.reverse/1)
      |> Enum.filter(&targets_task?(&1, workflow_id))

    assert Enum.count(fenced_requests, fn {kind, _data, _at} -> kind == "task.heartbeat" end) ==
             fenced_heartbeats_at_conflict

    assert Enum.count(fenced_requests, fn {kind, _data, _at} -> kind == "task.fulfill" end) == 1

    refute Enum.any?(fenced_requests, fn {kind, _data, _at} ->
             kind in ["task.release", "task.suspend", "task.halt"]
           end)

    assert Agent.get(old_handler_calls, & &1) == 1

    Process.exit(old_worker, :kill)

    replacement = fn _ctx, _args ->
      Agent.update(replacement_calls, &(&1 + 1))
      "completed-by-replacement"
    end

    {:ok, replacement_worker} =
      DurableNats.Worker.start_link(
        base_client,
        %{
          "fencing_workflow" => replacement,
          "blocker_workflow" => fn _ctx, _args -> :blocker_done end
        },
        group: group,
        pid: "replacement-#{suffix}",
        ttl: 1_000
      )

    on_exit(fn -> stop_worker(replacement_worker) end)

    handle = DurableNats.Handle.new(promise.id, base_client)
    assert {:ok, settled} = DurableNats.Handle.result(handle, 30_000)
    assert settled.state == "resolved"
    assert DurableNats.Codec.decode(settled.value) == "completed-by-replacement"

    assert Agent.get(replacement_calls, & &1) == 1
    assert Agent.get(old_handler_calls, & &1) == 1
    assert Agent.get(blocker_calls, & &1) == 1
    assert task_state(base_client, workflow_id) == "fulfilled"

    assert {:ok, response} =
             DurableNats.Client.raw_request(base_client, "task.get", %{"id" => workflow_id})

    assert response.data.task.version == 2
  end

  defp pending_deliveries(worker) do
    worker
    |> :sys.get_state()
    |> Map.get(:pending, :queue.new())
    |> :queue.len()
  end

  defp targets_task?({kind, data, _at}, task_id) do
    cond do
      kind == "task.heartbeat" ->
        data
        |> Map.get("tasks", [])
        |> Enum.any?(fn task -> task["id"] == task_id end)

      kind in [
        "task.acquire",
        "task.fence",
        "task.fulfill",
        "task.release",
        "task.suspend",
        "task.halt"
      ] ->
        data["id"] == task_id

      true ->
        false
    end
  end

  defp wait_until(fun, timeout_ms) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_until(fun, deadline)
  end

  defp do_wait_until(fun, deadline) do
    cond do
      fun.() ->
        :ok

      System.monotonic_time(:millisecond) >= deadline ->
        flunk("condition was not met before the deadline")

      true ->
        Process.sleep(20)
        do_wait_until(fun, deadline)
    end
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
      {:ok, response} -> get_in(response.data, [:task, :state])
      {:error, _} -> nil
    end
  end
end
