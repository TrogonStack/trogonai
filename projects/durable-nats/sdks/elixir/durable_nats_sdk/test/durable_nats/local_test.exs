defmodule DurableNats.LocalTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Client, Codec, Context, Handle, Local}

  setup do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    %{local: local, client: Local.client(local)}
  end

  test "unsupported operations have a typed error and an explicit capability flag", %{
    local: local,
    client: client
  } do
    assert Local.capability?(:durable_timers)
    assert Local.capability?(:controllable_clock)
    assert Local.capability?(:payload_limit)
    refute Local.capability?(:schedules)
    refute Local.capability?("schedule.create")
    assert Local.operation_capability("schedule.create") == :schedules

    before = Local.snapshot(local)

    assert {:error, %Local.UnsupportedOperationError{} = error} =
             Client.create_schedule(client, "schedule", "* * * * *", "promise", 1_000)

    assert error.operation == "schedule.create"
    assert error.capability == :schedules
    assert Local.snapshot(local) == before

    assert Enum.any?(Local.operation_log(local), fn entry ->
             entry.kind == "schedule.create" and entry.outcome == :error
           end)
  end

  test "the local client has no network endpoint", %{local: local} do
    client = Local.client(local)

    assert client.http_url == nil
    assert client.lazy_nats == nil
    assert is_function(client.transport, 2)
    assert client.clock_ms.() == Local.now(local)
    assert :ok = Client.stop(client)
  end

  test "retry accounting is an explicit local capability gap" do
    assert Local.capability?(:task_retry_accounting) == false
    assert Local.capability?("task.retry_accounting.v1") == false
    assert Local.operation_capability("task.release") == :task_release

    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    before = Local.snapshot(local)

    assert {:error, %Local.UnsupportedOperationError{} = error} =
             Client.raw_request(client, "task.release", %{
               "id" => "wf",
               "version" => 1,
               "retry" => %{
                 "policyId" => "policy-a",
                 "failureClass" => "business",
                 "retryAfter" => 0
               }
             })

    assert error.operation == "task.release"
    assert error.capability == :task_retry_accounting
    assert Local.snapshot(local) == before
  end

  test "operation flags match the implemented request surface" do
    for operation <- [
          "promise.get",
          "promise.search",
          "promise.create",
          "promise.settle",
          "promise.register_callback",
          "task.get",
          "task.create",
          "task.acquire",
          "task.release",
          "task.suspend",
          "task.fulfill",
          "task.heartbeat",
          "task.fence",
          "worker.announce",
          "run.inspect",
          "compensation.begin",
          "compensation.action_report",
          "compensation.intervention_open",
          "compensation.resolve",
          "compensation.get",
          "cancel.request"
        ] do
      assert Local.capability?(operation), "#{operation} should be supported"
    end

    for operation <- [
          "promise.register_listener",
          "task.halt",
          "task.continue",
          "task.search",
          "schedule.create",
          "schedule.get",
          "schedule.delete",
          "schedule.search",
          "engine.info",
          "debug.start"
        ] do
      refute Local.capability?(operation), "#{operation} should be unsupported"
    end

    assert Local.capability?("promise.settlement_sequence.v1")
    assert Local.capability?("task.attempt.v1")
    assert Local.capability?("run.compensation.v1")
    refute Local.capability?("task.retry_accounting.v1")
  end

  test "worker announce is acknowledged without retaining a roster", %{local: local} do
    assert Local.capability?("worker.announce")

    before = Local.snapshot(local)

    assert {:ok, %{head: %{status: 200}, data: %{}}} =
             Local.request(local, "worker.announce", %{
               "group" => "local",
               "declaration" => [%{"function" => "work", "version" => "v1"}]
             })

    assert Local.snapshot(local) == before

    assert {:error, {400, "worker.announce", "worker announce group must not be empty"}} =
             Local.request(local, "worker.announce", %{
               "group" => "",
               "declaration" => []
             })

    assert Local.snapshot(local) == before
  end

  test "handle result polls without a listener", %{client: client} do
    assert {:ok, _promise} = Client.create_promise(client, "poll-only", timeout_ms: :infinity)
    task = Task.async(fn -> Handle.result(Handle.new("poll-only", client), 30_000) end)

    Process.sleep(20)
    assert {:ok, _settled} = Client.resolve_promise(client, "poll-only", Codec.encode("done"))
    assert {:ok, settled} = Task.await(task, 31_000)
    assert settled.state == "resolved"
    assert Codec.decode(settled.value) == "done"
  end

  test "the payload limit returns the typed error and leaves state unchanged" do
    {:ok, local} = Local.start_link(now_ms: 1_000, payload_limit: 512)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    oversized = Codec.encode(String.duplicate("x", 600))

    assert {:error, %DurableNats.PayloadTooLargeError{} = error} =
             Client.create_promise(client, "oversized", param: oversized)

    assert error.code == "payload_too_large"
    assert error.operation == "promise.create"
    assert error.kind == :state
    assert error.limit == 512
    assert error.size > 512
    assert {:error, {404, "promise.get", "not found"}} = Client.get_promise(client, "oversized")
    assert Local.payload_size(local) <= 512
  end

  test "an unbounded payload limit is explicit" do
    {:ok, local} = Local.start_link(now_ms: 1_000, payload_limit: :infinity)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    assert Local.payload_limit(local) == :infinity

    assert {:ok, _promise} =
             Client.create_promise(client, "large",
               param: Codec.encode(String.duplicate("x", 2_000))
             )
  end

  test "timers settle on the controllable clock without a wall-clock sleep" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    functions = %{
      "sleeper" => fn ctx, _args ->
        {:ok, _} = Context.sleep(ctx, 5_000)
        :done
      end
    }

    {:ok, root} = Client.start_workflow(client, "timer-workflow", "sleeper")
    assert {:ok, :idle} = Local.run_until_idle(local, functions)

    timer = Local.snapshot(local).promises["timer-workflow/0"]
    assert timer.state == "pending"
    assert timer.timeoutAt == 6_000

    Process.sleep(25)
    assert Local.snapshot(local).promises["timer-workflow/0"].state == "pending"

    started = System.monotonic_time(:millisecond)
    assert {:ok, ["timer-workflow/0"]} = Local.advance(local, 5_000)
    elapsed = System.monotonic_time(:millisecond) - started

    # Advancing five virtual seconds must not take five real ones.
    assert elapsed < 5_000
    assert Local.snapshot(local).promises["timer-workflow/0"].state == "resolved"

    assert {:ok, :idle} = Local.run_until_idle(local, functions)
    assert {:ok, settled} = Client.get_workflow(client, root.id)
    assert settled.state == "resolved"
    assert Codec.decode(settled.value) == "done"
  end

  test "the promise map stops at its configured bound" do
    {:ok, local} = Local.start_link(now_ms: 1_000, max_promises: 1)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    assert {:ok, _} = Client.create_promise(client, "plain")

    assert {:error, %Local.CapacityError{resource: :promises, limit: 1}} =
             Client.create_promise(client, "another")

    assert map_size(Local.snapshot(local).promises) == 1
  end

  test "the task map stops at its configured bound without a partial promise" do
    {:ok, local} = Local.start_link(now_ms: 1_000, max_promises: 10, max_tasks: 1)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    assert {:ok, _} = Client.start_workflow(client, "targeted", "wf")

    assert {:error, %Local.CapacityError{resource: :tasks, limit: 1}} =
             Client.start_workflow(client, "another-targeted", "wf")

    assert map_size(Local.snapshot(local).promises) == 1
    assert map_size(Local.snapshot(local).tasks) == 1
  end

  test "callback registrations are deduplicated and bounded" do
    {:ok, local} = Local.start_link(now_ms: 1_000, max_callbacks: 1)
    on_exit(fn -> Local.stop(local) end)

    for id <- ["external", "awaiter-a", "awaiter-b"] do
      tags =
        if id == "external" do
          %{"workflow:external" => "true"}
        else
          %{"workflow:target" => "nats://workers.local"}
        end

      assert {:ok, _} =
               Local.request(local, "promise.create", %{
                 "id" => id,
                 "timeoutAt" => 10_000,
                 "param" => %{},
                 "tags" => tags
               })
    end

    assert {:ok, _} =
             Local.request(local, "promise.register_callback", %{
               "awaited" => "external",
               "awaiter" => "awaiter-a"
             })

    assert {:ok, _} =
             Local.request(local, "promise.register_callback", %{
               "awaited" => "external",
               "awaiter" => "awaiter-a"
             })

    assert {:error, %Local.CapacityError{resource: :callbacks, limit: 1}} =
             Local.request(local, "promise.register_callback", %{
               "awaited" => "external",
               "awaiter" => "awaiter-b"
             })

    assert MapSet.size(Local.snapshot(local).callbacks["external"]) == 1
  end

  test "the operation log is bounded" do
    {:ok, local} = Local.start_link(now_ms: 1_000, max_operation_log: 2)
    on_exit(fn -> Local.stop(local) end)

    for id <- ["a", "b", "c"] do
      assert {:error, {404, "promise.get", "not found"}} =
               Local.request(local, "promise.get", %{"id" => id})
    end

    assert Enum.map(Local.operation_log(local), & &1.kind) == ["promise.get", "promise.get"]
    assert length(Local.operation_log(local)) == 2
  end

  test "a local run stops at its execution bound" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)
    functions = %{"quick" => fn _ctx, _args -> :done end}

    for id <- ["bounded-a", "bounded-b"] do
      assert {:ok, _} = Client.start_workflow(client, id, "quick")
    end

    assert {:error, %Local.RunLimitError{limit: 1}} =
             Local.run_until_idle(local, functions, max_runs: 1)

    states =
      for id <- ["bounded-a", "bounded-b"] do
        {:ok, promise} = Client.get_workflow(client, id)
        promise.state
      end

    assert Enum.sort(states) == ["pending", "resolved"]
  end

  test "local API arguments and option types are checked" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)

    assert_raise FunctionClauseError, fn -> apply(Local, :request, [local, 123, %{}]) end

    assert_raise FunctionClauseError, fn ->
      apply(Local, :request, [local, "promise.get", :bad])
    end

    assert_raise ArgumentError, fn -> Local.advance(local, -1) end
    assert_raise ArgumentError, fn -> apply(Local, :advance, [local, "1"]) end

    assert_raise ArgumentError, fn ->
      apply(Local, :run_until_idle, [local, %{}, [max_runs: 0]])
    end

    assert_raise ArgumentError, fn ->
      apply(Local, :run_until_idle, [local, %{}, [max_runs: "1"]])
    end

    for opts <- [
          [payload_limit: 0],
          [payload_limit: :bad],
          [max_promises: 0],
          [max_tasks: :bad],
          [max_callbacks: 0],
          [max_operation_log: :bad]
        ] do
      assert {:error, {:invalid_option, _name, _value}} = Local.start_link(opts)
    end
  end

  test "promise search treats invalid limits as its default" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)

    for index <- 1..150 do
      assert {:ok, _} =
               Local.request(local, "promise.create", %{
                 "id" => "search-#{index}",
                 "timeoutAt" => 10_000,
                 "param" => %{},
                 "tags" => %{}
               })
    end

    for limit <- [0, -1, :bad] do
      assert {:ok, response} = Local.request(local, "promise.search", %{"limit" => limit})
      assert length(response.data[:promises]) == 100
    end
  end

  test "timer and target tags are classified independently" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)

    assert {:error, {400, "promise.create", "bad request"}} =
             Local.request(local, "promise.create", %{
               "id" => "timer-targeted",
               "timeoutAt" => 2_000,
               "param" => %{},
               "tags" => %{"workflow:timer" => "true", "workflow:target" => "workers"}
             })

    assert {:ok, _} =
             Local.request(local, "promise.create", %{
               "id" => "timer-empty-target",
               "timeoutAt" => 2_000,
               "param" => %{},
               "tags" => %{"workflow:timer" => "true", "workflow:target" => ""}
             })

    assert {:ok, _} =
             Local.request(local, "promise.create", %{
               "id" => "timer-non-string-target",
               "timeoutAt" => 2_000,
               "param" => %{},
               "tags" => %{"workflow:timer" => "true", "workflow:target" => 123}
             })

    assert {:ok, _} =
             Local.request(local, "promise.create", %{
               "id" => "target-only",
               "timeoutAt" => 2_000,
               "param" => %{},
               "tags" => %{"workflow:target" => "workers"}
             })

    snapshot = Local.snapshot(local)
    refute Map.has_key?(snapshot.promises, "timer-targeted")
    refute Map.has_key?(snapshot.tasks, "timer-empty-target")
    refute Map.has_key?(snapshot.tasks, "timer-non-string-target")
    assert Map.has_key?(snapshot.tasks, "target-only")
  end

  test "required identifiers are non-empty strings" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)

    for id <- [123, ""] do
      assert {:error, {400, "promise.get", "id is required"}} =
               Local.request(local, "promise.get", %{"id" => id})
    end
  end

  test "callback identifiers must be strings" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)

    for {awaiter, awaited} <- [{123, "external"}, {"awaiter", 123}] do
      assert {:error, {400, "promise.register_callback", "bad request"}} =
               Local.request(local, "promise.register_callback", %{
                 "awaiter" => awaiter,
                 "awaited" => awaited
               })
    end
  end

  test "fenced action envelopes are validated" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    assert {:ok, _} = Client.start_workflow(client, "fence-validation", "wf")

    assert {:ok, acquired} =
             Local.request(local, "task.acquire", %{
               "id" => "fence-validation",
               "version" => 0,
               "pid" => "test",
               "ttl" => 1_000
             })

    version = acquired.data.task.version

    for action <- [
          %{"kind" => 123, "data" => %{}},
          %{"kind" => "promise.create", "data" => :bad}
        ] do
      assert {:error, {400, "task.fence", "bad request"}} =
               Local.request(local, "task.fence", %{
                 "id" => "fence-validation",
                 "version" => version,
                 "action" => action
               })
    end
  end

  test "advancing the clock expires acquired leases" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    for id <- ["lease-a", "lease-b"] do
      assert {:ok, _} = Client.start_workflow(client, id, "wf")
    end

    assert {:ok, _acquired} =
             Local.request(local, "task.acquire", %{
               "id" => "lease-a",
               "version" => 0,
               "pid" => "test",
               "ttl" => 10
             })

    assert {:ok, []} = Local.advance(local, 9)
    assert Local.snapshot(local).tasks["lease-a"].state == "acquired"

    assert {:ok, []} = Local.advance(local, 1)
    assert Local.snapshot(local).tasks["lease-a"].state == "pending"
    assert Local.snapshot(local).tasks["lease-b"].state == "pending"
  end

  test "advancing the clock leaves settled promises unchanged" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    assert {:ok, _} = Client.create_promise(client, "settled", timeout_ms: 5_000)
    assert {:ok, _} = Client.resolve_promise(client, "settled", Codec.encode("done"))
    before = Local.snapshot(local).promises["settled"]

    assert {:ok, []} = Local.advance(local, 5_000)
    assert Local.snapshot(local).promises["settled"] == before
  end

  test "preload contains only other promises in the same branch" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)

    for {id, branch} <- [
          {"root-branch", "branch-b"},
          {"other-branch", "branch-b"},
          {"third-branch", "branch-c"}
        ] do
      assert {:ok, _} =
               Local.request(local, "promise.create", %{
                 "id" => id,
                 "timeoutAt" => 10_000,
                 "param" => %{},
                 "tags" => %{
                   "workflow:target" => "nats://workers.local",
                   "workflow:branch" => branch
                 }
               })
    end

    assert {:ok, acquired} =
             Local.request(local, "task.acquire", %{
               "id" => "root-branch",
               "version" => 0,
               "pid" => "test",
               "ttl" => 1_000
             })

    assert Enum.map(acquired.data[:preload], & &1.id) == ["other-branch"]
  end

  test "a local run ignores an acquired task" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)

    assert {:ok, _} = Client.start_workflow(client, "acquired-only", "wf")

    assert {:ok, _} =
             Local.request(local, "task.acquire", %{
               "id" => "acquired-only",
               "version" => 0,
               "pid" => "test",
               "ttl" => 1_000
             })

    assert {:ok, :idle} = Local.run_until_idle(local, %{})
  end

  describe "stop/1" do
    test "returns :ok for a backend that already stopped" do
      {:ok, local} = Local.start(now_ms: 1_000)
      monitor = Process.monitor(local.agent)
      Agent.stop(local.agent)
      assert_receive {:DOWN, ^monitor, :process, _, _}, 30_000

      assert :ok = Local.stop(local)
      assert :ok = Local.stop(local)
    end

    test "returns :ok for a backend that is shutting down with its linked owner" do
      parent = self()

      {owner, owner_monitor} =
        spawn_monitor(fn ->
          {:ok, local} = Local.start_link(now_ms: 1_000)
          send(parent, {:started, local})
          receive do: (:exit -> exit(:shutdown))
        end)

      assert_receive {:started, local}, 30_000
      agent_monitor = Process.monitor(local.agent)
      send(owner, :exit)
      assert_receive {:DOWN, ^owner_monitor, :process, ^owner, :shutdown}, 30_000
      assert_receive {:DOWN, ^agent_monitor, :process, _, :shutdown}, 30_000

      assert :ok = Local.stop(local)
    end

    test "returns :ok when the backend exits while the stop is in flight" do
      {:ok, local} = Local.start(now_ms: 1_000)
      agent = local.agent
      monitor = Process.monitor(agent)

      # An agent blocked in a callback is alive but cannot answer the stop
      # request, so the stopper is parked on its monitor until the agent exits.
      Agent.cast(agent, fn state ->
        receive do: (:never -> state)
      end)

      stopper = Task.async(fn -> Local.stop(local) end)
      await_monitored_by(agent, stopper.pid)

      Process.exit(agent, :shutdown)
      assert_receive {:DOWN, ^monitor, :process, ^agent, :shutdown}, 30_000
      assert :ok = Task.await(stopper, 30_000)
    end
  end

  defp await_monitored_by(pid, watcher) do
    {:monitored_by, watchers} = Process.info(pid, :monitored_by)

    unless watcher in watchers do
      :erlang.yield()
      await_monitored_by(pid, watcher)
    end
  end

  test "run_once uses a fresh worker identity for each call" do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)
    parent = self()

    functions = %{
      "blocked" => fn _ctx, _args ->
        send(parent, {:handler_started, self()})

        receive do
          :finish -> :done
        after
          60_000 -> :timed_out
        end
      end
    }

    assert {:ok, _} = Client.start_workflow(client, "identity-a", "blocked")
    first = Task.async(fn -> Local.run_once(local, functions) end)
    assert_receive {:handler_started, first_handler}, 30_000
    first_pid = Local.snapshot(local).tasks["identity-a"].pid
    send(first_handler, :finish)
    assert {:ok, %{result: _}} = Task.await(first, 30_000)

    assert {:ok, _} = Client.start_workflow(client, "identity-b", "blocked")
    second = Task.async(fn -> Local.run_once(local, functions) end)
    assert_receive {:handler_started, second_handler}, 30_000
    second_pid = Local.snapshot(local).tasks["identity-b"].pid
    send(second_handler, :finish)
    assert {:ok, %{result: _}} = Task.await(second, 30_000)

    assert is_binary(first_pid)
    assert is_binary(second_pid)
    assert first_pid != second_pid
  end

  test "settlement sequences follow settlement order within one local origin", %{local: local} do
    {:ok, other} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(other) end)

    for {backend, id} <- [{local, "first"}, {local, "second"}, {other, "other"}] do
      assert {:ok, _} =
               Local.request(backend, "promise.create", %{
                 "id" => id,
                 "timeoutAt" => 100_000,
                 "param" => %{},
                 "tags" => %{}
               })
    end

    assert {:ok, second} =
             Local.request(local, "promise.settle", %{
               "id" => "second",
               "state" => "resolved",
               "value" => %{}
             })

    assert {:ok, first} =
             Local.request(local, "promise.settle", %{
               "id" => "first",
               "state" => "resolved",
               "value" => %{}
             })

    assert {:ok, other_settled} =
             Local.request(other, "promise.settle", %{
               "id" => "other",
               "state" => "resolved",
               "value" => %{}
             })

    assert second.data.promise.settlementSeq == 1
    assert first.data.promise.settlementSeq == 2
    assert other_settled.data.promise.settlementSeq == 1
  end

  test "a record settled before numbering keeps no settlement sequence", %{local: local} do
    old =
      %{
        id: "old",
        state: "resolved",
        param: %{},
        value: %{},
        tags: %{},
        timeoutAt: 100,
        createdAt: 1,
        settledAt: 100
      }

    :sys.replace_state(local.agent, fn state -> put_in(state.promises["old"], old) end)

    assert {:ok, repeated} =
             Local.request(local, "promise.settle", %{
               "id" => "old",
               "state" => "resolved",
               "value" => %{}
             })

    refute Map.has_key?(repeated.data.promise, :settlementSeq)

    assert {:ok, _} =
             Local.request(local, "promise.create", %{
               "id" => "new",
               "timeoutAt" => 100_000,
               "param" => %{},
               "tags" => %{}
             })

    assert {:ok, settled} =
             Local.request(local, "promise.settle", %{
               "id" => "new",
               "state" => "resolved",
               "value" => %{}
             })

    assert settled.data.promise.settlementSeq == 1
    refute Map.has_key?(Local.snapshot(local).promises["old"], :settlementSeq)
  end

  test "a pending record with a sequence keeps it when it settles", %{local: local} do
    pending =
      %{
        id: "numbered",
        state: "pending",
        param: %{},
        value: %{},
        tags: %{},
        timeoutAt: 100_000,
        createdAt: 1_000,
        settlementSeq: 7
      }

    :sys.replace_state(local.agent, fn state -> put_in(state.promises["numbered"], pending) end)

    assert {:ok, settled} =
             Local.request(local, "promise.settle", %{
               "id" => "numbered",
               "state" => "resolved",
               "value" => %{}
             })

    assert settled.data.promise.settlementSeq == 7
  end

  test "timeouts receive settlement sequences in timeoutAt then id order" do
    {:ok, local} = Local.start_link(now_ms: 0)
    on_exit(fn -> Local.stop(local) end)

    for {id, timeout_at} <- [
          {"b", 100},
          {"a", 100},
          {"d", 100},
          {"c", 100},
          {"h", 100},
          {"g", 100},
          {"f", 100},
          {"e", 100},
          {"early", 50}
        ] do
      assert {:ok, _} =
               Local.request(local, "promise.create", %{
                 "id" => id,
                 "timeoutAt" => timeout_at,
                 "param" => %{},
                 "tags" => %{}
               })
    end

    assert {:ok, ids} = Local.advance(local, 1_000)
    assert ids == ["early", "a", "b", "c", "d", "e", "f", "g", "h"]

    expected =
      [
        {"early", 1},
        {"a", 2},
        {"b", 3},
        {"c", 4},
        {"d", 5},
        {"e", 6},
        {"f", 7},
        {"g", 8},
        {"h", 9}
      ]

    for {id, sequence} <- expected do
      promise = Local.snapshot(local).promises[id]
      assert promise.settlementSeq == sequence
      assert promise.settledAt == promise.timeoutAt
    end
  end

  test "an already expired promise is numbered when it is created", %{local: local} do
    assert {:ok, reply} =
             Local.request(local, "promise.create", %{
               "id" => "expired",
               "timeoutAt" => 100,
               "param" => %{},
               "tags" => %{}
             })

    assert reply.data.promise.state == "rejected_timedout"
    assert reply.data.promise.settlementSeq == 1
    assert reply.data.promise.settledAt == 100
  end

  test "the first task acquisition exposes attempt one", %{local: local} do
    create_targeted(local, "task")
    refute Map.has_key?(Local.snapshot(local).tasks["task"], :attempt)

    assert {:ok, acquired} = acquire(local, "task", 0)
    assert acquired.data.task.attempt == 1
    assert Local.snapshot(local).tasks["task"].attempt == 1
  end

  test "release ends an attempt and the next acquisition increments it", %{local: local} do
    create_targeted(local, "task")
    assert {:ok, acquired} = acquire(local, "task", 0)
    version = acquired.data.task.version

    assert {:ok, _} = release(local, "task", version)
    assert Local.snapshot(local).tasks["task"].attempt == 1

    assert {:ok, reacquired} = acquire(local, "task", version)
    assert reacquired.data.task.attempt == 2
  end

  test "lease expiry ends an attempt and the next acquisition increments it", %{local: local} do
    create_targeted(local, "task")
    assert {:ok, acquired} = acquire(local, "task", 0, 10)
    version = acquired.data.task.version

    assert {:ok, []} = Local.advance(local, 10)
    assert Local.snapshot(local).tasks["task"].state == "pending"
    assert Local.snapshot(local).tasks["task"].attempt == 1

    assert {:ok, reacquired} = acquire(local, "task", version)
    assert reacquired.data.task.attempt == 2
  end

  test "suspend and resume keep the same attempt", %{local: local} do
    create_targeted(local, "task")

    assert {:ok, _} =
             Local.request(local, "promise.create", %{
               "id" => "external",
               "timeoutAt" => 100_000,
               "param" => %{},
               "tags" => %{"workflow:external" => "true"}
             })

    assert {:ok, acquired} = acquire(local, "task", 0)
    version = acquired.data.task.version

    assert {:ok, suspended} =
             Local.request(local, "task.suspend", %{
               "id" => "task",
               "version" => version,
               "actions" => [
                 %{
                   "kind" => "promise.register_callback",
                   "data" => %{"awaiter" => "task", "awaited" => "external"}
                 }
               ]
             })

    assert suspended.head.status == 200

    assert {:ok, _} =
             Local.request(local, "promise.settle", %{
               "id" => "external",
               "state" => "resolved",
               "value" => %{}
             })

    assert Local.snapshot(local).tasks["task"].state == "pending"
    assert {:ok, resumed} = acquire(local, "task", version)
    assert resumed.data.task.attempt == 1
  end

  test "duplicate acquisition does not advance the attempt", %{local: local} do
    create_targeted(local, "task")
    assert {:ok, acquired} = acquire(local, "task", 0)
    version = acquired.data.task.version

    assert {:error, {409, "task.acquire", "conflict"}} = acquire(local, "task", 0)
    assert Local.snapshot(local).tasks["task"].attempt == 1

    assert {:ok, _} = release(local, "task", version)
    assert {:ok, reacquired} = acquire(local, "task", version)
    assert reacquired.data.task.attempt == 2

    assert {:error, {409, "task.acquire", "conflict"}} = acquire(local, "task", version)
    assert Local.snapshot(local).tasks["task"].attempt == 2
  end

  test "task.create reacquires a released task at the next attempt", %{local: local} do
    request = task_create_request("created", 100_000, "worker-a")
    assert {:ok, created} = Local.request(local, "task.create", request)
    assert created.data.task.attempt == 1
    assert created.data.task.version == 1

    assert {:ok, _} = release(local, "created", 1)
    assert {:ok, reacquired} = Local.request(local, "task.create", request)
    assert reacquired.data.task.attempt == 2
    assert reacquired.data.task.version == 2

    assert {:error, {409, "task.create", "conflict"}} =
             Local.request(local, "task.create", request)

    assert Local.snapshot(local).tasks["created"].attempt == 2
  end

  test "a task created already fulfilled has no attempt", %{local: local} do
    request = task_create_request("done", 100, "worker-a")
    assert {:ok, created} = Local.request(local, "task.create", request)
    assert created.data.task.state == "fulfilled"
    refute Map.has_key?(created.data.task, :attempt)
    refute Map.has_key?(Local.snapshot(local).tasks["done"], :attempt)
  end

  defp create_targeted(local, id) do
    assert {:ok, _} =
             Local.request(local, "promise.create", %{
               "id" => id,
               "timeoutAt" => 100_000,
               "param" => %{},
               "tags" => %{"workflow:target" => "nats://workers.local"}
             })
  end

  defp acquire(local, id, version, ttl \\ 1_000) do
    Local.request(local, "task.acquire", %{
      "id" => id,
      "version" => version,
      "pid" => "test",
      "ttl" => ttl
    })
  end

  defp release(local, id, version) do
    Local.request(local, "task.release", %{"id" => id, "version" => version})
  end

  defp task_create_request(id, timeout_at, pid) do
    %{
      "pid" => pid,
      "ttl" => 1_000,
      "action" => %{
        "kind" => "promise.create",
        "data" => %{
          "id" => id,
          "timeoutAt" => timeout_at,
          "param" => %{},
          "tags" => %{"workflow:target" => "nats://workers.local"}
        }
      }
    }
  end
end
