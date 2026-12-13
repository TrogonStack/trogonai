defmodule DurableNats.BookingCompensationTest do
  use ExUnit.Case, async: true

  alias DurableNats.{
    Attempts,
    ChildRejectedError,
    Client,
    Codec,
    Context,
    Handle,
    InterruptedError,
    Local,
    RetryPolicy,
    SuspendError,
    Worker
  }

  setup do
    {:ok, local} = Local.start(now_ms: 1_000)
    {:ok, provider} = Agent.start_link(&initial_provider_state/0)

    on_exit(fn ->
      Local.stop(local)
      if Process.alive?(provider), do: Agent.stop(provider)
    end)

    %{local: local, client: Local.client(local), provider: provider}
  end

  # booking-workflow:start
  defp booking_workflow(ctx, [%{"run_id" => run_id, "seat" => seat, "card" => card}]) do
    reserve_key = "#{run_id}/reserve"
    charge_key = "#{run_id}/charge"
    release_key = "#{run_id}/release"

    {:ok, seat} = Context.run(ctx, "reserve", [reserve_key, seat])

    case Context.run(ctx, "charge", [charge_key, seat, card]) do
      {:ok, receipt} ->
        %{"status" => "booked", "seat" => seat, "receipt" => receipt}

      {:error, %InterruptedError{}} ->
        case Context.run(ctx, "reconcile", [charge_key]) do
          {:ok, true} ->
            %{"status" => "booked", "seat" => seat, "reconciled" => true}

          {:ok, false} ->
            {:ok, _} = Context.run(ctx, "release", [release_key, seat])
            %{"status" => "cancelled", "seat" => seat, "seatReleased" => true}
        end

      {:error, _reason} ->
        {:ok, _} = Context.run(ctx, "release", [release_key, seat])
        %{"status" => "cancelled", "seat" => seat, "seatReleased" => true}
    end
  end

  # booking-workflow:end

  test "charge success completes the booking without releasing", context do
    run_id = "booking-success"

    assert run_booking(context, run_id, "4242") == %{
             "status" => "booked",
             "seat" => "12A",
             "receipt" => "receipt:booking-success/charge"
           }

    assert provider_calls(context.provider) == [
             {:reserve, "booking-success/reserve"},
             {:charge, "booking-success/charge"}
           ]

    assert provider_invocations(context.provider) == ["reserve", "charge"]
    assert provider_events(context.provider) == ["reserve", "charge"]
  end

  test "a rejected charge releases once after the charge and completes as cancelled",
       context do
    run_id = "booking-declined"

    assert run_booking(context, run_id, "4000") == %{
             "status" => "cancelled",
             "seat" => "12A",
             "seatReleased" => true
           }

    assert provider_calls(context.provider) == [
             {:reserve, "booking-declined/reserve"},
             {:charge, "booking-declined/charge"},
             {:release, "booking-declined/release"}
           ]

    assert provider_invocations(context.provider) == ["reserve", "charge", "release"]
    assert provider_events(context.provider) == ["reserve", "charge", "release"]
  end

  test "replacement replays after a crash before the release settles without repeating earlier steps",
       context do
    run_id = "booking-crash-before-release"
    functions = booking_functions(context.provider)
    start_booking(context, run_id, "4000")
    run_base_steps(context.local, functions, 4)

    crash_client =
      crash_client(context.client, fn kind, data ->
        kind == "task.fence" and
          get_in(data, ["action", "kind"]) == "promise.create" and
          get_in(data, ["action", "data", "id"]) == "#{run_id}/2"
      end)

    run_task_with_client(context.local, crash_client, functions, run_id, "worker-1")

    assert provider_calls(context.provider) == [
             {:reserve, "#{run_id}/reserve"},
             {:charge, "#{run_id}/charge"}
           ]

    assert provider_invocations(context.provider) == ["reserve", "charge"]
    assert {:ok, charge} = Client.get_promise(context.client, "#{run_id}/1")
    assert charge.state == "rejected"
    assert {:error, {404, _, _}} = Client.get_promise(context.client, "#{run_id}/2")

    assert {:ok, :idle} = Local.run_until_idle(context.local, functions)
    assert {:ok, root} = Client.get_workflow(context.client, run_id)
    assert root.state == "resolved"

    assert Codec.decode(root.value) == %{
             "status" => "cancelled",
             "seat" => "12A",
             "seatReleased" => true
           }

    assert provider_calls(context.provider) == [
             {:reserve, "#{run_id}/reserve"},
             {:charge, "#{run_id}/charge"},
             {:release, "#{run_id}/release"}
           ]

    assert provider_invocations(context.provider) == ["reserve", "charge", "release"]
    assert provider_events(context.provider) == ["reserve", "charge", "release"]
  end

  test "replacement does not repeat a release settled before the run completed", context do
    run_id = "booking-crash-after-release"
    functions = booking_functions(context.provider)
    start_booking(context, run_id, "4000")
    run_base_steps(context.local, functions, 6)

    crash_client =
      crash_client(context.client, fn kind, data ->
        kind == "task.fulfill" and data["id"] == run_id
      end)

    run_task_with_client(context.local, crash_client, functions, run_id, "worker-1")

    assert {:ok, release} = Client.get_promise(context.client, "#{run_id}/2")
    assert release.state == "resolved"
    assert {:ok, root} = Client.get_workflow(context.client, run_id)
    assert root.state == "pending"

    assert provider_calls(context.provider) == [
             {:reserve, "#{run_id}/reserve"},
             {:charge, "#{run_id}/charge"},
             {:release, "#{run_id}/release"}
           ]

    assert {:ok, []} = Local.advance(context.local, 30_000)
    assert {:ok, :idle} = Local.run_until_idle(context.local, functions)
    assert {:ok, completed} = Client.get_workflow(context.client, run_id)
    assert completed.state == "resolved"

    assert Codec.decode(completed.value) == %{
             "status" => "cancelled",
             "seat" => "12A",
             "seatReleased" => true
           }

    assert provider_calls(context.provider) == [
             {:reserve, "#{run_id}/reserve"},
             {:charge, "#{run_id}/charge"},
             {:release, "#{run_id}/release"}
           ]

    assert provider_invocations(context.provider) == ["reserve", "charge", "release"]
    assert provider_events(context.provider) == ["reserve", "charge", "release"]
  end

  test "an interrupted charge reconciles and keeps a paid booking", context do
    run_id = "booking-interrupted-charged"
    charge_key = "#{run_id}/charge"
    record_charge(context.provider, charge_key)
    seed_interrupted_charge(context, run_id)

    assert {:ok, :idle} =
             Local.run_until_idle(
               context.local,
               booking_functions(context.provider, false)
             )

    assert {:ok, root} = Client.get_workflow(context.client, run_id)
    assert root.state == "resolved"

    assert Codec.decode(root.value) == %{
             "status" => "booked",
             "seat" => "12A",
             "reconciled" => true
           }

    assert provider_calls(context.provider) == [{:reconcile, charge_key}]
    assert provider_invocations(context.provider) == ["reconcile"]
    assert provider_events(context.provider) == ["reconcile"]
    assert_interrupted_charge(context.client, run_id)
  end

  test "an interrupted charge reconciles and releases an unpaid booking", context do
    run_id = "booking-interrupted-not-charged"
    charge_key = "#{run_id}/charge"
    seed_interrupted_charge(context, run_id)

    assert {:ok, :idle} =
             Local.run_until_idle(
               context.local,
               booking_functions(context.provider, false)
             )

    assert {:ok, root} = Client.get_workflow(context.client, run_id)
    assert root.state == "resolved"

    assert Codec.decode(root.value) == %{
             "status" => "cancelled",
             "seat" => "12A",
             "seatReleased" => true
           }

    assert provider_calls(context.provider) == [
             {:reconcile, charge_key},
             {:release, "#{run_id}/release"}
           ]

    assert provider_invocations(context.provider) == ["reconcile", "release"]
    assert provider_events(context.provider) == ["reconcile", "release"]
    assert_interrupted_charge(context.client, run_id)
  end

  test "idempotency keys deduplicate repeated effects while the raw log keeps every call",
       %{provider: provider} do
    reserve_key = "repeat/reserve"
    charge_key = "repeat/charge"
    release_key = "repeat/release"

    assert reserve_seat(provider, nil, [reserve_key, "12A"]) == "12A"
    assert reserve_seat(provider, nil, [reserve_key, "12A"]) == "12A"
    assert charge_card(provider, nil, [charge_key, "12A", "4242"]) == "receipt:#{charge_key}"
    assert charge_card(provider, nil, [charge_key, "12A", "4242"]) == "receipt:#{charge_key}"
    assert release_seat(provider, nil, [release_key, "12A"]) == :ok
    assert release_seat(provider, nil, [release_key, "12A"]) == :ok

    assert provider_calls(provider) == [
             {:reserve, reserve_key},
             {:reserve, reserve_key},
             {:charge, charge_key},
             {:charge, charge_key},
             {:release, release_key},
             {:release, release_key}
           ]

    assert provider_events(provider) == ["reserve", "charge", "release"]
  end

  test "a failed child reaches the parent as ChildRejectedError", context do
    parent = self()

    functions = %{
      "child" => {fn _ctx, _args -> raise "declined" end, retry: RetryPolicy.never()},
      "parent" => fn ctx, _args ->
        send(parent, {:child_outcome, Context.run(ctx, "child", [])})
        :ok
      end
    }

    assert {:ok, _root} = Client.start_workflow(context.client, "child-type", "parent")
    assert {:ok, :idle} = Local.run_until_idle(context.local, functions)

    assert_receive {:child_outcome,
                    {:error,
                     %ChildRejectedError{
                       child_id: "child-type/0",
                       state: "rejected",
                       reason: "declined"
                     }}}
  end

  test "suspension unwinds through rescue and after, and replay runs after again", context do
    {:ok, probe} = Agent.start_link(fn -> [] end)
    approval_id = "cleanup-probe/approval"

    functions = %{
      "cleanup_probe" => fn ctx, _args -> cleanup_probe(ctx, probe, approval_id) end
    }

    assert {:ok, _root} = Client.start_workflow(context.client, "cleanup-probe", "cleanup_probe")
    assert {:ok, :idle} = Local.run_until_idle(context.local, functions)
    assert Agent.get(probe, & &1) == ["rescue", "after"]

    assert {:ok, _approval} = Client.resolve_external(context.client, approval_id, true)
    assert {:ok, :idle} = Local.run_until_idle(context.local, functions)
    assert Agent.get(probe, & &1) == ["rescue", "after", "after"]
    assert {:ok, root} = Client.get_workflow(context.client, "cleanup-probe")
    assert Codec.decode(root.value) == %{"status" => "completed"}
  end

  test "a recorded step in after runs during suspension and replay", context do
    run_id = "after-cleanup"
    approval_id = "#{run_id}/approval"
    never = RetryPolicy.never()

    functions = %{
      "after_cleanup" => fn ctx, _args ->
        cleanup_in_after(ctx, approval_id)
      end,
      "release" => {fn ctx, args -> release_seat(context.provider, ctx, args) end, retry: never}
    }

    assert {:ok, _root} = Client.start_workflow(context.client, run_id, "after_cleanup")
    assert {:ok, :idle} = Local.run_until_idle(context.local, functions)

    assert provider_calls(context.provider) == [{:release, "#{run_id}/release"}]
    assert {:ok, release} = Client.get_promise(context.client, "#{run_id}/0")
    assert release.state == "resolved"

    assert {:ok, _approval} = Client.resolve_external(context.client, approval_id, true)
    assert {:ok, :idle} = Local.run_until_idle(context.local, functions)

    assert {:ok, root} = Client.get_workflow(context.client, run_id)
    assert root.state == "resolved"
    assert Codec.decode(root.value) == %{"status" => "completed"}
    assert provider_calls(context.provider) == [{:release, "#{run_id}/release"}]
    assert provider_invocations(context.provider) == ["release"]
  end

  test "the guide shows the tested workflow" do
    guide =
      [__DIR__, "..", "..", "docs", "undoing-completed-steps.md"]
      |> Path.join()
      |> File.read!()

    [_, rest] = String.split(guide, "```elixir\n", parts: 2)
    [documented, _] = String.split(rest, "\n```", parts: 2)

    source = File.read!(__ENV__.file)
    [_, rest] = String.split(source, "  # booking-workflow:start\n", parts: 2)
    [tested, _] = String.split(rest, "\n  # booking-workflow:end", parts: 2)

    assert String.trim(documented) == dedent(tested)
  end

  test "the SDK has no detached child API" do
    exported = exported_functions([Context, Worker, Handle, Client])

    assert Enum.filter([:detached, :detach], &(&1 in exported)) == []
  end

  test "the SDK exposes compensation and no handoff API" do
    exported = exported_functions([Context, Worker, Handle, Client])

    assert :compensate in exported

    forbidden = [
      :compensated,
      :escalate,
      :handoff
    ]

    assert Enum.filter(forbidden, &(&1 in exported)) == []
  end

  test "the SDK exposes durable run cancellation" do
    exported = exported_functions([Client])

    assert :cancel_run in exported
    assert :get_cancellation in exported
    assert :reconcile_cancellation in exported
  end

  defp initial_provider_state do
    %{
      calls: [],
      invocations: [],
      events: [],
      reservations: %{},
      charges: %{},
      releases: MapSet.new(),
      receipts: %{}
    }
  end

  defp append(state, key, value), do: Map.update!(state, key, &(&1 ++ [value]))

  defp reserve_seat(provider, _ctx, [key, seat]) do
    Agent.get_and_update(provider, fn state ->
      state =
        state
        |> append(:calls, {:reserve, key})
        |> append(:invocations, "reserve")

      case Map.fetch(state.reservations, key) do
        {:ok, existing} ->
          {existing, state}

        :error ->
          state =
            state
            |> append(:events, "reserve")
            |> then(&%{&1 | reservations: Map.put(&1.reservations, key, seat)})

          {seat, state}
      end
    end)
  end

  defp charge_card(provider, _ctx, [key, _seat, card]) do
    result =
      Agent.get_and_update(provider, fn state ->
        state =
          state
          |> append(:calls, {:charge, key})
          |> append(:invocations, "charge")

        case Map.fetch(state.charges, key) do
          {:ok, "charged"} ->
            {{:ok, Map.fetch!(state.receipts, key)}, state}

          {:ok, "declined"} ->
            {{:error, :declined}, state}

          :error ->
            if card == "4000" do
              state =
                state
                |> append(:events, "charge")
                |> then(&%{&1 | charges: Map.put(&1.charges, key, "declined")})

              {{:error, :declined}, state}
            else
              receipt = "receipt:#{key}"

              state =
                state
                |> append(:events, "charge")
                |> then(&%{&1 | charges: Map.put(&1.charges, key, "charged")})
                |> then(&%{&1 | receipts: Map.put(&1.receipts, key, receipt)})

              {{:ok, receipt}, state}
            end
        end
      end)

    case result do
      {:ok, receipt} -> receipt
      {:error, :declined} -> raise "card declined"
    end
  end

  defp release_seat(provider, _ctx, [key, _seat]) do
    Agent.get_and_update(provider, fn state ->
      state =
        state
        |> append(:calls, {:release, key})
        |> append(:invocations, "release")

      if MapSet.member?(state.releases, key) do
        {:ok, state}
      else
        state =
          state
          |> append(:events, "release")
          |> then(&%{&1 | releases: MapSet.put(&1.releases, key)})

        {:ok, state}
      end
    end)
  end

  defp reconcile_charge(provider, _ctx, [key]) do
    Agent.get_and_update(provider, fn state ->
      state =
        state
        |> append(:calls, {:reconcile, key})
        |> append(:invocations, "reconcile")
        |> append(:events, "reconcile")

      {Map.get(state.charges, key) == "charged", state}
    end)
  end

  defp record_charge(provider, key) do
    Agent.update(provider, fn state ->
      state
      |> then(&%{&1 | charges: Map.put(&1.charges, key, "charged")})
      |> then(&%{&1 | receipts: Map.put(&1.receipts, key, "receipt:#{key}")})
    end)
  end

  defp provider_calls(provider), do: Agent.get(provider, & &1.calls)
  defp provider_invocations(provider), do: Agent.get(provider, & &1.invocations)
  defp provider_events(provider), do: Agent.get(provider, & &1.events)

  defp booking_functions(provider, charge_idempotent \\ true) do
    never = RetryPolicy.never()

    %{
      "booking" => {&booking_workflow/2, retry: never},
      "reserve" => {fn ctx, args -> reserve_seat(provider, ctx, args) end, retry: never},
      "charge" =>
        {fn ctx, args -> charge_card(provider, ctx, args) end,
         idempotent: charge_idempotent, retry: never},
      "release" => {fn ctx, args -> release_seat(provider, ctx, args) end, retry: never},
      "reconcile" => {fn ctx, args -> reconcile_charge(provider, ctx, args) end, retry: never}
    }
  end

  defp start_booking(context, run_id, card) do
    args = %{"run_id" => run_id, "seat" => "12A", "card" => card}

    assert {:ok, _root} =
             Client.start_workflow(context.client, run_id, "booking", param: Codec.encode([args]))
  end

  defp run_booking(context, run_id, card) do
    start_booking(context, run_id, card)

    assert {:ok, :idle} =
             Local.run_until_idle(context.local, booking_functions(context.provider))

    assert {:ok, root} = Client.get_workflow(context.client, run_id)
    assert root.state == "resolved"
    Codec.decode(root.value)
  end

  defp run_base_steps(local, functions, count) do
    for _ <- 1..count do
      assert {:ok, %{task_id: _task_id}} = Local.run_once(local, functions)
      :erlang.yield()
    end
  end

  defp crash_client(%Client{} = client, crash?) do
    transport =
      fn kind, data ->
        if crash?.(kind, data) do
          {:error, :econnrefused}
        else
          client.transport.(kind, data)
        end
      end

    %{client | transport: transport}
  end

  defp run_task_with_client(local, client, functions, task_id, pid) do
    base = Local.client(local)
    task = Local.snapshot(local).tasks[task_id]

    assert {:ok, acquired} =
             Client.raw_request(base, "task.acquire", %{
               "id" => task_id,
               "version" => task.version,
               "pid" => pid,
               "ttl" => 30_000
             })

    attempts = Attempts.new()

    state = %{
      pid: pid,
      client: client,
      functions: functions,
      worker_address: Client.worker_address(client.group),
      attempts: attempts
    }

    result =
      Worker.run_function(
        task_id,
        acquired.data.task.version,
        acquired.data.promise,
        acquired.data.preload || [],
        state
      )

    :ets.delete(attempts)
    result
  end

  defp seed_interrupted_charge(context, run_id) do
    reserve_key = "#{run_id}/reserve"
    target = Client.worker_address(context.client.group)

    assert {:ok, _reserve} =
             Client.create_promise(context.client, "#{run_id}/0",
               tags: %{"workflow:fn" => "reserve", "workflow:target" => target},
               param: Codec.encode([reserve_key, "12A"]),
               timeout_ms: :infinity
             )

    assert {:ok, _settled} =
             Client.resolve_promise(context.client, "#{run_id}/0", Codec.encode("12A"))

    assert {:ok, _charge} =
             Client.create_promise(context.client, "#{run_id}/1",
               tags: %{"workflow:fn" => "charge", "workflow:target" => target},
               param: Codec.encode(["#{run_id}/charge", "12A", "4242"]),
               timeout_ms: :infinity
             )

    assert {:ok, _marker} =
             Client.create_promise(context.client, "#{run_id}/1/inflight/0",
               tags: %{"workflow:marker" => "inflight"},
               timeout_ms: :infinity
             )

    start_booking(context, run_id, "4242")
  end

  defp assert_interrupted_charge(client, run_id) do
    assert {:ok, charge} = Client.get_promise(client, "#{run_id}/1")
    assert charge.state == "rejected"
    assert charge.value[:headers] == %{"workflow:error" => "interrupted"}
  end

  defp cleanup_probe(ctx, probe, approval_id) do
    try do
      {:ok, _decision} = Context.external(ctx, approval_id)
      %{"status" => "completed"}
    rescue
      error in SuspendError ->
        Agent.update(probe, &(&1 ++ ["rescue"]))
        reraise error, __STACKTRACE__
    after
      Agent.update(probe, &(&1 ++ ["after"]))
    end
  end

  defp cleanup_in_after(ctx, approval_id) do
    try do
      {:ok, _decision} = Context.external(ctx, approval_id)
      %{"status" => "completed"}
    after
      {:ok, _} = Context.run(ctx, "release", ["after-cleanup/release", "12A"])
    end
  end

  defp exported_functions(modules) do
    Enum.flat_map(modules, fn module -> module.__info__(:functions) end)
    |> Keyword.keys()
  end

  defp dedent(text) do
    text
    |> String.split("\n")
    |> Enum.map(fn
      "  " <> line -> line
      line -> line
    end)
    |> Enum.join("\n")
    |> String.trim()
  end
end
