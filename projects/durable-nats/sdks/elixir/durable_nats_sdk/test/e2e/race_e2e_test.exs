defmodule DurableNats.RaceE2ETest do
  use DurableNats.LiveCase, engine_args: ["--retry-ttl", "500", "--debug"]

  alias DurableNats.{
    Client,
    Codec,
    Context,
    EngineIncompatibleError,
    ExternalWait,
    Handle,
    Journal,
    NatsTransport,
    Race,
    Replay,
    TransientError
  }

  @capability "promise.settlement_sequence.v1"

  setup %{nats_url: nats_url, http_url: http_url} do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "race-e2e-#{suffix}"

    {:ok, client} = Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    %{client: client, group: group, suffix: suffix}
  end

  defp start_worker(client, functions, group, suffix) do
    {:ok, worker} =
      DurableNats.Worker.start_link(client, functions, group: group, pid: "worker-#{suffix}")

    worker
  end

  defp stop_worker(worker) do
    if Process.alive?(worker) do
      try do
        DurableNats.Worker.stop(worker, 2_000)
      catch
        :exit, _ -> :ok
      end
    end

    :ok
  end

  defp task_state(client, task_id) do
    case Client.raw_request(client, "task.get", %{"id" => task_id}) do
      {:ok, resp} -> get_in(resp.data, [:task, :state])
      {:error, _} -> nil
    end
  end

  defp wait_until(fun, timeout_ms \\ 15_000) do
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

  # Requests carry no time of their own; only an explicit tick moves the
  # engine's work to a chosen instant.
  defp tick(client, time) do
    {:ok, _} = NatsTransport.request(client, "debug.tick", %{"time" => time}, 5_000)
  end

  defp resolve_external_at(client, id, value, time) do
    tick(client, time)

    NatsTransport.request(
      client,
      "promise.settle",
      %{"id" => id, "state" => "resolved", "value" => Codec.encode(value)},
      5_000
    )
  end

  defp debug_get(client, id, time) do
    tick(client, time)
    NatsTransport.request(client, "promise.get", %{"id" => id}, 5_000)
  end

  defp future_timeout(milliseconds \\ 120_000) do
    System.system_time(:millisecond) + milliseconds
  end

  defp race_workflow(_first, _second) do
    fn ctx, [first_id, second_id] ->
      case Context.race(ctx, [
             {:external, first_id, timeout_at: future_timeout()},
             {:external, second_id, timeout_at: future_timeout()}
           ]) do
        {:ok, result} -> %{"index" => result.index, "value" => result.value}
        {:error, error} -> %{"error" => inspect(error)}
      end
    end
  end

  test "the first settlement wins when replay reads another branch first", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    workflow_id = "race-reversed-#{suffix}"
    gate_id = "gate-#{suffix}"
    approval_id = "approval-#{suffix}"

    functions = %{
      "gated" => fn ctx, [id] ->
        case Context.external(ctx, id, timeout_at: future_timeout()) do
          {:ok, value} -> %{"value" => value}
          {:error, error} -> raise error
        end
      end,
      "race_workflow" => fn ctx, [approval, gate] ->
        case Context.race(ctx, [
               {:run, "gated", [gate]},
               {:external, approval, timeout_at: future_timeout()}
             ]) do
          {:ok, result} -> %{"index" => result.index, "value" => result.value}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    worker = start_worker(client, functions, group, suffix)
    on_exit(fn -> stop_worker(worker) end)

    {:ok, _} =
      Client.start_workflow(client, workflow_id, "race_workflow",
        param: Codec.encode([approval_id, gate_id])
      )

    assert wait_until(fn ->
             task_state(client, workflow_id) == "suspended" and
               task_state(client, "#{workflow_id}/1") == "suspended"
           end)

    :ok = stop_worker(worker)

    {:ok, _} = Client.resolve_external(client, approval_id, "external")
    {:ok, _} = Client.resolve_external(client, gate_id, "child")

    replacement = start_worker(client, functions, group, suffix <> "-b")
    on_exit(fn -> stop_worker(replacement) end)

    assert {:ok, settled} =
             Handle.result(Handle.new(workflow_id, client), 30_000)

    assert settled.state == "resolved"
    assert Codec.decode(settled.value) == %{"index" => 1, "value" => "external"}

    assert {:ok, choice} = Client.get_promise(client, "#{workflow_id}/0")

    assert Codec.decode(choice.value) == %{
             "v" => 1,
             "index" => 1,
             "promiseId" => approval_id,
             "externalIds" => [approval_id]
           }

    assert {:ok, child} = Client.get_promise(client, "#{workflow_id}/1")
    assert child.state == "resolved"
    assert {:error, {404, _, _}} = Client.get_promise(client, "#{workflow_id}/2")

    assert {:ok, report} = Replay.replay(client, functions, workflow_id)
    assert {:completed, _value, true} = report.outcome
  end

  test "branches already settled when the workflow starts keep settlement order", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    workflow_id = "race-pre-settled-#{suffix}"
    first = "first-#{suffix}"
    second = "second-#{suffix}"

    {:ok, _} = Client.resolve_external(client, second, "second")
    {:ok, _} = Client.resolve_external(client, first, "first")

    functions = %{"race_workflow" => race_workflow(first, second)}
    worker = start_worker(client, functions, group, suffix)
    on_exit(fn -> stop_worker(worker) end)

    {:ok, _} =
      Client.start_workflow(client, workflow_id, "race_workflow",
        param: Codec.encode([first, second])
      )

    assert {:ok, settled} = Handle.result(Handle.new(workflow_id, client), 30_000)
    assert settled.state == "resolved"
    assert Codec.decode(settled.value) == %{"index" => 1, "value" => "second"}

    assert {:ok, choice} = Client.get_promise(client, "#{workflow_id}/0")
    assert Codec.decode(choice.value)["promiseId"] == second

    assert {:ok, report} = Replay.replay(client, functions, workflow_id)
    assert {:completed, _value, true} = report.outcome
  end

  test "a rejected branch wins with its stored typed reason", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    workflow_id = "race-rejected-#{suffix}"
    first = "first-#{suffix}"
    second = "second-#{suffix}"

    functions = %{
      "race_workflow" => fn ctx, [first_id, second_id] ->
        case Context.race(ctx, [
               {:external, first_id, timeout_at: future_timeout()},
               {:external, second_id, timeout_at: future_timeout()}
             ]) do
          {:ok, result} ->
            %{"resolved" => result.value}

          {:error, %ExternalWait.RejectedError{} = error} ->
            %{"state" => error.state, "reason" => error.reason}
        end
      end
    }

    worker = start_worker(client, functions, group, suffix)
    on_exit(fn -> stop_worker(worker) end)

    {:ok, _} =
      Client.start_workflow(client, workflow_id, "race_workflow",
        param: Codec.encode([first, second])
      )

    assert wait_until(fn -> task_state(client, workflow_id) == "suspended" end)
    :ok = stop_worker(worker)

    {:ok, _} = Client.reject_external(client, first, "denied")
    {:ok, _} = Client.resolve_external(client, second, "approved")

    replacement = start_worker(client, functions, group, suffix <> "-b")
    on_exit(fn -> stop_worker(replacement) end)

    assert {:ok, settled} = Handle.result(Handle.new(workflow_id, client), 30_000)
    assert Codec.decode(settled.value) == %{"state" => "rejected", "reason" => "denied"}

    assert {:ok, choice} = Client.get_promise(client, "#{workflow_id}/0")
    assert Codec.decode(choice.value)["index"] == 0

    assert {:ok, report} = Replay.replay(client, functions, workflow_id)
    assert {:completed, _value, true} = report.outcome
  end

  test "approval one millisecond before the deadline wins and the timer is cleaned up", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    workflow_id = "wait-before-#{suffix}"
    approval_id = "approval-#{suffix}"
    deadline = System.system_time(:millisecond) + 60_000

    functions = %{
      "wait_workflow" => fn ctx, [id] ->
        case Context.wait_for(ctx, id, timeout_at: deadline) do
          {:ok, {:resolved, value}} -> %{"outcome" => "resolved", "value" => value}
          {:ok, :timed_out} -> %{"outcome" => "timed_out"}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    worker = start_worker(client, functions, group, suffix)
    on_exit(fn -> stop_worker(worker) end)

    {:ok, _} =
      Client.start_workflow(client, workflow_id, "wait_workflow",
        param: Codec.encode([approval_id])
      )

    assert wait_until(fn -> task_state(client, workflow_id) == "suspended" end)
    :ok = stop_worker(worker)

    replacement = start_worker(client, functions, group, suffix <> "-b")
    on_exit(fn -> stop_worker(replacement) end)

    assert {:ok, _} = resolve_external_at(client, approval_id, "approved", deadline - 1)

    assert {:ok, settled} = Handle.result(Handle.new(workflow_id, client), 30_000)
    assert Codec.decode(settled.value) == %{"outcome" => "resolved", "value" => "approved"}

    assert {:ok, timer} = Client.get_promise(client, "#{workflow_id}/1")
    assert timer.state == "resolved"

    assert {:ok, approval} = Client.get_promise(client, approval_id)
    assert timer.settlementSeq > approval.settlementSeq

    assert {:ok, choice} = Client.get_promise(client, "#{workflow_id}/0")
    assert Codec.decode(choice.value)["index"] == 0

    assert {:ok, timer_before} = Client.get_promise(client, "#{workflow_id}/1")
    assert {:ok, first_replay} = Replay.replay(client, functions, workflow_id)
    assert {:completed, _value, true} = first_replay.outcome
    assert {:ok, second_replay} = Replay.replay(client, functions, workflow_id)
    assert {:completed, _value, true} = second_replay.outcome
    assert {:ok, timer_after} = Client.get_promise(client, "#{workflow_id}/1")
    assert timer_after == timer_before
  end

  test "the timeout wins when approval arrives exactly at the deadline", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    workflow_id = "wait-exact-#{suffix}"
    approval_id = "approval-#{suffix}"
    deadline = System.system_time(:millisecond) + 60_000

    functions = %{
      "wait_workflow" => fn ctx, [id] ->
        case Context.wait_for(ctx, id, timeout_at: deadline) do
          {:ok, {:resolved, value}} -> %{"outcome" => "resolved", "value" => value}
          {:ok, :timed_out} -> %{"outcome" => "timed_out"}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    worker = start_worker(client, functions, group, suffix)
    on_exit(fn -> stop_worker(worker) end)

    {:ok, _} =
      Client.start_workflow(client, workflow_id, "wait_workflow",
        param: Codec.encode([approval_id])
      )

    assert wait_until(fn -> task_state(client, workflow_id) == "suspended" end)
    :ok = stop_worker(worker)

    replacement = start_worker(client, functions, group, suffix <> "-b")
    on_exit(fn -> stop_worker(replacement) end)

    assert {:ok, _} = debug_get(client, "#{workflow_id}/1", deadline)
    assert {:ok, _} = resolve_external_at(client, approval_id, "late", deadline)

    assert {:ok, settled} = Handle.result(Handle.new(workflow_id, client), 30_000)
    assert Codec.decode(settled.value) == %{"outcome" => "timed_out"}

    assert {:ok, timer} = Client.get_promise(client, "#{workflow_id}/1")
    assert {:ok, approval} = Client.get_promise(client, approval_id)
    assert timer.settlementSeq < approval.settlementSeq

    assert {:ok, choice} = Client.get_promise(client, "#{workflow_id}/0")
    assert Codec.decode(choice.value)["promiseId"] == "#{workflow_id}/1"
  end

  test "the timeout wins when approval arrives after the deadline", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    workflow_id = "wait-after-#{suffix}"
    approval_id = "approval-#{suffix}"
    deadline = System.system_time(:millisecond) + 60_000

    functions = %{
      "wait_workflow" => fn ctx, [id] ->
        case Context.wait_for(ctx, id, timeout_at: deadline) do
          {:ok, {:resolved, value}} -> %{"outcome" => "resolved", "value" => value}
          {:ok, :timed_out} -> %{"outcome" => "timed_out"}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    worker = start_worker(client, functions, group, suffix)
    on_exit(fn -> stop_worker(worker) end)

    {:ok, _} =
      Client.start_workflow(client, workflow_id, "wait_workflow",
        param: Codec.encode([approval_id])
      )

    assert wait_until(fn -> task_state(client, workflow_id) == "suspended" end)
    :ok = stop_worker(worker)

    replacement = start_worker(client, functions, group, suffix <> "-b")
    on_exit(fn -> stop_worker(replacement) end)

    assert {:ok, _} = resolve_external_at(client, approval_id, "late", deadline + 1)

    assert {:ok, settled} = Handle.result(Handle.new(workflow_id, client), 30_000)
    assert Codec.decode(settled.value) == %{"outcome" => "timed_out"}

    assert {:ok, timer} = Client.get_promise(client, "#{workflow_id}/1")
    assert {:ok, approval} = Client.get_promise(client, approval_id)
    assert timer.settlementSeq < approval.settlementSeq
  end

  test "a loser that finishes after the parent leaves the root and choice unchanged", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    workflow_id = "race-late-loser-#{suffix}"
    first = "first-#{suffix}"
    second = "second-#{suffix}"
    functions = %{"race_workflow" => race_workflow(first, second)}

    worker = start_worker(client, functions, group, suffix)
    on_exit(fn -> stop_worker(worker) end)

    {:ok, _} =
      Client.start_workflow(client, workflow_id, "race_workflow",
        param: Codec.encode([first, second])
      )

    assert wait_until(fn -> task_state(client, workflow_id) == "suspended" end)
    :ok = stop_worker(worker)

    {:ok, _} = Client.resolve_external(client, first, "winner")

    replacement = start_worker(client, functions, group, suffix <> "-b")
    on_exit(fn -> stop_worker(replacement) end)

    assert {:ok, settled} = Handle.result(Handle.new(workflow_id, client), 30_000)
    assert Codec.decode(settled.value) == %{"index" => 0, "value" => "winner"}
    :ok = stop_worker(replacement)

    root_before = settled
    {:ok, choice_before} = Client.get_promise(client, "#{workflow_id}/0")

    {:ok, _} = Client.resolve_external(client, second, "late")
    assert {:ok, root_after} = Client.get_promise(client, workflow_id)
    assert root_after == root_before
    assert {:ok, ^choice_before} = Client.get_promise(client, "#{workflow_id}/0")
    assert {:ok, loser} = Client.get_promise(client, second)
    assert loser.state == "resolved"

    assert {:ok, report} = Replay.replay(client, functions, workflow_id)
    assert {:completed, _value, true} = report.outcome
  end

  test "two timers due in one dispatch follow timeout then id order", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    workflow_id = "race-timers-#{suffix}"

    functions = %{
      "race_workflow" => fn ctx, _args ->
        case Context.race(ctx, [{:sleep, 60_000}, {:sleep, 60_000}]) do
          {:ok, result} -> %{"index" => result.index, "promise_id" => result.promise_id}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    worker = start_worker(client, functions, group, suffix)
    on_exit(fn -> stop_worker(worker) end)

    {:ok, _} = Client.start_workflow(client, workflow_id, "race_workflow")
    assert wait_until(fn -> task_state(client, workflow_id) == "suspended" end)
    :ok = stop_worker(worker)

    assert {:ok, first_timer} = Client.get_promise(client, "#{workflow_id}/1")
    assert {:ok, second_timer} = Client.get_promise(client, "#{workflow_id}/2")
    assert first_timer.timeoutAt == second_timer.timeoutAt

    replacement = start_worker(client, functions, group, suffix <> "-b")
    on_exit(fn -> stop_worker(replacement) end)

    assert {:ok, _} = debug_get(client, "#{workflow_id}/1", first_timer.timeoutAt)

    assert {:ok, first_timer} = Client.get_promise(client, "#{workflow_id}/1")
    assert {:ok, second_timer} = Client.get_promise(client, "#{workflow_id}/2")
    assert first_timer.state == "resolved"
    assert second_timer.state == "resolved"
    assert first_timer.settlementSeq < second_timer.settlementSeq

    assert {:ok, settled} = Handle.result(Handle.new(workflow_id, client), 30_000)

    assert Codec.decode(settled.value) == %{
             "index" => 0,
             "promise_id" => "#{workflow_id}/1"
           }

    assert {:ok, choice} = Client.get_promise(client, "#{workflow_id}/0")
    assert Codec.decode(choice.value)["promiseId"] == "#{workflow_id}/1"

    assert {:ok, report} = Replay.replay(client, functions, workflow_id)
    assert {:completed, _value, true} = report.outcome
  end

  test "a root deadline during a race cannot be changed by a late branch", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    workflow_id = "race-root-deadline-#{suffix}"
    approval_id = "approval-#{suffix}"

    functions = %{
      "wait_workflow" => fn ctx, [id] ->
        case Context.wait_for(ctx, id, timeout_at: future_timeout()) do
          {:ok, {:resolved, value}} -> %{"outcome" => "resolved", "value" => value}
          {:ok, :timed_out} -> %{"outcome" => "timed_out"}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    worker = start_worker(client, functions, group, suffix)
    on_exit(fn -> stop_worker(worker) end)

    {:ok, root} =
      Client.start_workflow(client, workflow_id, "wait_workflow",
        param: Codec.encode([approval_id]),
        timeout_ms: 60_000
      )

    assert wait_until(fn -> task_state(client, workflow_id) == "suspended" end)
    :ok = stop_worker(worker)

    assert {:ok, _} = debug_get(client, workflow_id, root.timeoutAt)
    assert {:ok, expired_root} = Client.get_promise(client, workflow_id)
    assert expired_root.state == "rejected_timedout"
    assert task_state(client, workflow_id) == "fulfilled"

    {:ok, _} = Client.resolve_external(client, approval_id, "late")

    replacement = start_worker(client, functions, group, suffix <> "-b")
    on_exit(fn -> stop_worker(replacement) end)

    Process.sleep(500)
    assert {:ok, root_after} = Client.get_promise(client, workflow_id)
    assert root_after == expired_root
    assert {:ok, approval} = Client.get_promise(client, approval_id)
    assert approval.state == "resolved"
    assert {:ok, choice} = Client.get_promise(client, "#{workflow_id}/0")
    assert choice.state == "pending"
  end

  test "a replacement attempt records the same winner after a crash before the choice write", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    workflow_id = "race-crash-#{suffix}"
    first = "first-#{suffix}"
    second = "second-#{suffix}"
    functions = %{"race_workflow" => race_workflow(first, second)}

    worker = start_worker(client, functions, group, suffix)
    on_exit(fn -> stop_worker(worker) end)

    {:ok, _} =
      Client.start_workflow(client, workflow_id, "race_workflow",
        param: Codec.encode([first, second])
      )

    assert wait_until(fn -> task_state(client, workflow_id) == "suspended" end)
    :ok = stop_worker(worker)

    {:ok, _} = Client.resolve_external(client, second, "second")
    {:ok, _} = Client.resolve_external(client, first, "first")
    {:ok, journal} = Journal.load(client, workflow_id)
    assert Enum.any?(journal, &(&1.id == "#{workflow_id}/0" and &1.state == "pending"))

    base_request = fn kind, data ->
      Client.raw_request(%{client | transport: nil}, kind, data)
    end

    crash_transport =
      fn kind, data ->
        if kind == "task.fence" and get_in(data, ["action", "kind"]) == "promise.settle" and
             get_in(data, ["action", "data", "id"]) == "#{workflow_id}/0" do
          {:error, :simulated_crash}
        else
          base_request.(kind, data)
        end
      end

    crashing_client = %{client | transport: crash_transport}

    {:ok, crashing_ctx} =
      Context.start_link(workflow_id, 1, journal, crashing_client, Client.worker_address(group))

    assert_raise TransientError, fn ->
      Context.race(crashing_ctx, [
        {:external, first, timeout_at: future_timeout()},
        {:external, second, timeout_at: future_timeout()}
      ])
    end

    Agent.stop(crashing_ctx)
    assert {:ok, pending_choice} = Client.get_promise(client, "#{workflow_id}/0")
    assert pending_choice.state == "pending"

    {:ok, task_reply} = Client.raw_request(client, "task.get", %{"id" => workflow_id})
    version = task_reply.data.task.version

    {:ok, acquired} =
      Client.raw_request(client, "task.acquire", %{
        "id" => workflow_id,
        "version" => version,
        "pid" => "replacement-#{suffix}",
        "ttl" => 30_000
      })

    {:ok, replacement_ctx} =
      Context.start_link(
        workflow_id,
        acquired.data.task.version,
        journal,
        client,
        Client.worker_address(group)
      )

    assert {:ok, %Race.Result{index: 1, promise_id: ^second, value: "second"}} =
             Context.race(replacement_ctx, [
               {:external, first, timeout_at: future_timeout()},
               {:external, second, timeout_at: future_timeout()}
             ])

    Agent.stop(replacement_ctx)
    assert {:ok, choice} = Client.get_promise(client, "#{workflow_id}/0")
    assert Codec.decode(choice.value)["index"] == 1
  end

  test "a missing settlement capability fails before the race creates anything", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    workflow_id = "race-capability-#{suffix}"

    {:ok, ctx} =
      Context.start_link(workflow_id, 1, [], client, Client.worker_address(group),
        capabilities: MapSet.new(["engine.info.v1"])
      )

    assert {:error, %EngineIncompatibleError{missing_capabilities: missing}} =
             Context.race(ctx, [{:sleep, 1_000}])

    assert MapSet.member?(missing, @capability)
    Agent.stop(ctx)
    assert {:error, {404, _, _}} = Client.get_promise(client, "#{workflow_id}/0")

    fake_transport =
      fn
        "engine.info", _data ->
          {:ok,
           %{
             data: %{
               "protocolVersion" => "1",
               "engineVersion" => "1",
               "instanceId" => "fake",
               "scope" => "responding_instance",
               "capabilities" => ["engine.info.v1"]
             }
           }}

        kind, data ->
          Client.raw_request(%{client | transport: nil}, kind, data)
      end

    discovery_client = %{client | transport: fake_transport}

    {:ok, discovered_ctx} =
      Context.start_link(workflow_id, 1, [], discovery_client, Client.worker_address(group))

    assert {:error, %EngineIncompatibleError{missing_capabilities: discovered_missing}} =
             Context.race(discovered_ctx, [{:sleep, 1_000}])

    assert MapSet.member?(discovered_missing, @capability)
    Agent.stop(discovered_ctx)
    assert {:error, {404, _, _}} = Client.get_promise(client, "#{workflow_id}/0")
  end
end
