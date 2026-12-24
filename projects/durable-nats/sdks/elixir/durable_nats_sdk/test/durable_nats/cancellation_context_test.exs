defmodule DurableNats.CancellationContextTest do
  use ExUnit.Case, async: true

  # Upper bound for events that are expected to arrive. It only caps a hang and
  # is generous so a starved host does not turn slow into failed.
  @hang_timeout_ms 30_000

  alias DurableNats.{
    CleanupHookAlreadyRegisteredError,
    Client,
    Context,
    RunCanceledError
  }

  alias DurableNats.Cancellation.Observer

  defp success_response(kind, record_overrides \\ %{}) do
    record =
      Map.merge(
        %{
          "id" => "run",
          "cancelId" => "cancel-1",
          "rootId" => "run",
          "rootCancelId" => "cancel-1",
          "stage" => "acknowledged",
          "winner" => "canceled",
          "reason" => %{"version" => 1, "code" => "stop", "detail" => ""},
          "lease" => %{"pid" => "worker", "version" => 1},
          "effect" => %{"certainty" => "unknown", "evidence" => "unknown"},
          "worker" => %{
            "pid" => "worker",
            "version" => 1,
            "effect" => %{"certainty" => "unknown", "evidence" => "unknown"},
            "cleanup" => %{"outcome" => "completed"},
            "acknowledgedAt" => 1
          },
          "rootState" => "rejected_canceled"
        },
        record_overrides
      )

    data =
      case kind do
        "cancel.request" ->
          %{"cancellation" => record, "promise" => promise(), "created" => true}

        _ ->
          %{"cancellation" => record, "promise" => promise()}
      end

    {:ok, %{data: data}}
  end

  defp promise do
    %{
      "id" => "run",
      "state" => "rejected_canceled",
      "param" => %{},
      "value" => %{},
      "tags" => %{},
      "timeoutAt" => 0,
      "createdAt" => 0
    }
  end

  defp transport(parent, opts \\ []) do
    notify_context = Keyword.get(opts, :notify_context, false)
    ack_failure = Keyword.get(opts, :ack_failure)

    fn kind, data ->
      if notify_context and kind != "cancel.ack" do
        send(parent, {:context_write, kind, data})
      end

      if kind == "cancel.ack" do
        send(parent, {:ack_request, data})

        case ack_failure do
          nil -> success_response(kind)
          :once -> {:error, :timeout}
          :conflict -> {:error, {409, "cancel.ack", %{"code" => "ack_conflict"}}}
          fun when is_function(fun, 1) -> fun.(data)
        end
      else
        success_response(kind)
      end
    end
  end

  defp start_observer(transport, opts \\ []) do
    supervisor =
      start_supervised!({Task.Supervisor, []}, id: {:cleanup_supervisor, make_ref()})

    owner = self()

    start_supervised!(
      {Observer,
       [
         run_id: Keyword.get(opts, :run_id, "run"),
         lease_pid: Keyword.get(opts, :lease_pid, "worker"),
         lease_version: Keyword.get(opts, :lease_version, 1),
         client: %Client{origin: "test", transport: transport, request_timeout_ms: 100},
         supervisor: supervisor,
         cleanup_timeout_ms: Keyword.get(opts, :cleanup_timeout_ms, @hang_timeout_ms),
         transport: transport,
         owner: owner
       ]},
      id: {:cancellation_observer, make_ref()}
    )
  end

  defp start_context(transport, observer) do
    {:ok, ctx} =
      Context.start_link(
        "run",
        1,
        [],
        %Client{origin: "test", transport: transport, request_timeout_ms: 100},
        "nats://workers.test",
        cancellation: observer
      )

    ctx
  end

  defp observe(observer, lease \\ %{"pid" => "worker", "version" => 1}) do
    Observer.observe_notice(observer, %{
      "id" => "run",
      "cancelId" => "cancel-1",
      "stage" => "worker_observed",
      "reason" => %{"version" => 1, "code" => "stop", "detail" => ""},
      "lease" => lease,
      "effect" => %{"certainty" => "unknown"},
      "acceptedAt" => 1
    })
  end

  defp assert_notice_ignored(lease) do
    parent = self()
    transport = transport(parent)
    observer = start_observer(transport)
    ctx = start_context(transport, observer)

    :ok =
      Context.register_cleanup_hook(ctx, fn ->
        send(parent, :cleanup_ran)
      end)

    observe(observer, lease)

    assert Context.canceled?(ctx) == false
    refute_receive :cleanup_ran, 100
    refute_receive {:ack_request, _}, 100
  end

  test "a heartbeat notice sets the context flag and the next durable operation raises" do
    parent = self()
    transport = transport(parent, notify_context: true)
    observer = start_observer(transport)
    ctx = start_context(transport, observer)

    assert Context.canceled?(ctx) == false
    observe(observer)
    assert Context.canceled?(ctx) == true
    assert %DurableNats.Cancellation.Notice{} = Context.cancellation(ctx)

    operations = [
      fn -> Context.run(ctx, "child", []) end,
      fn -> Context.sleep(ctx, 1) end,
      fn -> Context.external(ctx, "approval") end,
      fn -> Context.race(ctx, [{:external, "approval"}]) end,
      fn -> Context.wait_for(ctx, {:external, "approval"}, timeout_ms: 1) end,
      fn -> Context.signal_bind(ctx, "inbox", 1) end,
      fn -> Context.signal_receive(ctx, "inbox", "signal") end,
      fn -> Context.version(ctx, "change", 1) end,
      fn -> Context.now(ctx) end,
      fn -> Context.random(ctx) end,
      fn -> Context.uuid(ctx) end
    ]

    for operation <- operations do
      assert_raise RunCanceledError, fn -> operation.() end
    end

    refute_receive {:context_write, _, _}, 100
    assert_receive {:ack_request, _}, @hang_timeout_ms
  end

  test "a heartbeat notice without a lease is ignored by a stale worker" do
    parent = self()
    transport = transport(parent)
    observer = start_observer(transport)
    ctx = start_context(transport, observer)

    :ok =
      Context.register_cleanup_hook(ctx, fn ->
        send(parent, :cleanup_ran)
      end)

    Observer.observe_notice(observer, %{
      "id" => "run",
      "cancelId" => "cancel-1",
      "stage" => "accepted",
      "reason" => %{"version" => 1, "code" => "stop", "detail" => ""},
      "lease" => nil,
      "effect" => %{"certainty" => "none"},
      "acceptedAt" => 1
    })

    assert Context.canceled?(ctx) == false
    refute_receive :cleanup_ran, 100
    refute_receive {:ack_request, _}, 100
  end

  test "a heartbeat notice for a different lease pid is ignored" do
    assert_notice_ignored(%{"pid" => "other", "version" => 1})
  end

  test "a heartbeat notice for a different lease version is ignored" do
    assert_notice_ignored(%{"pid" => "worker", "version" => 2})
  end

  test "a second cleanup hook registration is a typed error" do
    transport = transport(self())
    observer = start_observer(transport)
    ctx = start_context(transport, observer)

    assert :ok = Context.register_cleanup_hook(ctx, fn -> :ok end)

    assert_raise CleanupHookAlreadyRegisteredError, fn ->
      Context.on_cancel(ctx, fn -> :ok end)
    end
  end

  test "a cleanup hook cannot be registered after cancellation is observed" do
    parent = self()
    transport = transport(parent)
    observer = start_observer(transport)
    ctx = start_context(transport, observer)

    observe(observer)

    assert_raise RunCanceledError, fn ->
      Context.register_cleanup_hook(ctx, fn ->
        send(parent, :late_cleanup)
      end)
    end

    assert :sys.get_state(observer).hook == nil
    refute_receive :late_cleanup, 100
  end

  test "a parent_canceled observation names the parent and starts acknowledgement" do
    parent = self()
    transport = transport(parent)
    observer = start_observer(transport)

    Observer.observe_parent(observer, "parent-run")

    assert Observer.canceled?(observer)
    assert Observer.parent_id(observer) == "parent-run"
    assert_receive {:ack_request, ack}, @hang_timeout_ms
    assert ack["id"] == "run"
    assert ack["pid"] == "worker"
    assert ack["version"] == 1
  end

  test "a parent_canceled child create marks the running context canceled" do
    parent = self()

    transport =
      fn
        "task.fence", _data ->
          {:ok, %{data: %{action: %{head: %{status: 409}, data: %{"code" => "parent_canceled"}}}}}

        "cancel.ack", data ->
          send(parent, {:ack_request, data})
          success_response("cancel.ack")

        kind, _data ->
          success_response(kind)
      end

    observer = start_observer(transport)
    ctx = start_context(transport, observer)

    assert_raise DurableNats.ParentCanceledError, fn ->
      Context.run(ctx, "child", [])
    end

    assert Context.canceled?(ctx)
    assert Context.cancellation_parent(ctx) == "run"

    assert_raise RunCanceledError, fn ->
      Context.sleep(ctx, 1)
    end

    assert_receive {:ack_request, _}, @hang_timeout_ms
  end

  test "cleanup outcomes are acknowledged once with their effect evidence" do
    for {name, hook, expected_outcome, expected_certainty, expected_evidence} <- [
          {"completed", fn -> {:completed, "provider receipt"} end, "completed", "completed",
           "provider receipt"},
          {"failed raise", fn -> raise "boom" end, "failed", "unknown", nil},
          {"failed error", fn -> {:error, :nope} end, "failed", "unknown", nil},
          {"timed out", fn -> Process.sleep(:infinity) end, "timed_out", "unknown", nil},
          {"no effect", fn -> {:none, "provider has no charge"} end, "completed", "none",
           "provider has no charge"}
        ] do
      parent = self()
      transport = transport(parent)
      cleanup_timeout_ms = if name == "timed out", do: 20, else: @hang_timeout_ms
      observer = start_observer(transport, cleanup_timeout_ms: cleanup_timeout_ms)

      if hook do
        :ok = Observer.register_hook(observer, hook)
      end

      observe(observer)
      observe(observer)

      assert_receive {:ack_request, ack}, @hang_timeout_ms

      assert ack["cleanup"] == %{"outcome" => expected_outcome}, name
      assert ack["effect"]["certainty"] == expected_certainty, name

      if expected_evidence do
        assert ack["effect"]["evidence"] == expected_evidence, name
      else
        assert ack["effect"]["certainty"] == "unknown", name
        assert is_binary(ack["effect"]["evidence"]), name
      end

      refute_receive {:ack_request, _}, 100
    end
  end

  test "a hook that returns a value without effect evidence completes with unknown effect" do
    parent = self()
    transport = transport(parent)
    observer = start_observer(transport)
    :ok = Observer.register_hook(observer, fn -> :ok end)

    observe(observer)

    assert_receive {:ack_request, ack}, @hang_timeout_ms
    assert ack["cleanup"] == %{"outcome" => "completed"}
    assert ack["effect"]["certainty"] == "unknown"
    assert is_binary(ack["effect"]["evidence"])
  end

  test "no cleanup hook records skipped with unknown effect" do
    parent = self()
    transport = transport(parent)
    observer = start_observer(transport)

    observe(observer)

    assert_receive {:ack_request, ack}, @hang_timeout_ms
    assert ack["cleanup"] == %{"outcome" => "skipped"}
    assert ack["effect"]["certainty"] == "unknown"
    assert is_binary(ack["effect"]["evidence"])
  end

  test "a transport failure retries the identical acknowledgement body" do
    parent = self()
    {:ok, attempts} = Agent.start_link(fn -> 0 end)

    transport =
      fn kind, data ->
        if kind == "cancel.ack" do
          send(parent, {:ack_request, data})
          attempt = Agent.get_and_update(attempts, fn n -> {n + 1, n + 1} end)
          if attempt == 1, do: {:error, :timeout}, else: success_response(kind)
        else
          success_response(kind)
        end
      end

    observer = start_observer(transport)
    observe(observer)

    assert_receive {:ack_request, first}, @hang_timeout_ms
    assert_receive {:ack_request, second}, @hang_timeout_ms
    assert first == second
    refute_receive {:ack_request, _}, 100
  end

  test "an acknowledgement conflict is not retried" do
    parent = self()
    transport = transport(parent, ack_failure: :conflict)
    observer = start_observer(transport)

    observe(observer)

    assert_receive {:ack_request, _}, @hang_timeout_ms
    refute_receive {:ack_request, _}, 100
  end

  test "an acknowledgement starts once even if cleanup completes twice" do
    parent = self()
    transport = transport(parent)
    observer = start_observer(transport)

    observe(observer)
    assert_receive {:ack_request, _}, @hang_timeout_ms

    :sys.replace_state(observer, fn state -> %{state | cleanup_done: false} end)
    GenServer.cast(observer, {:cleanup_result, :completed, {:completed, "again"}})

    refute_receive {:ack_request, _}, 200
  end

  test "late discovery observes only a matching lease and reads once" do
    parent = self()

    transport =
      fn
        "cancel.get", _data ->
          send(parent, :cancel_get)

          success_response("cancel.get", %{
            "lease" => %{"pid" => "worker", "version" => 1}
          })

        "cancel.ack", data ->
          send(parent, {:ack_request, data})
          success_response("cancel.ack")
      end

    observer = start_observer(transport)

    assert Observer.discover(observer) == :observed
    assert Observer.canceled?(observer)
    assert_receive {:ack_request, _}, @hang_timeout_ms

    assert Observer.discover(observer) == :not_observed
    assert_receive :cancel_get, @hang_timeout_ms
    refute_receive :cancel_get, 100
  end

  test "late discovery ignores a different lease" do
    transport =
      fn
        "cancel.get", _data ->
          success_response("cancel.get", %{
            "lease" => %{"pid" => "other", "version" => 9}
          })

        kind, _data ->
          success_response(kind)
      end

    observer = start_observer(transport)

    assert Observer.discover(observer) == :not_observed
    refute Observer.canceled?(observer)
    refute_receive {:ack_request, _}, 100
  end

  test "late discovery reads at most once after an unconfirmed cancellation" do
    parent = self()

    transport =
      fn
        "cancel.get", _data ->
          send(parent, :cancel_get)

          success_response("cancel.get", %{
            "lease" => %{"pid" => "other", "version" => 9}
          })

        kind, _data ->
          success_response(kind)
      end

    observer = start_observer(transport)

    assert Observer.discover(observer) == :not_observed
    assert Observer.discover(observer) == :not_observed

    assert_receive :cancel_get, @hang_timeout_ms
    refute_receive :cancel_get, 100
    refute_receive {:ack_request, _}, 100
  end

  test "a failing late cancellation read is attempted once" do
    parent = self()

    transport =
      fn
        "cancel.get", _data ->
          send(parent, :cancel_get)
          {:error, :timeout}

        kind, _data ->
          success_response(kind)
      end

    observer = start_observer(transport)

    assert Observer.discover(observer) == :not_observed

    assert_receive :cancel_get, @hang_timeout_ms
    refute_receive :cancel_get, 100
    refute_receive {:ack_request, _}, 100
  end

  test "late discovery treats not_found as no cancellation" do
    transport =
      fn
        "cancel.get", _data ->
          {:error, {404, "cancel.get", %{"code" => "not_found"}}}

        kind, _data ->
          success_response(kind)
      end

    observer = start_observer(transport)

    assert Observer.discover(observer) == :not_observed
    refute Observer.canceled?(observer)
    refute_receive {:ack_request, _}, 100
  end
end
