defmodule DurableNats.CancellationE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.{
    CancelIdConflictError,
    Cancellation,
    Client,
    Codec,
    Context,
    ParentCanceledError,
    ReconcileConflictError,
    RunCanceledError,
    Worker
  }

  setup %{nats_url: nats_url, http_url: http_url} do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "cancel-e2e-#{suffix}"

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

  defp start_worker(client, group, suffix, functions, opts \\ []) do
    worker_opts =
      Keyword.merge(
        [group: group, pid: "worker-#{suffix}", ttl: 2_000],
        opts
      )

    {:ok, worker} = Worker.start_link(client, functions, worker_opts)

    on_exit(fn ->
      if Process.alive?(worker) do
        try do
          Worker.stop(worker, 2_000)
        catch
          :exit, _ -> :ok
        end
      end
    end)

    worker
  end

  defp wait_until(fun, timeout_ms \\ 15_000) do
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
        Process.sleep(50)
        do_wait_until(fun, deadline)
    end
  end

  defp cancellation(client, run_id, opts) do
    case Cancellation.get(client, run_id, opts) do
      {:ok, result} -> result
      {:error, reason} -> {:error, reason}
    end
  end

  defp await_stage(client, run_id, stage, opts \\ []) do
    wait_until(fn ->
      case cancellation(client, run_id, opts) do
        %{cancellation: %{stage: ^stage}} -> true
        _ -> false
      end
    end)

    {:ok, result} = Cancellation.get(client, run_id, opts)
    result
  end

  defp run_id(suffix, label), do: "cancel-#{label}-#{suffix}"

  defp noop_functions do
    %{"noop" => fn _ctx, [value] -> value end}
  end

  defp loop_functions(parent, hook) do
    Map.merge(noop_functions(), %{
      "cancel-loop" => fn ctx, _args ->
        if hook do
          :ok = Context.register_cleanup_hook(ctx, hook)
        end

        send(parent, {:loop_ready, self()})
        loop(ctx, parent)
      end
    })
  end

  defp loop(ctx, parent) do
    receive do
      {:step, n} ->
        try do
          _ = Context.now(ctx)
          send(parent, {:step_done, n})
        rescue
          _ in [RunCanceledError, ParentCanceledError, DurableNats.LeaseLostError] ->
            send(parent, {:canceled_at, n})

          error ->
            send(parent, {:handler_error, n, error})
        end

        loop(ctx, parent)

      :stop ->
        :ok
    end
  end

  defp exercise_never_acquired(client, suffix, transport_opts) do
    id = run_id(suffix, "never-acquired-#{transport_label(transport_opts)}")
    {:ok, _promise} = Client.start_workflow(client, id, "noop", param: Codec.encode([]))

    request_opts =
      Keyword.merge(
        [cancel_id: "cancel-never", detail: "stop", requester: "tester"],
        transport_opts
      )

    assert {:ok, first} = Client.cancel_run(client, id, "user", request_opts)
    assert first.created == true
    assert first.cancellation.winner == "canceled"
    assert first.cancellation.stage == "accepted"
    assert first.cancellation.effect.certainty == "none"
    assert first.promise.state == "rejected_canceled"

    assert {:ok, retry} = Client.cancel_run(client, id, "user", request_opts)
    assert retry.created == false
    assert retry.cancellation.cancel_id == "cancel-never"

    other_id_opts = Keyword.put(request_opts, :cancel_id, "cancel-other")
    assert {:ok, other} = Client.cancel_run(client, id, "other", other_id_opts)
    assert other.created == false
    assert other.cancellation.cancel_id == "cancel-never"
    assert other.cancellation.reason.code == "user"

    conflict_opts = Keyword.put(request_opts, :detail, "different")

    assert {:error, %CancelIdConflictError{} = error} =
             Client.cancel_run(client, id, "different", conflict_opts)

    assert error.record.cancel_id == "cancel-never"
    assert error.record.reason.code == "user"
  end

  defp transport_label([]), do: "connect"
  defp transport_label(opts), do: Keyword.get(opts, :transport, :connect) |> to_string()

  defp exercise_reconcile(client, suffix, transport_opts) do
    for {outcome, certainty} <- [
          {"no_effect", "none"},
          {"effect_kept", "completed"},
          {"effect_reverted", "completed"}
        ] do
      id = run_id(suffix, "reconcile-#{outcome}-#{transport_label(transport_opts)}")
      {:ok, _promise} = Client.start_workflow(client, id, "noop", param: Codec.encode([]))

      assert {:ok, _} =
               Client.cancel_run(
                 client,
                 id,
                 "stop",
                 Keyword.merge([cancel_id: "cancel-#{outcome}"], transport_opts)
               )

      assert {:ok, reconciled} =
               Client.reconcile_cancellation(
                 client,
                 id,
                 outcome,
                 "provider evidence",
                 transport_opts
               )

      assert reconciled.cancellation.stage == "reconciled"
      assert reconciled.cancellation.effect.certainty == certainty
      assert reconciled.cancellation.reconciliation.outcome == outcome

      assert {:ok, retry} =
               Client.reconcile_cancellation(
                 client,
                 id,
                 outcome,
                 "provider evidence",
                 transport_opts
               )

      assert retry.cancellation.reconcile_digest == reconciled.cancellation.reconcile_digest

      assert {:error, %ReconcileConflictError{} = error} =
               Client.reconcile_cancellation(
                 client,
                 id,
                 other_outcome(outcome),
                 "different evidence",
                 transport_opts
               )

      assert error.record.reconciliation.outcome == outcome
    end
  end

  defp other_outcome("no_effect"), do: "effect_kept"
  defp other_outcome(_outcome), do: "no_effect"

  test "never acquired cancellation is idempotent and conflicts are typed", %{
    client: client,
    suffix: suffix
  } do
    exercise_never_acquired(client, suffix, [])
  end

  test "never acquired cancellation works over NATS", %{client: client, suffix: suffix} do
    exercise_never_acquired(client, suffix, transport: :nats)
  end

  test "a running handler observes cancellation, stops durable work, cleans up, and acknowledges",
       %{
         client: client,
         group: group,
         suffix: suffix
       } do
    parent = self()

    hook = fn ->
      send(parent, :cleanup_ran)
      {:completed, "cleanup evidence"}
    end

    start_worker(client, group, suffix, loop_functions(parent, hook))
    id = run_id(suffix, "running")

    {:ok, _promise} = Client.start_workflow(client, id, "cancel-loop", param: Codec.encode([]))

    assert_receive {:loop_ready, handler_pid}, 15_000
    send(handler_pid, {:step, 0})
    assert_receive {:step_done, 0}, 15_000

    assert {:ok, _} = Client.cancel_run(client, id, "stop", cancel_id: "cancel-running")

    record = await_stage(client, id, "acknowledged")
    assert record.cancellation.worker.cleanup.outcome == "completed"
    assert record.cancellation.effect.certainty == "completed"
    assert record.cancellation.effect.evidence == "cleanup evidence"

    assert_receive :cleanup_ran, 1_000
    refute_receive :cleanup_ran, 500

    send(handler_pid, {:step, 1})
    assert_receive {:canceled_at, 1}, 15_000
    refute_receive {:step_done, 1}, 200
    send(handler_pid, :stop)
  end

  test "cleanup failures, timeouts, and absent hooks are acknowledged without changing settlement",
       %{
         client: client,
         group: group,
         suffix: suffix
       } do
    parent = self()

    cases = [
      {"failed", fn -> raise "cleanup boom" end, "failed", 2_000},
      {"timed-out", fn -> Process.sleep(1_000) end, "timed_out", 50},
      {"skipped", nil, "skipped", 2_000}
    ]

    for {label, hook, expected, timeout} <- cases do
      id = run_id(suffix, "cleanup-#{label}")

      worker =
        start_worker(client, group, suffix, loop_functions(parent, hook),
          cleanup_timeout_ms: timeout
        )

      {:ok, _promise} = Client.start_workflow(client, id, "cancel-loop", param: Codec.encode([]))
      assert_receive {:loop_ready, handler_pid}, 15_000
      assert {:ok, _} = Client.cancel_run(client, id, "stop", cancel_id: "cancel-#{label}")

      record = await_stage(client, id, "acknowledged")
      assert record.cancellation.worker.cleanup.outcome == expected
      assert record.cancellation.root_state == "rejected_canceled"

      {:ok, promise} = Client.get_workflow(client, id)
      assert promise.state == "rejected_canceled"

      send(handler_pid, :stop)
      :ok = Worker.stop(worker, 2_000)
    end
  end

  test "normal children are canceled and detached children stay independent", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    parent = run_id(suffix, "propagation")
    normal = "#{parent}.0"
    detached = "#{parent}.d0"

    {:ok, _} = Client.start_workflow(client, parent, "noop", param: Codec.encode([]))

    {:ok, _} =
      Client.create_promise(client, normal,
        tags: %{
          "workflow:parent" => parent,
          "workflow:target" => Client.worker_address(group),
          "workflow:fn" => "noop"
        }
      )

    {:ok, _} =
      Client.create_promise(client, detached,
        tags: %{
          "workflow:parent" => parent,
          "workflow:scope" => "global",
          "workflow:target" => Client.worker_address(group),
          "workflow:fn" => "noop"
        }
      )

    assert {:ok, canceled} =
             Client.cancel_run(client, parent, "stop", cancel_id: "cancel-tree")

    assert canceled.cancellation.children |> Enum.any?(&(&1.id == normal and &1.canceled))
    assert canceled.cancellation.detached |> Enum.any?(&(&1.id == detached))

    {:ok, child} = Client.get_workflow(client, normal)
    assert child.state == "rejected_canceled"

    assert {:ok, child_cancel} = Cancellation.get(client, normal)
    assert child_cancel.cancellation.root_id == parent
    assert child_cancel.cancellation.root_cancel_id == "cancel-tree"

    {:ok, detached_before} = Client.get_workflow(client, detached)
    assert detached_before.state == "pending"

    {:ok, detached_after} =
      Client.resolve_promise(client, detached, Codec.encode(%{"done" => true}))

    assert detached_after.state == "resolved"
  end

  test "a late child create is fenced by the canceled parent", %{client: client, suffix: suffix} do
    parent = run_id(suffix, "fence")
    {:ok, _} = Client.start_workflow(client, parent, "noop", param: Codec.encode([]))
    assert {:ok, _} = Client.cancel_run(client, parent, "stop", cancel_id: "cancel-fence")

    assert {:error, %ParentCanceledError{parent_id: ^parent}} =
             Client.create_promise(client, "#{parent}.late",
               tags: %{"workflow:parent" => parent, "workflow:fn" => "noop"}
             )

    assert {:error, {404, "promise.get", _}} = Client.get_promise(client, "#{parent}.late")

    assert {:error, %ParentCanceledError{parent_id: ^parent}} =
             Client.create_promise(client, "#{parent}/inflight/0",
               tags: %{"workflow:marker" => "inflight"}
             )
  end

  test "late discovery reads once and acknowledges a finishing handler", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    parent = self()

    functions = %{
      "finish-after-cancel" => fn ctx, _args ->
        :ok =
          Context.register_cleanup_hook(ctx, fn ->
            send(parent, :late_cleanup)
            {:completed, "late cleanup"}
          end)

        send(parent, {:handler_pid, self()})

        receive do
          :finish -> :done
        end
      end
    }

    start_worker(client, group, suffix, functions, ttl: 30_000)
    id = run_id(suffix, "late-discovery")

    {:ok, _promise} =
      Client.start_workflow(client, id, "finish-after-cancel", param: Codec.encode([]))

    assert_receive {:handler_pid, handler_pid}, 15_000

    assert {:ok, _} = Client.cancel_run(client, id, "stop", cancel_id: "cancel-late")
    send(handler_pid, :finish)

    record = await_stage(client, id, "acknowledged")
    assert record.cancellation.worker.cleanup.outcome == "completed"
    assert record.cancellation.effect.evidence == "late cleanup"

    assert_receive :late_cleanup, 1_000
    refute_receive :late_cleanup, 500
  end

  test "reconcile records all outcomes and conflicts are typed", %{client: client, suffix: suffix} do
    exercise_reconcile(client, suffix, [])
  end

  test "reconcile records all outcomes over NATS", %{client: client, suffix: suffix} do
    exercise_reconcile(client, suffix, transport: :nats)
  end

  test "a completion that wins keeps its state and produces no cancellation winner", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    start_worker(client, group, suffix, noop_functions())
    id = run_id(suffix, "completed-first")

    {:ok, _promise} = Client.start_workflow(client, id, "noop", param: Codec.encode([1]))

    wait_until(fn ->
      match?({:ok, %{state: "resolved"}}, Client.get_workflow(client, id))
    end)

    assert {:ok, result} = Client.cancel_run(client, id, "too_late", cancel_id: "cancel-late")
    assert result.cancellation.winner == "completed_before_cancel"
    assert result.cancellation.root_state == "resolved"
    assert result.promise.state == "resolved"
  end

  test "an in-flight effect is unknown until reconciliation", %{
    client: client,
    suffix: suffix
  } do
    id = run_id(suffix, "unknown-effect")
    {:ok, _promise} = Client.start_workflow(client, id, "noop", param: Codec.encode([]))

    {:ok, _marker} =
      Client.create_promise(client, "#{id}/inflight/0",
        tags: %{"workflow:marker" => "inflight", "workflow:fn" => "charge"}
      )

    assert {:ok, canceled} = Client.cancel_run(client, id, "stop", cancel_id: "cancel-effect")
    assert canceled.cancellation.effect.certainty == "unknown"
    assert canceled.promise.state == "rejected_canceled"

    assert {:ok, reconciled} =
             Client.reconcile_cancellation(
               client,
               id,
               "no_effect",
               "provider has no charge"
             )

    assert reconciled.cancellation.effect.certainty == "none"
  end

  test "reconciliation stays authoritative over a later worker acknowledgement", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    parent = self()

    functions = %{
      "finish-after-reconcile" => fn ctx, _args ->
        :ok =
          Context.register_cleanup_hook(ctx, fn ->
            {:completed, "worker saw an effect"}
          end)

        send(parent, {:handler_pid, self()})

        receive do
          :finish -> :done
        end
      end
    }

    start_worker(client, group, suffix, functions, ttl: 30_000)
    id = run_id(suffix, "reconcile-before-ack")

    {:ok, _promise} =
      Client.start_workflow(client, id, "finish-after-reconcile", param: Codec.encode([]))

    assert_receive {:handler_pid, handler_pid}, 15_000
    assert {:ok, _} = Client.cancel_run(client, id, "stop", cancel_id: "cancel-reconcile-first")

    assert {:ok, reconciled} =
             Client.reconcile_cancellation(
               client,
               id,
               "no_effect",
               "provider has no charge"
             )

    assert reconciled.cancellation.effect.certainty == "none"
    send(handler_pid, :finish)

    wait_until(fn ->
      case cancellation(client, id, []) do
        %{cancellation: %{acknowledged_at: acknowledged_at}} -> not is_nil(acknowledged_at)
        _ -> false
      end
    end)

    {:ok, final} = Cancellation.get(client, id)
    assert final.cancellation.stage == "reconciled"
    assert final.cancellation.effect.certainty == "none"
    assert final.cancellation.effect.evidence == "provider has no charge"
    assert final.cancellation.worker.effect.certainty == "completed"
  end
end
