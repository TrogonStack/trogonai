defmodule DurableNats.CancellationWorkerTest do
  use ExUnit.Case, async: false

  alias DurableNats.{Attempts, Client, Codec, Context, RunCanceledError, Worker}
  alias DurableNats.Cancellation.Observer

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(owner), do: GenServer.start_link(__MODULE__, owner)

    @impl true
    def init(owner), do: {:ok, owner}

    @impl true
    def handle_call({:subscribe, _subject, _group}, _from, owner) do
      {:reply, {:ok, make_ref()}, owner}
    end

    def handle_call({:unsubscribe, _subscription_id}, _from, owner) do
      {:reply, :ok, owner}
    end
  end

  test "a heartbeat cancellation notice sets the context flag and stops the next durable operation" do
    owner = self()
    {:ok, nats} = FakeNats.start_link(owner)

    transport =
      fn
        "task.acquire", %{"id" => id} ->
          {:ok,
           %{
             data: %{
               task: %{version: 1},
               promise: %{id: id, tags: %{"workflow:fn" => "fun"}, param: %{}}
             }
           }}

        "task.heartbeat", _data ->
          {:ok,
           %{
             data: %{
               cancellations: [
                 %{
                   id: "run",
                   cancelId: "cancel-1",
                   stage: "worker_observed",
                   reason: %{version: 1, code: "stop", detail: ""},
                   lease: %{pid: "worker", version: 1},
                   effect: %{certainty: "unknown"},
                   acceptedAt: 1
                 }
               ]
             }
           }}

        "cancel.ack", data ->
          send(owner, {:ack, data})

          {:ok,
           %{
             data: %{
               cancellation: %{
                 id: "run",
                 cancelId: "cancel-1",
                 rootId: "run",
                 rootCancelId: "cancel-1",
                 stage: "acknowledged",
                 winner: "canceled",
                 reason: %{version: 1, code: "stop", detail: ""},
                 lease: %{pid: "worker", version: 1},
                 effect: %{certainty: "completed", evidence: "heartbeat cleanup"},
                 worker: %{
                   pid: "worker",
                   version: 1,
                   effect: %{certainty: "completed", evidence: "heartbeat cleanup"},
                   cleanup: %{outcome: "completed"},
                   acknowledgedAt: 1
                 },
                 rootState: "rejected_canceled"
               },
               promise: %{id: "run", state: "rejected_canceled"}
             }
           }}

        "promise.get", _data ->
          {:error, {404, "promise.get", "not found"}}

        "promise.create", data ->
          if data["tags"]["workflow:marker"] == "inflight" do
            send(owner, {:marker_create, data})
          end

          {:ok,
           %{
             data: %{
               promise: %{
                 id: data["id"],
                 state: "pending",
                 param: data["param"],
                 value: %{},
                 tags: data["tags"],
                 timeoutAt: 0,
                 createdAt: 0
               }
             }
           }}

        _kind, _data ->
          {:ok, %{data: %{}}}
      end

    client = %Client{
      group: "cancel-worker",
      origin: "cancel-worker",
      http_url: "http://unused",
      lazy_nats: nats,
      transport: transport
    }

    functions = %{
      "fun" =>
        {fn ctx, _args ->
           :ok =
             Context.register_cleanup_hook(ctx, fn ->
               send(owner, :heartbeat_cleanup)
               {:completed, "heartbeat cleanup"}
             end)

           send(owner, {:handler_ctx, ctx, self()})

           receive do
             :finish -> :done
           end

           try do
             Context.run(ctx, "child", [])
           rescue
             error in RunCanceledError ->
               send(owner, {:next_operation_error, error})
               :stopped
           end
         end, [idempotent: false]}
    }

    {:ok, worker} =
      Worker.start_link(client, functions,
        group: "cancel-worker",
        pid: "worker",
        ttl: 2_000
      )

    on_exit(fn ->
      if Process.alive?(worker) do
        try do
          Worker.stop(worker, 1_000)
        catch
          :exit, _ -> :ok
        end
      end
    end)

    body = Jason.encode!(%{kind: "execute", data: %{task: %{id: "run", version: 0}}})
    send(worker, {:msg, %{body: body}})

    assert_receive {:handler_ctx, ctx, handler_pid}, 2_000
    assert_receive {:marker_create, marker}, 2_000
    assert marker["tags"] == %{"workflow:marker" => "inflight"}
    wait_until(fn -> Context.canceled?(ctx) end)

    assert Context.canceled?(ctx)
    assert_receive :heartbeat_cleanup, 2_000
    assert_receive {:ack, ack}, 2_000
    assert ack["cleanup"] == %{"outcome" => "completed"}
    assert ack["effect"]["evidence"] == "heartbeat cleanup"

    send(handler_pid, :finish)

    assert_receive {:next_operation_error, %RunCanceledError{run_id: "run"}}, 2_000
  end

  test "a task.suspend lease loss discovers a matching cancellation" do
    owner = self()

    transport =
      fn
        "promise.get", _data ->
          {:error, {404, "promise.get", "not found"}}

        "task.suspend", _data ->
          send(owner, :suspend_request)
          {:error, {409, "task.suspend", "conflict"}}

        "cancel.get", _data ->
          send(owner, :cancel_get)
          cancellation_reply("wf", "worker", 1)

        "cancel.ack", data ->
          send(owner, {:ack, data})
          cancellation_reply("wf", "worker", 1)

        _kind, _data ->
          {:ok, %{data: %{}}}
      end

    client = %Client{
      origin: "cancel-worker",
      transport: transport,
      request_timeout_ms: 100
    }

    observer = start_cancellation_observer(client, transport, "wf", owner)

    hook = fn ->
      send(owner, :suspend_cleanup)
      {:completed, "suspend cleanup"}
    end

    assert run_suspend_lease_loss(client, observer, hook) == :ok

    assert_receive :suspend_request, 1_000
    assert_receive :cancel_get, 1_000
    assert_receive :suspend_cleanup, 1_000
    assert_receive {:ack, ack}, 1_000
    assert ack["id"] == "wf"
    assert ack["pid"] == "worker"
    assert ack["version"] == 1
    assert ack["cleanup"] == %{"outcome" => "completed"}
    assert ack["effect"]["evidence"] == "suspend cleanup"
  end

  test "late discovery ignores a matching lease whose winner is not canceled" do
    owner = self()

    transport =
      fn
        "promise.get", _data ->
          {:error, {404, "promise.get", "not found"}}

        "task.suspend", _data ->
          send(owner, :suspend_request)
          {:error, {409, "task.suspend", "conflict"}}

        "cancel.get", _data ->
          send(owner, :cancel_get)
          cancellation_reply("wf", "worker", 1, "completed")

        "cancel.ack", data ->
          send(owner, {:ack, data})
          cancellation_reply("wf", "worker", 1)

        _kind, _data ->
          {:ok, %{data: %{}}}
      end

    client = %Client{
      origin: "cancel-worker",
      transport: transport,
      request_timeout_ms: 100
    }

    observer = start_cancellation_observer(client, transport, "wf", owner)

    hook = fn ->
      send(owner, :unexpected_cleanup)
      {:completed, "unexpected"}
    end

    assert run_suspend_lease_loss(client, observer, hook) == :ok

    assert_receive :suspend_request, 1_000
    assert_receive :cancel_get, 1_000
    refute Observer.canceled?(observer)
    refute_receive :unexpected_cleanup, 100
    refute_receive {:ack, _}, 100
  end

  test "a journal load parent_canceled refusal observes the parent and acknowledges" do
    owner = self()

    parent_error = %DurableNats.ParentCanceledError{
      parent: "parent-run",
      parent_id: "parent-run",
      status: 409,
      kind: "promise.get",
      data: %{"code" => "parent_canceled"}
    }

    transport =
      fn
        "promise.get", _data ->
          send(owner, :journal_read)
          {:error, parent_error}

        "cancel.ack", data ->
          send(owner, {:ack, data})
          cancellation_reply("child", "worker", 1)

        _kind, _data ->
          {:ok, %{data: %{}}}
      end

    client = %Client{
      origin: "cancel-worker",
      transport: transport,
      request_timeout_ms: 100
    }

    observer = start_cancellation_observer(client, transport, "child", owner)

    functions = %{
      "child" => fn _ctx, _args ->
        send(owner, :handler_invoked)
      end
    }

    state = %{
      client: client,
      functions: functions,
      worker_address: "nats://workers.test",
      attempts: Attempts.new(),
      cancellation: observer
    }

    promise = %{id: "child", tags: %{"workflow:fn" => "child"}, param: Codec.encode([])}

    assert Worker.run_function("child", 1, promise, [], state) == :ok

    assert_receive :journal_read, 1_000
    assert Observer.canceled?(observer)
    assert Observer.parent_id(observer) == "parent-run"
    assert_receive {:ack, ack}, 1_000
    assert ack["id"] == "child"
    assert ack["pid"] == "worker"
    assert ack["version"] == 1
    assert ack["cleanup"] == %{"outcome" => "skipped"}
    assert ack["effect"]["certainty"] == "unknown"
    refute_receive :handler_invoked, 100
  end

  defp start_cancellation_observer(client, transport, run_id, owner) do
    supervisor =
      start_supervised!({Task.Supervisor, []}, id: {:cleanup_supervisor, make_ref()})

    {:ok, observer} =
      Observer.start(
        run_id: run_id,
        lease_pid: "worker",
        lease_version: 1,
        client: client,
        supervisor: supervisor,
        cleanup_timeout_ms: 100,
        transport: transport,
        owner: owner
      )

    observer
  end

  defp run_suspend_lease_loss(client, observer, hook) do
    functions = %{
      "wf" =>
        {fn ctx, _args ->
           :ok = Context.register_cleanup_hook(ctx, hook)
           raise DurableNats.SuspendError, child_id: "wf/0"
         end, []}
    }

    state = %{
      client: client,
      functions: functions,
      worker_address: "nats://workers.test",
      attempts: Attempts.new(),
      cancellation: observer
    }

    promise = %{id: "wf", tags: %{"workflow:fn" => "wf"}, param: Codec.encode([])}

    Worker.run_function("wf", 1, promise, [], state)
  end

  defp cancellation_reply(id, pid, version, winner \\ "canceled") do
    {:ok,
     %{
       data: %{
         "cancellation" => %{
           "id" => id,
           "cancelId" => "cancel-1",
           "rootId" => id,
           "rootCancelId" => "cancel-1",
           "stage" => "worker_observed",
           "winner" => winner,
           "reason" => %{"version" => 1, "code" => "stop", "detail" => ""},
           "lease" => %{"pid" => pid, "version" => version},
           "effect" => %{"certainty" => "unknown"},
           "rootState" => "rejected_canceled"
         },
         "promise" => %{
           "id" => id,
           "state" => "rejected_canceled",
           "param" => %{},
           "value" => %{},
           "tags" => %{},
           "timeoutAt" => 0,
           "createdAt" => 0
         }
       }
     }}
  end

  defp wait_until(fun, timeout_ms \\ 3_000) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_until(fun, deadline)
  end

  defp do_wait_until(fun, deadline) do
    cond do
      fun.() ->
        :ok

      System.monotonic_time(:millisecond) >= deadline ->
        flunk("condition not met")

      true ->
        Process.sleep(25)
        do_wait_until(fun, deadline)
    end
  end
end
