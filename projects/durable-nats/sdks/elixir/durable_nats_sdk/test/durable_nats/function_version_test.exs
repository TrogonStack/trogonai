defmodule DurableNats.FunctionVersionTest do
  use ExUnit.Case, async: true

  import ExUnit.CaptureLog

  alias DurableNats.{Client, ConnectTransport, Context, Race, Registry, Worker, Wire}

  @conformance_dir Path.expand("../../../../../conformance", __DIR__)
  @routing @conformance_dir
           |> Path.join("routing_subjects.json")
           |> File.read!()
           |> Jason.decode!()
  @wire @conformance_dir |> Path.join("wire_vectors.json") |> File.read!() |> Jason.decode!()

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(owner), do: GenServer.start_link(__MODULE__, owner)

    @impl true
    def init(owner), do: {:ok, owner}

    @impl true
    def handle_call({:subscribe, subject, group}, _from, owner) do
      send(owner, {:subscribe, subject, group})
      {:reply, {:ok, make_ref()}, owner}
    end

    def handle_call({:unsubscribe, _subscription_id}, _from, owner) do
      {:reply, :ok, owner}
    end
  end

  defp fun, do: fn _ctx, _args -> :ok end

  defp client(nats, transport) do
    %Client{
      group: "g",
      origin: "g",
      http_url: "http://unused",
      lazy_nats: nats,
      transport: transport,
      request_timeout_ms: 1_000
    }
  end

  defp ok_transport do
    fn _kind, _data -> {:ok, %{data: %{}}} end
  end

  defp execute(worker, id, version) do
    body =
      Jason.encode!(%{
        "kind" => "execute",
        "data" => %{"task" => %{"id" => id, "version" => version}}
      })

    send(worker, {:msg, %{body: body}})
  end

  defp wait_until(fun, timeout_ms \\ 2_000) do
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
        Process.sleep(5)
        do_wait_until(fun, deadline)
    end
  end

  defp wait_until_released(worker) do
    wait_until(fn -> MapSet.size(:sys.get_state(worker).held) == 0 end)
  end

  test "the wire validator accepts exactly the engine's function version tokens" do
    for vector <- @wire["versionTagVectors"] do
      expected = vector["engine"]["action"] == "accept"

      assert Wire.valid_function_version?(vector["version"]) == expected,
             "#{vector["id"]}: #{inspect(vector["version"])}"
    end
  end

  test "Connect task decoding keeps parked facts whose proto3 values are zero" do
    task =
      Wire.normalize_task(
        %{
          "id" => "child",
          "state" => "pending",
          "parked" => %{
            "reason" => "version_unavailable",
            "function" => "child",
            "version" => "v2",
            "subject" => "nats://workers.g.v2",
            "dispatchCount" => "1"
          }
        },
        proto_int64: true
      )

    assert task.version == 0
    assert task.resumes == []
    assert task.parked.reason == "version_unavailable"
    assert task.parked.function == "child"
    assert task.parked.version == "v2"
    assert task.parked.subject == "nats://workers.g.v2"
    assert task.parked.dispatchCount == 1
    assert task.parked.lastDispatchAt == 0
  end

  test "a registration without a version is legacy and a versioned one is declared" do
    fun = fun()

    assert {:ok, legacy} = Registry.plan(%{"charge" => fun})
    assert legacy.version_aware? == false
    assert legacy.legacy == ["charge"]
    assert legacy.versioned == []
    assert legacy.declaration == []

    assert {:ok, versioned} = Registry.plan(%{"charge" => {fun, version: "v1"}})
    assert versioned.version_aware? == true
    assert versioned.legacy == []
    assert versioned.versioned == [{"charge", "v1"}]
    assert versioned.declaration == [%{"function" => "charge", "version" => "v1"}]
  end

  test "one function can register several versions and a legacy name" do
    fun = fun()

    registry = %{
      "charge" => [{fun, version: "v2"}, {fun, version: "v1"}, {fun, []}]
    }

    assert {:ok, plan} = Registry.plan(registry)
    assert plan.versioned == [{"charge", "v1"}, {"charge", "v2"}]
    assert plan.legacy == ["charge"]

    assert plan.declaration == [
             %{"function" => "charge"},
             %{"function" => "charge", "version" => "v1"},
             %{"function" => "charge", "version" => "v2"}
           ]

    assert {:ok, ^fun, true} = Registry.fetch(registry, "charge", "v1")
    assert {:ok, ^fun, true} = Registry.fetch(registry, "charge", nil)
    assert :error = Registry.fetch(registry, "charge", "v3")
  end

  test "registration rejects malformed versions and duplicate pairs" do
    fun = fun()

    assert {:error, {:invalid_function_version, "charge", "bad.version"}} =
             Registry.plan(%{"charge" => {fun, version: "bad.version"}})

    assert {:error, {:duplicate_registration, "charge", "v1"}} =
             Registry.plan(%{"charge" => [{fun, version: "v1"}, {fun, version: "v1"}]})
  end

  test "the declaration bound fails at registration" do
    fun = fun()

    too_many =
      for index <- 1..(Registry.max_declaration_pairs() + 1), into: %{} do
        {"fn#{index}", fun}
      end

    assert {:error, {:declaration_too_large, 257}} = Registry.plan(too_many)
  end

  test "a worker refuses a malformed version before it subscribes" do
    {:ok, nats} = FakeNats.start_link(self())
    transport = fn _kind, _data -> {:ok, %{data: %{}}} end

    assert {:error, {:invalid_function_version, "charge", "bad.version"}} =
             Worker.start_link(client(nats, transport), %{
               "charge" => {fun(), version: "bad.version"}
             })

    refute_received {:subscribe, _, _}
  end

  test "registration after start is an error" do
    {:ok, nats} = FakeNats.start_link(self())
    {:ok, worker} = Worker.start_link(client(nats, ok_transport()), %{"charge" => fun()})

    assert {:error, :registration_closed} = Worker.register(worker, "other", fun())

    assert {:error, :registration_closed} =
             Worker.register(worker, "other", fun(), version: "v1")
  end

  test "versioned subjects and queue groups extend the shared vectors" do
    for entry <- @routing do
      group = String.duplicate(entry["text"], entry["repeat"]) <> entry["suffix"]

      assert Client.worker_subject(group) == entry["workerSubject"]
      assert Client.worker_subject(group, "v2") == entry["workerSubject"] <> ".v2"
    end

    assert Client.worker_queue_group("charge", "v2") == "charge.v2"
  end

  test "a version-only worker subscribes only to its versioned subject" do
    {:ok, nats} = FakeNats.start_link(self())

    {:ok, worker} =
      Worker.start_link(client(nats, ok_transport()), %{
        "charge" => {fun(), version: "v1"}
      })

    assert_receive {:subscribe, "workers.g.v1", "charge.v1"}
    refute_receive {:subscribe, "workers.g", _}, 100
    assert :sys.get_state(worker).subscriptions |> Map.keys() == [{:version, "charge", "v1"}]
  end

  test "a mixed worker keeps the legacy subscription and adds versioned ones" do
    {:ok, nats} = FakeNats.start_link(self())

    functions = %{
      "charge" => [{fun(), version: "v1"}, {fun(), []}],
      "refund" => fun()
    }

    {:ok, _worker} = Worker.start_link(client(nats, ok_transport()), functions)

    assert_receive {:subscribe, "workers.g", "workflow-consumers"}
    assert_receive {:subscribe, "workers.g.v1", "charge.v1"}
    refute_receive {:subscribe, _, _}, 100
  end

  test "acquire carries the full declaration only for a version-aware worker" do
    parent = self()

    transport = fn
      "worker.announce", data ->
        send(parent, {:announce, data})
        {:ok, %{data: %{}}}

      "task.acquire", data ->
        send(parent, {:acquire, data})
        {:error, {404, "task.acquire", "not found"}}

      _kind, _data ->
        {:ok, %{data: %{}}}
    end

    {:ok, worker} =
      Worker.start_link(client(client_nats(), transport), %{
        "charge" => [{fun(), version: "v1"}, {fun(), []}]
      })

    assert_receive {:announce,
                    %{
                      "group" => "g",
                      "declaration" => [
                        %{"function" => "charge"},
                        %{"function" => "charge", "version" => "v1"}
                      ]
                    }}

    execute(worker, "task-1", 0)

    assert_receive {:acquire, acquire}

    assert acquire["declaration"] == [
             %{"function" => "charge"},
             %{"function" => "charge", "version" => "v1"}
           ]
  end

  test "a legacy-only acquire keeps the old wire shape" do
    parent = self()

    transport = fn
      "task.acquire", data ->
        send(parent, {:acquire, data})
        {:error, {404, "task.acquire", "not found"}}

      _kind, _data ->
        {:ok, %{data: %{}}}
    end

    {:ok, worker} =
      Worker.start_link(client(client_nats(), transport), %{"charge" => fun()})

    execute(worker, "task-legacy", 0)

    assert_receive {:acquire, acquire}
    refute Map.has_key?(acquire, "declaration")
  end

  test "the same task version delivered on two versioned subscriptions executes once" do
    parent = self()

    transport = fn
      "task.acquire", %{"id" => id, "version" => version} ->
        send(parent, {:acquire, id, version})

        {:ok,
         %{
           data: %{
             task: %{version: version + 1},
             promise: %{
               id: id,
               tags: %{"workflow:fn" => "fun", "workflow:fn-version" => "v1"},
               param: %{}
             }
           }
         }}

      "promise.get", _data ->
        {:error, {404, "promise.get", "not found"}}

      "task.fulfill", %{"id" => id, "version" => version} ->
        send(parent, {:fulfill, id, version})
        {:ok, %{data: %{}}}

      _kind, _data ->
        {:ok, %{data: %{}}}
    end

    function =
      fn _ctx, _args ->
        send(parent, {:running, self()})

        receive do
          :release -> :done
        end
      end

    {:ok, worker} =
      Worker.start_link(client(client_nats(), transport), %{
        "fun" => [{function, version: "v1"}, {function, version: "v2"}]
      })

    execute(worker, "dup-task", 2)
    assert_receive {:running, runner}
    execute(worker, "dup-task", 2)
    :sys.get_state(worker)
    send(runner, :release)

    assert_receive {:fulfill, "dup-task", 3}
    assert_received {:acquire, "dup-task", 2}
    refute_received {:acquire, "dup-task", 2}
    refute_received {:running, _}
  end

  test "a version mismatch is not mine and is logged once per task version" do
    parent = self()

    transport = fn
      "task.acquire", data ->
        send(parent, {:acquire, data})

        {:error,
         {409, "task.acquire",
          %{
            "code" => "version_mismatch",
            "reason" => "version_mismatch",
            "message" => "worker does not serve the recorded function version"
          }}}

      "task.release", data ->
        send(parent, {:release, data})
        {:ok, %{data: %{}}}

      "task.fulfill", data ->
        send(parent, {:fulfill, data})
        {:ok, %{data: %{}}}

      _kind, _data ->
        {:ok, %{data: %{}}}
    end

    user_code = fn _ctx, _args ->
      send(parent, :user_code)
      :ok
    end

    {:ok, worker} =
      Worker.start_link(client(client_nats(), transport), %{
        "charge" => {user_code, version: "v1"}
      })

    log =
      capture_log(fn ->
        execute(worker, "task-mismatch", 3)
        assert_receive {:acquire, _}, 1_000
        assert wait_until_released(worker)

        execute(worker, "task-mismatch", 3)
        assert_receive {:acquire, _}, 1_000
        assert wait_until_released(worker)
      end)

    assert length(Regex.scan(~r/task is not mine/, log)) == 1
    refute_received :user_code
    refute_received {:release, _}
    refute_received {:fulfill, _}
    assert MapSet.size(:sys.get_state(worker).version_mismatch_log) == 1
  end

  test "the version mismatch log is bounded" do
    {:ok, worker} = Worker.start_link(client(client_nats(), ok_transport()), %{"f" => fun()})

    for index <- 1..1_100 do
      GenServer.call(worker, {:note_version_mismatch, {"task", index}})
    end

    assert MapSet.size(:sys.get_state(worker).version_mismatch_log) == 1_024
  end

  test "an ownership error mentioning version_mismatch stays ambiguous" do
    parent = self()

    transport = fn
      "task.acquire", _ ->
        send(parent, :acquire)
        {:error, {409, "task.acquire", "ownership lost during version_mismatch check"}}

      _, _ ->
        {:ok, %{data: %{}}}
    end

    {:ok, worker} = Worker.start_link(client(client_nats(), transport), %{"f" => fun()})
    execute(worker, "http-conflict", 1)
    assert_receive :acquire, 1_000
    assert wait_until_released(worker)
    assert MapSet.size(:sys.get_state(worker).version_mismatch_log) == 0
  end

  test "a Connect version mismatch reason is also treated as not mine" do
    parent = self()

    transport = fn
      "task.acquire", _data ->
        send(parent, :acquire)

        {:error,
         {409, "task.acquire",
          "task.acquire failed: version_mismatch: worker does not serve the recorded function version"}}

      "task.release", _data ->
        send(parent, :release)
        {:ok, %{data: %{}}}

      "task.fulfill", _data ->
        send(parent, :fulfill)
        {:ok, %{data: %{}}}

      _kind, _data ->
        {:ok, %{data: %{}}}
    end

    user_code = fn _ctx, _args ->
      send(parent, :user_code)
      :ok
    end

    {:ok, worker} =
      Worker.start_link(client(client_nats(), transport), %{
        "charge" => {user_code, version: "v1"}
      })

    execute(worker, "http-mismatch", 1)
    assert_receive :acquire, 1_000
    assert wait_until_released(worker)

    refute_received :user_code
    refute_received :release
    refute_received :fulfill
    assert MapSet.size(:sys.get_state(worker).version_mismatch_log) == 1
  end

  test "announce is sent once after subscriptions and a failed announce does not stop the worker" do
    parent = self()

    transport = fn
      "worker.announce", data ->
        send(parent, {:announce, data})
        {:ok, %{data: %{}}}

      _kind, _data ->
        {:ok, %{data: %{}}}
    end

    {:ok, worker} =
      Worker.start_link(client(client_nats(), transport), %{
        "charge" => {fun(), version: "v1"}
      })

    assert_receive {:announce, %{"group" => "g", "declaration" => [_]}}
    refute_receive {:announce, _}, 200
    assert Process.alive?(worker)
  end

  test "a failed announce is logged and leaves the worker running" do
    transport = fn
      "worker.announce", _data -> {:error, :boom}
      _kind, _data -> {:ok, %{data: %{}}}
    end

    log =
      capture_log(fn ->
        {:ok, worker} =
          Worker.start_link(client(client_nats(), transport), %{
            "charge" => {fun(), version: "v1"}
          })

        send(self(), {:started, worker})
      end)

    assert_receive {:started, worker}
    assert Process.alive?(worker)
    assert log =~ "announce failed"
  end

  test "starting a run writes workflow:fn-version only when a version is given" do
    parent = self()

    transport = fn
      "promise.create", data ->
        send(parent, {:create, data})
        {:ok, %{data: %{promise: %{id: data["id"], state: "pending"}}}}

      _kind, _data ->
        {:ok, %{data: %{}}}
    end

    client = %Client{group: "g", origin: "g", transport: transport}

    assert {:ok, _} = Client.start_workflow(client, "run-v1", "charge", version: "v1")
    assert_receive {:create, versioned}
    assert versioned["tags"]["workflow:fn-version"] == "v1"

    assert {:ok, _} = Client.start_workflow(client, "run-legacy", "charge")
    assert_receive {:create, legacy}
    refute Map.has_key?(legacy["tags"], "workflow:fn-version")

    body = ConnectTransport.build_http_body("promise.create", "g", versioned)
    assert body["tags"]["workflow:fn-version"] == "v1"
  end

  test "a child run writes workflow:fn-version only when a version is given" do
    parent = self()

    transport = fn
      "task.fence", data ->
        send(parent, {:fence, data})

        {:ok, %{data: %{action: %{head: %{status: 200}, data: %{}}}}}

      _kind, _data ->
        {:ok, %{data: %{}}}
    end

    client = %Client{group: "g", origin: "g", transport: transport}
    {:ok, ctx} = Context.start_link("root", 1, [], client, "nats://workers.g")

    assert_raise DurableNats.SuspendError, fn ->
      Context.run(ctx, "child", [], version: "v2")
    end

    assert_receive {:fence, versioned}
    assert versioned["action"]["data"]["tags"]["workflow:fn-version"] == "v2"

    {:ok, legacy_ctx} = Context.start_link("root2", 1, [], client, "nats://workers.g")

    assert_raise DurableNats.SuspendError, fn ->
      Context.run(legacy_ctx, "child", [])
    end

    assert_receive {:fence, legacy}
    refute Map.has_key?(legacy["action"]["data"]["tags"], "workflow:fn-version")
  end

  test "a race run branch carries its version into the child tags" do
    assert {:ok, [branch]} =
             Race.normalize(
               [{:run, "child", [], version: "v1", timeout_ms: 1_000}],
               0,
               true
             )

    assert branch.version == "v1"

    assert {:error, {:invalid_race_branch_version, 0, "bad.version"}} =
             Race.normalize(
               [{:run, "child", [], version: "bad.version", timeout_ms: 1_000}],
               0,
               true
             )

    parent = self()

    transport = fn
      "task.fence", data ->
        tags = get_in(data, ["action", "data", "tags"]) || %{}

        if tags["workflow:fn"] == "child" do
          send(parent, {:child_fence, data})
          raise "stop after child fence"
        end

        inner = data["action"]["data"]

        promise = %{
          "id" => inner["id"],
          "state" => "pending",
          "param" => inner["param"] || %{},
          "value" => %{},
          "tags" => inner["tags"],
          "timeoutAt" => inner["timeoutAt"] || 0,
          "createdAt" => 0
        }

        {:ok, %{data: %{action: %{head: %{status: 200}, data: %{promise: promise}}}}}

      _kind, _data ->
        {:ok, %{data: %{}}}
    end

    client = %Client{group: "g", origin: "g", transport: transport}

    {:ok, ctx} =
      Context.start_link("root-race", 1, [], client, "nats://workers.g",
        capabilities: MapSet.new(["promise.settlement_sequence.v1"])
      )

    assert_raise RuntimeError, "stop after child fence", fn ->
      Context.race(ctx, [{:run, "child", [], version: "v1", timeout_ms: 1_000}])
    end

    assert_receive {:child_fence, data}
    assert data["action"]["data"]["tags"]["workflow:fn-version"] == "v1"
  end

  defp client_nats do
    {:ok, nats} = FakeNats.start_link(self())
    nats
  end
end
