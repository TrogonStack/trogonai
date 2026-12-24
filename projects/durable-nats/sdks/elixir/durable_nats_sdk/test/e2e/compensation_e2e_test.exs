defmodule DurableNats.CompensationE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.{
    Client,
    Codec,
    Compensation,
    Context,
    RetryPolicy,
    Worker
  }

  defp wait_until(fun, timeout_ms \\ 20_000) do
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

  test "a failing booking runs two actions and resolves one unknown outcome", %{
    nats_url: nats_url,
    http_url: http_url
  } do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "compensation-e2e-#{suffix}"
    run_id = "booking-#{suffix}"
    parent = self()

    {:ok, client} = Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    functions = %{
      "booking" => fn ctx, [%{"seat" => seat}] ->
        _reserve_child = Context.next_child_id(ctx)
        {:ok, _} = Context.run(ctx, "reserve", [seat])
        charge_child = Context.next_child_id(ctx)

        case Context.run(ctx, "charge", [seat]) do
          {:ok, receipt} ->
            %{"status" => "booked", "receipt" => receipt}

          {:error, failure} ->
            plan =
              Compensation.plan()
              |> Compensation.add(%{
                action_key: "release",
                target_child_id: charge_child,
                run: "release",
                args: [seat],
                order: 0,
                evidence: "reservation released"
              })
              |> Compensation.add(%{
                action_key: "audit",
                target_child_id: charge_child,
                run: "audit",
                args: [seat],
                order: 1,
                allowed_resolutions: ["mark_completed", "mark_failed"]
              })

            {:ok, compensation} =
              Context.compensate(ctx, plan,
                failure: failure,
                failure_child_id: charge_child
              )

            %{"status" => "cancelled", "compensation" => compensation.status}
        end
      end,
      "reserve" => {fn _ctx, [seat] -> seat end, retry: RetryPolicy.never()},
      "charge" => {fn _ctx, [_seat] -> raise "billing failed" end, retry: RetryPolicy.never()},
      "release" =>
        {fn _ctx, [seat] ->
           send(parent, {:released, seat})
           :ok
         end, retry: RetryPolicy.never()},
      "audit" =>
        {fn _ctx, [_seat] ->
           raise %DurableNats.CompensationActionUnknownError{
             message: "provider audit timed out",
             evidence: "provider outcome could not be read"
           }
         end, retry: RetryPolicy.never()}
    }

    {:ok, worker} =
      Worker.start_link(client, functions,
        group: group,
        pid: "worker-#{suffix}",
        ttl: 2_000,
        required_capabilities: [Compensation.capability()]
      )

    on_exit(fn ->
      if Process.alive?(worker) do
        try do
          Worker.stop(worker, 2_000)
        catch
          :exit, _ -> :ok
        end
      end
    end)

    assert {:ok, _promise} =
             Client.start_workflow(client, run_id, "booking",
               param: Codec.encode([%{"seat" => "12A"}])
             )

    assert_receive {:released, "12A"}, 20_000

    wait_until(fn ->
      match?(
        {:ok, %{record: %{phase: "needs_intervention", intervention: %{status: "open"}}}},
        Compensation.get(client, run_id)
      )
    end)

    {:ok, current} = Compensation.get(client, run_id)
    assert Enum.map(current.record.actions, & &1.state) == ["completed", "unknown"]
    audit = Enum.find(current.record.actions, &(&1.order == 1))
    assert audit.outcome == "unknown"

    assert {:ok, resolved} =
             Compensation.resolve_compensation(client, run_id,
               action_id: audit.action_id,
               resolution: "mark_completed",
               action_outcome: :completed,
               evidence: "operator verified the audit trail"
             )

    assert resolved.record.outcome == "completed"

    wait_until(fn ->
      match?({:ok, %{record: %{outcome: "completed"}}}, Compensation.get(client, run_id))
    end)

    {:ok, final} = Compensation.get(client, run_id)
    assert Enum.map(final.record.actions, & &1.outcome) == ["completed", "completed"]

    assert {:ok, root} = Client.get_promise(client, run_id)
    assert root.state == "rejected"

    assert {:ok, nats_read} = Compensation.get(client, run_id, transport: :nats)
    assert nats_read.record.outcome == "completed"

    assert {:ok, replay} =
             Compensation.resolve_compensation(client, run_id,
               action_id: audit.action_id,
               resolution: "mark_completed",
               action_outcome: :completed,
               evidence: "operator verified the audit trail",
               transport: :nats
             )

    assert replay.record.outcome == "completed"

    assert {:ok, inspection} = Client.inspect_run(client, run_id)
    assert inspection.compensation.outcome == "completed"
    assert inspection.reason["kind"] == "terminal"
  end
end
