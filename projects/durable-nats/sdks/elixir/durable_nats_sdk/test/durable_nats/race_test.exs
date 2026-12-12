defmodule DurableNats.RaceTest do
  use ExUnit.Case, async: true

  alias DurableNats.{
    ChildRejectedError,
    Client,
    Codec,
    Context,
    EngineIncompatibleError,
    ExternalWait,
    Local,
    NondeterminismError,
    Race,
    Replay,
    TransientError
  }

  @capability "promise.settlement_sequence.v1"

  setup do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    %{local: local, client: Local.client(local)}
  end

  defp start_workflow(client, id, function, args) do
    {:ok, root} =
      Client.start_workflow(client, id, function, param: Codec.encode(args))

    root
  end

  defp run_until_idle(local, functions) do
    assert {:ok, :idle} = Local.run_until_idle(local, functions)
  end

  defp root_value(local, id) do
    promise = Local.snapshot(local).promises[id]
    {promise.state, Codec.decode(promise.value)}
  end

  defp choice(local, id), do: Local.snapshot(local).promises[id <> "/0"]

  defp external_race(ctx, first, second) do
    Context.race(ctx, [
      {:external, first, timeout_at: 100_000},
      {:external, second, timeout_at: 100_000}
    ])
  end

  test "the branch settled first wins even when replay reads another branch first", %{
    local: local,
    client: client
  } do
    functions = %{
      "race_workflow" => fn ctx, [first, second] ->
        case external_race(ctx, first, second) do
          {:ok, result} -> %{"index" => result.index, "value" => result.value}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    start_workflow(client, "wf", "race_workflow", ["first", "second"])
    run_until_idle(local, functions)
    assert Local.snapshot(local).tasks["wf"].state == "suspended"

    {:ok, _} = Client.resolve_external(client, "second", %{"winner" => true})
    {:ok, _} = Client.resolve_external(client, "first", %{"winner" => false})
    run_until_idle(local, functions)

    assert {"resolved", %{"index" => 1, "value" => %{"winner" => true}}} =
             root_value(local, "wf")

    recorded = choice(local, "wf")
    assert recorded.state == "resolved"

    assert Codec.decode(recorded.value) == %{
             "v" => 1,
             "index" => 1,
             "promiseId" => "second",
             "externalIds" => ["first", "second"]
           }

    assert {:ok, report} = Replay.replay(client, functions, "wf")
    assert {:completed, value, true} = report.outcome
    assert value == %{"index" => 1, "value" => %{"winner" => true}}
  end

  test "two branches settled before the first suspend are ordered by settlement sequence", %{
    local: local,
    client: client
  } do
    functions = %{
      "race_workflow" => fn ctx, [first, second] ->
        case external_race(ctx, first, second) do
          {:ok, result} -> %{"index" => result.index, "value" => result.value}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    {:ok, _} = Client.resolve_external(client, "second", "second")
    {:ok, _} = Client.resolve_external(client, "first", "first")
    start_workflow(client, "wf", "race_workflow", ["first", "second"])
    run_until_idle(local, functions)

    assert {"resolved", %{"index" => 1, "value" => "second"}} = root_value(local, "wf")
    assert Codec.decode(choice(local, "wf").value)["promiseId"] == "second"

    refute Enum.any?(Local.operation_log(local), fn entry ->
             entry.kind == "task.suspend"
           end)

    assert {:ok, report} = Replay.replay(client, functions, "wf")
    assert {:completed, _value, true} = report.outcome
  end

  test "a rejected external branch wins with its stored typed reason", %{
    local: local,
    client: client
  } do
    functions = %{
      "race_workflow" => fn ctx, [first, second] ->
        case external_race(ctx, first, second) do
          {:ok, result} ->
            %{"resolved" => result.value}

          {:error, %ExternalWait.RejectedError{} = error} ->
            %{"state" => error.state, "reason" => error.reason}
        end
      end
    }

    start_workflow(client, "wf", "race_workflow", ["first", "second"])
    run_until_idle(local, functions)

    {:ok, _} = Client.reject_external(client, "first", "denied")
    {:ok, _} = Client.resolve_external(client, "second", "approved")
    run_until_idle(local, functions)

    assert {"resolved", %{"state" => "rejected", "reason" => "denied"}} =
             root_value(local, "wf")

    assert Codec.decode(choice(local, "wf").value)["index"] == 0

    assert {:ok, report} = Replay.replay(client, functions, "wf")
    assert {:completed, _value, true} = report.outcome
  end

  test "a rejected child branch wins with its stored typed reason", %{
    local: local,
    client: client
  } do
    functions = %{
      "fail" => {fn _ctx, _args -> raise "boom" end, retry: DurableNats.RetryPolicy.never()},
      "succeed" => fn _ctx, _args -> "ok" end,
      "race_workflow" => fn ctx, _args ->
        case Context.race(ctx, [{:run, "fail", []}, {:run, "succeed", []}]) do
          {:ok, result} ->
            %{"resolved" => result.value}

          {:error, %ChildRejectedError{} = error} ->
            %{"state" => error.state, "reason" => error.reason}
        end
      end
    }

    start_workflow(client, "wf", "race_workflow", [])
    run_until_idle(local, functions)

    assert {"resolved", %{"state" => "rejected", "reason" => "boom"}} =
             root_value(local, "wf")

    assert Codec.decode(choice(local, "wf").value)["promiseId"] == "wf/1"
    assert Local.snapshot(local).promises["wf/2"].state == "resolved"

    assert {:ok, report} = Replay.replay(client, functions, "wf")
    assert {:completed, _value, true} = report.outcome
  end

  test "approval one millisecond before the deadline wins and the losing timer is settled", %{
    local: local,
    client: client
  } do
    deadline = 10_000

    functions = %{
      "wait_workflow" => fn ctx, [id] ->
        case Context.wait_for(ctx, id, timeout_at: deadline) do
          {:ok, {:resolved, value}} -> %{"outcome" => "resolved", "value" => value}
          {:ok, :timed_out} -> %{"outcome" => "timed_out"}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    start_workflow(client, "wf", "wait_workflow", ["approval"])
    run_until_idle(local, functions)
    assert Local.snapshot(local).promises["wf/1"].timeoutAt == deadline

    {:ok, _} = Local.advance(local, deadline - 1_000 - 1)
    {:ok, _} = Client.resolve_external(client, "approval", "approved")
    run_until_idle(local, functions)

    assert {"resolved", %{"outcome" => "resolved", "value" => "approved"}} =
             root_value(local, "wf")

    timer = Local.snapshot(local).promises["wf/1"]
    assert timer.state == "resolved"
    assert timer.settlementSeq > Local.snapshot(local).promises["approval"].settlementSeq

    assert Codec.decode(choice(local, "wf").value)["index"] == 0
  end

  test "the timeout wins when approval arrives exactly at the deadline", %{
    local: local,
    client: client
  } do
    deadline = 10_000

    functions = %{
      "wait_workflow" => fn ctx, [id] ->
        case Context.wait_for(ctx, id, timeout_at: deadline) do
          {:ok, {:resolved, value}} -> %{"outcome" => "resolved", "value" => value}
          {:ok, :timed_out} -> %{"outcome" => "timed_out"}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    start_workflow(client, "wf", "wait_workflow", ["approval"])
    run_until_idle(local, functions)

    {:ok, expired} = Local.advance(local, deadline - 1_000)
    assert "wf/1" in expired
    assert Local.snapshot(local).promises["wf/1"].state == "resolved"

    {:ok, _} = Client.resolve_external(client, "approval", "late")
    run_until_idle(local, functions)

    assert {"resolved", %{"outcome" => "timed_out"}} = root_value(local, "wf")
    assert Codec.decode(choice(local, "wf").value)["index"] == 1
    assert Codec.decode(choice(local, "wf").value)["promiseId"] == "wf/1"
  end

  test "the timeout wins when approval arrives after the deadline", %{
    local: local,
    client: client
  } do
    deadline = 10_000

    functions = %{
      "wait_workflow" => fn ctx, [id] ->
        case Context.wait_for(ctx, id, timeout_at: deadline) do
          {:ok, {:resolved, value}} -> %{"outcome" => "resolved", "value" => value}
          {:ok, :timed_out} -> %{"outcome" => "timed_out"}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    start_workflow(client, "wf", "wait_workflow", ["approval"])
    run_until_idle(local, functions)

    {:ok, _} = Local.advance(local, deadline - 1_000 + 1)
    {:ok, _} = Client.resolve_external(client, "approval", "late")
    run_until_idle(local, functions)

    assert {"resolved", %{"outcome" => "timed_out"}} = root_value(local, "wf")
    assert Codec.decode(choice(local, "wf").value)["index"] == 1
  end

  test "a loser that settles after the parent leaves the root and choice unchanged", %{
    local: local,
    client: client
  } do
    functions = %{
      "race_workflow" => fn ctx, [first, second] ->
        case external_race(ctx, first, second) do
          {:ok, result} -> %{"index" => result.index, "value" => result.value}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    start_workflow(client, "wf", "race_workflow", ["first", "second"])
    run_until_idle(local, functions)

    {:ok, _} = Client.resolve_external(client, "first", "winner")
    run_until_idle(local, functions)

    root_before = Local.snapshot(local).promises["wf"]
    choice_before = choice(local, "wf")
    assert root_before.state == "resolved"

    {:ok, _} = Client.resolve_external(client, "second", "late")
    run_until_idle(local, functions)

    assert Local.snapshot(local).promises["wf"] == root_before
    assert choice(local, "wf") == choice_before
    assert Local.snapshot(local).promises["second"].state == "resolved"

    assert {:ok, report} = Replay.replay(client, functions, "wf")
    assert {:completed, _value, true} = report.outcome
  end

  test "timer cleanup happens once and replay adds no writes", %{
    local: local,
    client: client
  } do
    deadline = 10_000

    functions = %{
      "wait_workflow" => fn ctx, [id] ->
        case Context.wait_for(ctx, id, timeout_at: deadline) do
          {:ok, {:resolved, value}} -> %{"outcome" => "resolved", "value" => value}
          {:ok, :timed_out} -> %{"outcome" => "timed_out"}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    start_workflow(client, "wf", "wait_workflow", ["approval"])
    run_until_idle(local, functions)

    {:ok, _} = Client.resolve_external(client, "approval", "approved")
    run_until_idle(local, functions)

    assert Local.snapshot(local).promises["wf/1"].state == "resolved"
    settles_before = count_settles(local)

    assert {:ok, report} = Replay.replay(client, functions, "wf")
    assert {:completed, _value, true} = report.outcome
    assert count_settles(local) == settles_before

    run_until_idle(local, functions)
    assert count_settles(local) == settles_before
  end

  test "a replacement attempt records the same winner after a crash before the choice write", %{
    local: local,
    client: client
  } do
    functions = %{
      "race_workflow" => fn ctx, [first, second] ->
        case external_race(ctx, first, second) do
          {:ok, result} -> %{"index" => result.index, "value" => result.value}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    start_workflow(client, "wf", "race_workflow", ["first", "second"])
    run_until_idle(local, functions)

    {:ok, _} = Client.resolve_external(client, "second", "second")
    {:ok, _} = Client.resolve_external(client, "first", "first")

    pending_choice = choice(local, "wf")
    assert pending_choice.state == "pending"

    crash_transport =
      fn kind, data ->
        if kind == "task.fence" and get_in(data, ["action", "kind"]) == "promise.settle" and
             get_in(data, ["action", "data", "id"]) == "wf/0" do
          {:error, :simulated_crash}
        else
          client.transport.(kind, data)
        end
      end

    crashing_client = %{client | transport: crash_transport}

    {:ok, crashing_ctx} =
      Context.start_link("wf", 1, [pending_choice], crashing_client, "nats://workers.test")

    assert_raise TransientError, fn -> external_race(crashing_ctx, "first", "second") end
    Agent.stop(crashing_ctx)
    assert choice(local, "wf").state == "pending"

    {:ok, task_reply} = Client.raw_request(client, "task.get", %{"id" => "wf"})
    version = task_reply.data.task.version

    {:ok, acquired} =
      Client.raw_request(client, "task.acquire", %{
        "id" => "wf",
        "version" => version,
        "pid" => "replacement",
        "ttl" => 30_000
      })

    {:ok, replacement_ctx} =
      Context.start_link(
        "wf",
        acquired.data.task.version,
        [pending_choice],
        client,
        "nats://workers.test"
      )

    assert {:ok, %Race.Result{index: 1, promise_id: "second", value: "second"}} =
             external_race(replacement_ctx, "first", "second")

    Agent.stop(replacement_ctx)
    assert Codec.decode(choice(local, "wf").value)["index"] == 1
  end

  test "two timers due in one dispatch follow timeout then id order", %{
    local: local,
    client: client
  } do
    functions = %{
      "race_workflow" => fn ctx, _args ->
        case Context.race(ctx, [{:sleep, 5_000}, {:sleep, 5_000}]) do
          {:ok, result} -> %{"index" => result.index, "promise_id" => result.promise_id}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    start_workflow(client, "wf", "race_workflow", [])
    run_until_idle(local, functions)

    {:ok, expired} = Local.advance(local, 5_000)
    assert Enum.sort(expired) == ["wf/1", "wf/2"]
    run_until_idle(local, functions)

    assert {"resolved", %{"index" => 0, "promise_id" => "wf/1"}} =
             root_value(local, "wf")

    assert Codec.decode(choice(local, "wf").value)["promiseId"] == "wf/1"

    assert {:ok, report} = Replay.replay(client, functions, "wf")
    assert {:completed, _value, true} = report.outcome
  end

  test "a root deadline during a race leaves the root timed out and ignores late branches", %{
    local: local,
    client: client
  } do
    functions = %{
      "wait_workflow" => fn ctx, [id] ->
        case Context.wait_for(ctx, id, timeout_at: 120_000) do
          {:ok, {:resolved, value}} -> %{"outcome" => "resolved", "value" => value}
          {:ok, :timed_out} -> %{"outcome" => "timed_out"}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    {:ok, _root} =
      Client.start_workflow(client, "wf", "wait_workflow",
        param: Codec.encode(["approval"]),
        timeout_ms: 5_000
      )

    run_until_idle(local, functions)
    {:ok, expired} = Local.advance(local, 5_000)
    assert "wf" in expired

    root_before = Local.snapshot(local).promises["wf"]
    assert root_before.state == "rejected_timedout"
    assert Local.snapshot(local).tasks["wf"].state == "fulfilled"

    {:ok, _} = Client.resolve_external(client, "approval", "late")
    run_until_idle(local, functions)

    assert Local.snapshot(local).promises["wf"] == root_before
    assert Local.snapshot(local).promises["approval"].state == "resolved"
    assert choice(local, "wf").state == "pending"
  end

  test "a recorded choice that names a branch outside the race is rejected", %{
    local: local,
    client: client
  } do
    original = %{
      "race_workflow" => fn ctx, [first, second] ->
        case external_race(ctx, first, second) do
          {:ok, result} -> %{"index" => result.index}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    start_workflow(client, "wf", "race_workflow", ["first", "second"])
    run_until_idle(local, original)

    {:ok, _} = Client.resolve_external(client, "second", "second")
    {:ok, _} = Client.resolve_external(client, "first", "first")
    run_until_idle(local, original)
    assert Codec.decode(choice(local, "wf").value)["index"] == 1

    shrunk = %{
      "race_workflow" => fn ctx, [first, _second] ->
        case Context.race(ctx, [{:external, first, timeout_at: 100_000}]) do
          {:ok, result} -> %{"index" => result.index}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    assert {:ok, report} = Replay.replay(client, shrunk, "wf")

    assert {:diverged, %NondeterminismError{kind: :choice, expected: "a branch index below 1"}} =
             report.outcome
  end

  defp replay_with_recorded_choice(local, client, settled, record) do
    functions = %{
      "race_workflow" => fn ctx, [first, second] ->
        case external_race(ctx, first, second) do
          {:ok, result} -> %{"index" => result.index}
          {:error, error} -> %{"error" => inspect(error)}
        end
      end
    }

    start_workflow(client, "wf", "race_workflow", ["first", "second"])
    run_until_idle(local, functions)
    assert choice(local, "wf").state == "pending"

    for id <- settled, do: {:ok, _} = Client.resolve_external(client, id, id)
    {:ok, _} = Client.resolve_promise(client, "wf/0", Codec.encode(Map.put(record, "v", 1)))

    assert {:ok, report} = Replay.replay(client, functions, "wf")
    report.outcome
  end

  test "a recorded choice whose promise is not the branch at its index is rejected", %{
    local: local,
    client: client
  } do
    record = %{"index" => 1, "promiseId" => "first", "externalIds" => ["first", "second"]}

    assert {:diverged,
            %NondeterminismError{
              kind: :choice,
              expected: "first to be settled at index 1",
              found: "second is resolved"
            }} = replay_with_recorded_choice(local, client, ["first", "second"], record)
  end

  test "a recorded choice that names a still pending branch is rejected", %{
    local: local,
    client: client
  } do
    record = %{"index" => 0, "promiseId" => "first", "externalIds" => ["first", "second"]}

    assert {:diverged,
            %NondeterminismError{
              kind: :choice,
              expected: "first to be settled at index 0",
              found: "first is pending"
            }} = replay_with_recorded_choice(local, client, ["second"], record)
  end

  test "a recorded choice with different external waits is rejected", %{
    local: local,
    client: client
  } do
    record = %{"index" => 1, "promiseId" => "second", "externalIds" => ["second", "first"]}
    expected = inspect(["first", "second"])
    found = inspect(["second", "first"])

    assert {:diverged, %NondeterminismError{kind: :choice, expected: ^expected, found: ^found}} =
             replay_with_recorded_choice(local, client, ["first", "second"], record)
  end

  test "a race branch without a finite timeout is rejected before anything is created", %{
    local: local,
    client: client
  } do
    {:ok, ctx} = Context.start_link("wf", 1, [], client, "nats://workers.test")

    assert {:error, {:race_branch_without_finite_timeout, 1}} =
             Context.race(ctx, [
               {:sleep, 1_000},
               {:external, "unbounded"}
             ])

    Agent.stop(ctx)
    assert Local.snapshot(local).promises == %{}
  end

  test "a local backend without the settlement capability refuses the race before writes", %{
    local: local,
    client: client
  } do
    client = %{
      client
      | capabilities: Map.put(client.capabilities, @capability, false)
    }

    {:ok, ctx} = Context.start_link("wf", 1, [], client, "nats://workers.test")

    assert {:error, %EngineIncompatibleError{missing_capabilities: missing}} =
             Context.race(ctx, [{:sleep, 1_000}])

    assert MapSet.member?(missing, @capability)

    Agent.stop(ctx)
    assert Local.snapshot(local).promises == %{}
    assert Local.operation_log(local) == []
  end

  test "an admission capability set without settlement sequencing refuses the race before writes",
       %{
         local: local,
         client: client
       } do
    {:ok, ctx} =
      Context.start_link("wf", 1, [], client, "nats://workers.test",
        capabilities: MapSet.new(["engine.info.v1"])
      )

    assert {:error, %EngineIncompatibleError{missing_capabilities: missing}} =
             Context.wait_for(ctx, "approval", timeout_ms: 1_000)

    assert MapSet.member?(missing, @capability)

    Agent.stop(ctx)
    assert Local.snapshot(local).promises == %{}
    assert Local.operation_log(local) == []
  end

  defp count_settles(local) do
    Enum.count(Local.operation_log(local), fn entry -> entry.kind == "promise.settle" end)
  end
end
