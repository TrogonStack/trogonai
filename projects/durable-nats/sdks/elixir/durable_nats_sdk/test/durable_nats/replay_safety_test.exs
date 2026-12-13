defmodule DurableNats.ReplaySafetyTest do
  use ExUnit.Case, async: true

  alias DurableNats.{
    ChildRejectedError,
    Client,
    Codec,
    Context,
    InterruptedError,
    NondeterminismError,
    PayloadProtection,
    Replay,
    SuspendError,
    UnsupportedEnvelope,
    Worker
  }

  alias DurableNats.Protection.KeyEntry

  defmodule Engine do
    @moduledoc false

    def start(promises \\ []) do
      Agent.start_link(fn ->
        %{promises: Map.new(promises, &{&1["id"], &1}), log: [], faults: %{}, unstable: false}
      end)
    end

    def client(engine) do
      %Client{group: "default", origin: "default", transport: &handle(engine, &1, &2)}
    end

    def log(engine), do: engine |> Agent.get(& &1.log) |> Enum.reverse()
    def get(engine, id), do: Agent.get(engine, & &1.promises[id])

    def fail_next(engine, kind, error) do
      Agent.update(engine, &put_in(&1.faults[kind], error))
    end

    def unstable_search(engine), do: Agent.update(engine, &Map.put(&1, :unstable, true))

    def writes(engine) do
      engine |> log() |> Enum.reject(fn {kind, _} -> kind == "promise.get" end)
    end

    defp handle(engine, kind, data) do
      Agent.get_and_update(engine, fn s ->
        s = %{s | log: [{kind, data} | s.log]}

        {reply, s} =
          case Map.pop(s.faults, kind) do
            {nil, _} -> apply_request(kind, data, s)
            {error, faults} -> {error, %{s | faults: faults}}
          end

        {reply, s}
      end)
    end

    defp apply_request("promise.get", %{"id" => id}, s) do
      case s.promises[id] do
        nil -> {{:error, {404, "promise.get", "not found"}}, s}
        p -> {ok_promise(p), s}
      end
    end

    defp apply_request("promise.search", data, s) do
      limit = data["limit"] || 100
      tags = data["tags"] || %{}
      request_cursor = data["cursor"]

      ids =
        s.promises
        |> Map.values()
        |> Enum.filter(&(data["state"] in [nil, &1["state"]]))
        |> Enum.filter(fn p -> Enum.all?(tags, fn {k, v} -> p["tags"][k] == v end) end)
        |> Enum.map(& &1["id"])
        |> Enum.sort()

      visible_ids = Enum.filter(ids, &(data["cursor"] == nil or &1 > data["cursor"]))

      page = Enum.take(visible_ids, limit)
      promises = Enum.map(page, &DurableNats.Wire.normalize_promise(s.promises[&1]))

      data = %{
        promises: promises,
        inventory_token: "local-v1",
        inventory_revision: 0,
        inventory_count: length(ids),
        inventory_complete: length(page) == length(visible_ids)
      }

      data =
        cond do
          s.unstable and request_cursor != nil ->
            %{promises: [hd(promises)]}

          length(page) < length(visible_ids) ->
            Map.put(data, :cursor, List.last(page))

          true ->
            data
        end

      {{:ok, %{data: data}}, s}
    end

    defp apply_request("promise.create", data, s), do: create(data, s)
    defp apply_request("promise.settle", data, s), do: settle(data, s)

    defp apply_request("task.fence", %{"action" => %{"kind" => "promise.create", "data" => d}}, s) do
      {_, s} = create(d, s)
      {{:ok, %{data: %{action: %{data: %{promise: s.promises[d["id"]]}}, preload: []}}}, s}
    end

    defp apply_request("task.fence", %{"action" => %{"kind" => "promise.settle", "data" => d}}, s) do
      {_, s} = settle(d, s)
      {{:ok, %{data: %{action: %{data: %{promise: s.promises[d["id"]]}}, preload: []}}}, s}
    end

    defp apply_request("task.fulfill", %{"action" => %{"data" => d}}, s) do
      {_, s} = settle(d, s)
      {{:ok, %{data: %{}}}, s}
    end

    defp apply_request(_kind, _data, s), do: {{:ok, %{data: %{}}}, s}

    defp create(d, s) do
      s =
        if Map.has_key?(s.promises, d["id"]) do
          s
        else
          p = %{
            "id" => d["id"],
            "state" => "pending",
            "param" => d["param"] || %{},
            "value" => %{},
            "tags" => d["tags"] || %{},
            "timeoutAt" => d["timeoutAt"] || 0,
            "createdAt" => 0
          }

          put_in(s.promises[d["id"]], p)
        end

      {ok_promise(s.promises[d["id"]]), s}
    end

    defp settle(d, s) do
      p = %{s.promises[d["id"]] | "state" => d["state"], "value" => d["value"] || %{}}
      s = put_in(s.promises[d["id"]], p)
      {ok_promise(p), s}
    end

    defp ok_promise(p), do: {:ok, %{data: %{promise: DurableNats.Wire.normalize_promise(p)}}}
  end

  defp promise(id, state, tags, value \\ %{}, param \\ %{}) do
    %{
      "id" => id,
      "state" => state,
      "param" => param,
      "value" => value,
      "tags" => tags,
      "timeoutAt" => 0,
      "createdAt" => 0
    }
  end

  defp call_tags(name), do: %{"workflow:fn" => name, "workflow:target" => "nats://w"}
  defp timer_tags, do: %{"workflow:timer" => "true"}

  defp interrupted_value do
    Map.put(Codec.encode("interrupted"), :headers, %{"workflow:error" => "interrupted"})
  end

  describe "divergence" do
    test "a call whose identity differs from the stored child raises NondeterminismError" do
      {:ok, engine} = Engine.start()

      preload = [promise("wf/0", "resolved", call_tags("charge"), Codec.encode(1))]
      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")

      error = assert_raise NondeterminismError, fn -> Context.run(ctx, "refund", []) end

      assert error.child_id == "wf/0"
      assert error.expected == "workflow:fn=charge"
      assert error.found == "workflow:fn=refund"
      assert Engine.writes(engine) == []
    end

    test "sleep over a stored call diverges and a call over a stored timer diverges" do
      {:ok, engine} = Engine.start()
      client = Engine.client(engine)

      {:ok, ctx} =
        Context.start_link("wf", 1, [promise("wf/0", "resolved", call_tags("a"))], client, "w")

      error = assert_raise NondeterminismError, fn -> Context.sleep(ctx, 10) end
      assert error.found == "workflow:timer=true"

      {:ok, ctx} =
        Context.start_link("wf", 1, [promise("wf/0", "pending", timer_tags())], client, "w")

      error = assert_raise NondeterminismError, fn -> Context.run(ctx, "a", []) end
      assert error.expected == "workflow:timer=true"
    end

    test "an existing child returned by promise.create is identity checked" do
      {:ok, engine} = Engine.start([promise("wf/0", "pending", call_tags("charge"))])
      {:ok, ctx} = Context.start_link("wf", 1, [], Engine.client(engine), "nats://w")

      assert_raise NondeterminismError, fn -> Context.run(ctx, "refund", []) end
      assert Engine.get(engine, "wf/0")["state"] == "pending"
    end

    test "the worker releases the task and never settles on divergence" do
      stored = [promise("wf/0", "resolved", call_tags("charge"), Codec.encode(1))]
      {:ok, engine} = Engine.start(stored)

      fun = fn ctx, _ -> Context.run(ctx, "refund", []) end
      run_worker_task(engine, %{"wf" => fun}, "wf")

      kinds = engine |> Engine.writes() |> Enum.map(&elem(&1, 0))
      assert "task.release" in kinds
      refute "task.fulfill" in kinds
      refute "task.suspend" in kinds
    end
  end

  describe "strict replay checks" do
    defp args_tags(name, args),
      do: Map.put(call_tags(name), "workflow:args", Codec.digest(args))

    test "changed arguments diverge with the digests" do
      {:ok, engine} = Engine.start()
      preload = [promise("wf/0", "resolved", args_tags("charge", [1]), Codec.encode(1))]
      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")

      error = assert_raise NondeterminismError, fn -> Context.run(ctx, "charge", [2]) end

      assert error.kind == :args
      assert error.child_id == "wf/0"
      assert error.expected == Codec.digest([1])
      assert error.found == Codec.digest([2])
      assert Engine.writes(engine) == []
    end

    test "equal arguments pass and the created child carries the digest" do
      {:ok, engine} = Engine.start()
      preload = [promise("wf/0", "resolved", args_tags("charge", [1]), Codec.encode(7))]
      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")
      assert {:ok, 7} = Context.run(ctx, "charge", [1])

      assert_raise SuspendError, fn -> Context.run(ctx, "next", ["a"]) end
      tags = Engine.get(engine, "wf/1")["tags"]
      assert tags["workflow:args"] == Codec.digest(["a"])
      assert String.match?(tags["workflow:args"], ~r/\A[0-9a-f]{64}\z/)
    end

    test "a stored child without the tag is not checked" do
      {:ok, engine} = Engine.start()
      preload = [promise("wf/0", "resolved", call_tags("charge"), Codec.encode(1))]
      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")
      assert {:ok, 1} = Context.run(ctx, "charge", [99])
    end

    test "identity is checked before arguments" do
      {:ok, engine} = Engine.start()
      preload = [promise("wf/0", "resolved", args_tags("charge", [1]), Codec.encode(1))]
      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")
      error = assert_raise NondeterminismError, fn -> Context.run(ctx, "refund", [2]) end
      assert error.kind == :identity
    end

    test "returning early with stored children left is unconsumed" do
      {:ok, engine} = Engine.start()

      preload = [
        promise("wf/0", "resolved", call_tags("a"), Codec.encode(1)),
        promise("wf/1", "resolved", call_tags("b"), Codec.encode(2))
      ]

      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")
      assert {:ok, 1} = Context.run(ctx, "a", [])

      assert %NondeterminismError{
               kind: :unconsumed,
               child_id: "wf/1",
               expected: "workflow:fn=b",
               found: "returned"
             } = Context.unconsumed(ctx)
    end

    test "a fully consumed journal and markers never trigger it" do
      {:ok, engine} = Engine.start()

      preload = [
        promise("wf/0", "resolved", call_tags("a"), Codec.encode(1)),
        promise("wf/version/x", "resolved", %{"workflow:version" => "x"}, Codec.encode(1)),
        promise("wf/inflight/0", "resolved", %{})
      ]

      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")
      assert {:ok, 1} = Context.run(ctx, "a", [])
      assert Context.unconsumed(ctx) == nil
    end

    test "the replay debugger reports both mismatches" do
      stored = [
        promise("wf", "pending", %{"workflow:fn" => "wf"}),
        promise("wf/0", "resolved", args_tags("a", [1]), Codec.encode(1)),
        promise("wf/1", "resolved", call_tags("b"), Codec.encode(2))
      ]

      {:ok, engine} = Engine.start(stored)

      changed = fn ctx, _ -> Context.run(ctx, "a", [2]) end
      assert {:ok, report} = Replay.replay(Engine.client(engine), %{"wf" => changed}, "wf")
      assert {:diverged, %NondeterminismError{kind: :args}} = report.outcome

      early = fn ctx, _ -> Context.run(ctx, "a", [1]) end
      assert {:ok, report} = Replay.replay(Engine.client(engine), %{"wf" => early}, "wf")

      assert {:diverged, %NondeterminismError{kind: :unconsumed, child_id: "wf/1"}} =
               report.outcome

      raising = fn ctx, _ ->
        Context.run(ctx, "a", [1])
        raise "boom"
      end

      assert {:ok, report} = Replay.replay(Engine.client(engine), %{"wf" => raising}, "wf")
      assert {:diverged, %NondeterminismError{kind: :unconsumed}} = report.outcome
      assert Engine.writes(engine) == []
    end

    test "the worker releases the task on changed arguments and on early return" do
      stored = [promise("wf/0", "resolved", args_tags("a", [1]), Codec.encode(1))]
      {:ok, engine} = Engine.start(stored)
      run_worker_task(engine, %{"wf" => fn ctx, _ -> Context.run(ctx, "a", [2]) end}, "wf")
      kinds = engine |> Engine.writes() |> Enum.map(&elem(&1, 0))
      assert "task.release" in kinds
      refute "task.fulfill" in kinds

      {:ok, engine} = Engine.start(stored)
      run_worker_task(engine, %{"wf" => fn _ctx, _ -> :done end}, "wf")
      kinds = engine |> Engine.writes() |> Enum.map(&elem(&1, 0))
      assert "task.release" in kinds
      refute "task.fulfill" in kinds
      refute "task.suspend" in kinds
    end
  end

  describe "replay_pending" do
    defp root(id, fun_name \\ "wf"), do: promise(id, "pending", %{"workflow:fn" => fun_name})

    defp pending_engine do
      Engine.start([
        root("a"),
        promise("a/0", "resolved", call_tags("x"), Codec.encode(1)),
        promise("a/version/c", "resolved", %{"workflow:version" => "c"}, Codec.encode(1)),
        root("b"),
        promise("b/0", "resolved", call_tags("x"), Codec.encode(1)),
        root("c"),
        root("d"),
        promise("d/0", "pending", call_tags("x")),
        root("e", "other"),
        promise("f", "resolved", %{"workflow:fn" => "wf"}, Codec.encode(1))
      ])
    end

    test "reports mixed outcomes, excludes children, and is not safe" do
      {:ok, engine} = pending_engine()

      fun = fn ctx, _ ->
        case Context.run(ctx, "x", []) do
          {:ok, v} -> v
        end
      end

      mixed = fn ctx, args ->
        if ctx |> Agent.get(& &1.task_id) == "b",
          do: Context.run(ctx, "y", []),
          else: fun.(ctx, args)
      end

      assert {:ok, summary} =
               Replay.replay_pending(Engine.client(engine), %{"wf" => mixed}, "wf", page_size: 2)

      assert Enum.map(summary.reports, & &1.root_id) == ["a", "b", "c", "d"]

      assert summary.counts == %{
               completed: 1,
               failed: 0,
               diverged: 1,
               new_effect: 1,
               frontier: 1,
               corrupt: 0
             }

      refute summary.safe_to_deploy
      refute summary.truncated
      assert Engine.writes(engine) |> Enum.map(&elem(&1, 0)) |> Enum.uniq() == ["promise.search"]
      searches = Engine.log(engine) |> Enum.filter(&(elem(&1, 0) == "promise.search"))
      assert searches |> Enum.at(1) |> elem(1) |> Map.fetch!("inventoryToken")
    end

    test "completed and frontier runs are safe to deploy" do
      {:ok, engine} =
        Engine.start([
          root("a"),
          promise("a/0", "resolved", call_tags("x"), Codec.encode(1)),
          root("d"),
          promise("d/0", "pending", call_tags("x"))
        ])

      fun = fn ctx, _ -> Context.run(ctx, "x", []) end

      assert {:ok, summary} = Replay.replay_pending(Engine.client(engine), %{"wf" => fun}, "wf")
      assert summary.safe_to_deploy
      refute summary.inventory_uncertain
      assert summary.counts.completed == 1
      assert summary.counts.frontier == 1
    end

    test "limit stops the scan and marks the summary truncated" do
      {:ok, engine} = pending_engine()
      fun = fn ctx, _ -> Context.run(ctx, "x", []) end

      assert {:ok, summary} =
               Replay.replay_pending(Engine.client(engine), %{"wf" => fun}, "wf",
                 page_size: 2,
                 limit: 2
               )

      assert length(summary.reports) == 2
      assert summary.truncated
      refute summary.safe_to_deploy
    end

    test "zero limit fails closed when roots exist" do
      {:ok, engine} = pending_engine()
      fun = fn ctx, _ -> Context.run(ctx, "x", []) end

      assert {:ok, summary} =
               Replay.replay_pending(Engine.client(engine), %{"wf" => fun}, "wf", limit: 0)

      assert summary.reports == []
      assert summary.truncated
      refute summary.safe_to_deploy
    end

    test "observable page instability fails closed" do
      {:ok, engine} = pending_engine()
      Engine.unstable_search(engine)
      fun = fn ctx, _ -> Context.run(ctx, "x", []) end

      assert {:ok, summary} =
               Replay.replay_pending(Engine.client(engine), %{"wf" => fun}, "wf", page_size: 1)

      assert summary.inventory_uncertain
      refute summary.safe_to_deploy
    end

    test "no pending runs is safe" do
      {:ok, engine} = Engine.start()
      fun = fn _ctx, _ -> :ok end
      assert {:ok, summary} = Replay.replay_pending(Engine.client(engine), %{"wf" => fun}, "wf")
      assert summary.reports == []
      assert summary.safe_to_deploy
    end
  end

  describe "interrupted effects" do
    test "a rejected child with the interrupted header is returned as InterruptedError" do
      {:ok, engine} = Engine.start()

      preload = [
        promise("wf/0", "rejected", call_tags("charge"), interrupted_value())
      ]

      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")

      assert {:error, %InterruptedError{child_id: "wf/0"}} = Context.run(ctx, "charge", [])
    end

    test "a plain rejection returns ChildRejectedError, not InterruptedError" do
      {:ok, engine} = Engine.start()
      preload = [promise("wf/0", "rejected", call_tags("charge"), Codec.encode("boom"))]
      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")

      assert {:error, %ChildRejectedError{child_id: "wf/0", state: "rejected", reason: "boom"}} =
               Context.run(ctx, "charge", [])
    end

    test "idempotent functions run without markers" do
      {:ok, engine} = Engine.start()
      run_worker_task(engine, %{"wf" => fn _ctx, _ -> :ok end}, "wf")

      assert Engine.get(engine, "wf/inflight/0") == nil
      assert Engine.get(engine, "wf")["state"] == "resolved"
    end

    test "a non idempotent function opens and resolves a marker around the run" do
      {:ok, engine} = Engine.start()
      parent = self()

      fun = fn _ctx, _ ->
        send(parent, {:marker_while_running, Engine.get(engine, "wf/inflight/0")})
        "done"
      end

      run_worker_task(engine, %{"wf" => {fun, idempotent: false}}, "wf")

      assert_received {:marker_while_running, %{"state" => "pending", "tags" => tags}}
      assert tags == %{"workflow:marker" => "inflight"}
      assert Engine.get(engine, "wf/inflight/0")["state"] == "resolved"
      assert Engine.get(engine, "wf")["state"] == "resolved"

      assert Engine.log(engine)
             |> Enum.any?(fn
               {"promise.create", %{"id" => "wf/inflight/0", "timeoutAt" => t}} ->
                 t == 9_223_372_036_854_775_807

               _ ->
                 false
             end)
    end

    test "a pending marker means interrupted: the function is not run again" do
      {:ok, engine} =
        Engine.start([promise("wf/inflight/0", "pending", %{"workflow:marker" => "inflight"})])

      parent = self()
      fun = fn _ctx, _ -> send(parent, :ran) end
      run_worker_task(engine, %{"wf" => {fun, idempotent: false}}, "wf")

      refute_received :ran
      assert Engine.get(engine, "wf/inflight/0")["state"] == "resolved"
      settled = Engine.get(engine, "wf")
      assert settled["state"] == "rejected"
      assert settled["value"][:headers] == %{"workflow:error" => "interrupted"}
    end

    test "a resolved last marker allows the next attempt, which creates the next marker" do
      {:ok, engine} =
        Engine.start([promise("wf/inflight/0", "resolved", %{"workflow:marker" => "inflight"})])

      run_worker_task(engine, %{"wf" => {fn _, _ -> 1 end, idempotent: false}}, "wf")

      assert Engine.get(engine, "wf/inflight/1")["state"] == "resolved"
      assert Engine.get(engine, "wf")["state"] == "resolved"
    end

    test "a divergence preserves the marker until an outcome is recorded" do
      stored = [promise("wf/0", "resolved", call_tags("charge"), Codec.encode(1))]
      {:ok, engine} = Engine.start(stored)

      fun = fn ctx, _ -> Context.run(ctx, "refund", []) end
      run_worker_task(engine, %{"wf" => {fun, idempotent: false}}, "wf")

      assert Engine.get(engine, "wf/inflight/0")["state"] == "pending"
      assert Engine.get(engine, "wf")["state"] == "pending"
    end

    test "a failed completion keeps its marker and never reexecutes the effect" do
      {:ok, engine} = Engine.start()
      parent = self()

      fun = fn _, _ ->
        send(parent, :charged)
        "charged"
      end

      assert_failed_fulfillment(engine, fun)
      assert_received :charged
      refute_received :charged
    end

    test "a failed final rejection keeps its marker and never reexecutes the effect" do
      {:ok, engine} = Engine.start()
      parent = self()

      fun = fn _, _ ->
        send(parent, :charged)
        raise "declined"
      end

      assert_failed_fulfillment(engine, fun)
      assert_received :charged
      refute_received :charged
    end

    test "a failed interruption rejection keeps the old marker" do
      {:ok, engine} =
        Engine.start([promise("wf/inflight/0", "pending", %{"workflow:marker" => "inflight"})])

      parent = self()
      assert_failed_fulfillment(engine, fn _, _ -> send(parent, :charged) end)
      refute_received :charged
    end

    test "an unknown journal outcome keeps evidence of an unsafe effect" do
      {:ok, engine} = Engine.start()
      Engine.fail_next(engine, "task.fence", {:error, :econnrefused})
      parent = self()

      fun = fn ctx, _ ->
        send(parent, :charged)
        Context.version(ctx, "after-charge", 1)
      end

      functions = %{"wf" => {fun, idempotent: false, retry: DurableNats.RetryPolicy.never()}}
      run_worker_task(engine, functions, "wf")
      assert Engine.get(engine, "wf/inflight/0")["state"] == "pending"
      run_worker_task(engine, functions, "wf")
      assert_received :charged
      refute_received :charged
      assert Engine.get(engine, "wf")["value"][:headers] == %{"workflow:error" => "interrupted"}
    end

    test "repairing a divergence never authorizes repeating an unsafe root effect" do
      {:ok, engine} =
        Engine.start([promise("wf/0", "resolved", call_tags("charge"), Codec.encode(1))])

      parent = self()

      original = fn ctx, _ ->
        send(parent, :charged)
        Context.run(ctx, "refund", [])
      end

      repaired = fn ctx, _ ->
        send(parent, :charged)
        {:ok, value} = Context.run(ctx, "charge", [])
        value
      end

      run_worker_task(engine, %{"wf" => {original, idempotent: false}}, "wf")
      run_worker_task(engine, %{"wf" => {repaired, idempotent: false}}, "wf")
      assert_received :charged
      refute_received :charged
      assert Engine.get(engine, "wf")["state"] == "rejected"
      assert Engine.get(engine, "wf")["value"][:headers] == %{"workflow:error" => "interrupted"}
    end
  end

  describe "Context.version" do
    test "first arrival returns latest and persists the marker without consuming a sequence number" do
      {:ok, engine} = Engine.start()
      {:ok, ctx} = Context.start_link("wf", 1, [], Engine.client(engine), "nats://w")

      assert Context.version(ctx, "split-charge", 2) == 2

      marker = Engine.get(engine, "wf/version/split-charge")
      assert marker["state"] == "resolved"
      assert marker["tags"] == %{"workflow:version" => "split-charge"}
      assert Codec.decode(marker["value"]) == 2
      assert Codec.decode(marker["param"]) == 2
      assert marker["timeoutAt"] == 9_223_372_036_854_775_807

      assert_raise SuspendError, fn -> Context.run(ctx, "a", []) end
      assert Engine.get(engine, "wf/0")
    end

    test "a run already past the point under old code gets 0" do
      {:ok, engine} = Engine.start()
      preload = [promise("wf/0", "resolved", call_tags("a"), Codec.encode(1))]
      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")

      assert Context.version(ctx, "c", 3) == 0
      assert {:ok, 1} = Context.run(ctx, "a", [])
      assert Codec.decode(Engine.get(engine, "wf/version/c")["value"]) == 0
    end

    test "an in-progress run at the journal end returns latest" do
      {:ok, engine} = Engine.start()
      preload = [promise("wf/0", "resolved", call_tags("a"), Codec.encode(1))]
      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")

      assert {:ok, 1} = Context.run(ctx, "a", [])
      assert Context.version(ctx, "c", 3) == 3

      {:ok, ctx2} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")
      assert {:ok, 1} = Context.run(ctx2, "a", [])
      assert Context.version(ctx2, "c", 9) == 3
    end

    test "a stored marker wins over the current position and latest" do
      marker = promise("wf/version/c", "resolved", %{"workflow:version" => "c"}, Codec.encode(1))
      {:ok, engine} = Engine.start([marker])
      {:ok, ctx} = Context.start_link("wf", 1, [], Engine.client(engine), "nats://w")

      assert Context.version(ctx, "c", 5) == 1
      assert Engine.writes(engine) == []
    end

    test "a pending marker is resolved with the version from its param" do
      pending =
        promise("wf/version/c", "pending", %{"workflow:version" => "c"}, %{}, Codec.encode(0))

      {:ok, engine} = Engine.start([pending])
      {:ok, ctx} = Context.start_link("wf", 1, [], Engine.client(engine), "nats://w")

      assert Context.version(ctx, "c", 5) == 0
      marker = Engine.get(engine, "wf/version/c")
      assert marker["state"] == "resolved"
      assert Codec.decode(marker["value"]) == 0
    end

    test "replay returns a pending marker's version without writing" do
      stored = [
        promise("wf", "pending", %{"workflow:fn" => "wf"}),
        promise("wf/version/c", "pending", %{}, %{}, Codec.encode(1))
      ]

      {:ok, engine} = Engine.start(stored)
      fun = fn ctx, _ -> Context.version(ctx, "c", 5) end

      assert {:ok, %{outcome: {:completed, 1, nil}}} =
               Replay.replay(Engine.client(engine), %{"wf" => fun}, "wf")

      assert Engine.writes(engine) == []
    end

    test "a failed marker read raises TransientError" do
      client = %Client{transport: fn _, _ -> {:error, :econnrefused} end}
      {:ok, ctx} = Context.start_link("wf", 1, [], client, "nats://w")

      assert_raise DurableNats.TransientError, fn -> Context.version(ctx, "c", 2) end
    end

    test "a failed marker write releases the task instead of rejecting it" do
      {:ok, engine} = Engine.start()
      real = Engine.client(engine)

      transport = fn
        "task.fence", _ -> {:error, :econnrefused}
        kind, data -> real.transport.(kind, data)
      end

      Agent.update(engine, & &1)
      client = %{real | transport: transport}
      fun = fn ctx, _ -> Context.version(ctx, "c", 2) end

      promise =
        DurableNats.Wire.normalize_promise(promise("wf", "pending", %{"workflow:fn" => "wf"}))

      state = %{
        client: client,
        functions: %{"wf" => fun},
        worker_address: "nats://w",
        attempts: DurableNats.Attempts.new()
      }

      Worker.run_function("wf", 1, promise, [], state)

      kinds = engine |> Engine.writes() |> Enum.map(&elem(&1, 0))
      assert "task.release" in kinds
      refute "task.fulfill" in kinds
    end

    test "repeated calls in an attempt are stable" do
      {:ok, engine} = Engine.start()
      {:ok, ctx} = Context.start_link("wf", 1, [], Engine.client(engine), "nats://w")

      assert Context.version(ctx, "c", 2) == 2
      assert Context.version(ctx, "c", 9) == 2
    end
  end

  describe "Context.now and Context.random" do
    test "first arrival records an inline resolved child with the reserved identity" do
      {:ok, engine} = Engine.start()
      {:ok, ctx} = Context.start_link("wf", 1, [], Engine.client(engine), "nats://w")

      now = Context.now(ctx)
      assert is_integer(now)
      random = Context.random(ctx)
      assert is_float(random) and random >= 0.0 and random < 1.0

      first = Engine.get(engine, "wf/0")
      assert first["state"] == "resolved"

      assert first["tags"] == %{
               "workflow:fn" => "durable-nats:now",
               "workflow:parent" => "wf"
             }

      assert Codec.decode(first["value"]) == now

      second = Engine.get(engine, "wf/1")

      assert second["tags"] == %{
               "workflow:fn" => "durable-nats:random",
               "workflow:parent" => "wf"
             }

      assert Codec.decode(second["value"]) == random
      assert Engine.get(engine, "wf/2") == nil
    end

    test "replay returns the stored values" do
      {:ok, engine} = Engine.start()

      preload = [
        promise("wf/0", "resolved", %{"workflow:fn" => "durable-nats:now"}, Codec.encode(1234)),
        promise("wf/1", "resolved", %{"workflow:fn" => "durable-nats:random"}, Codec.encode(0.25))
      ]

      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")

      assert Context.now(ctx) == 1234
      assert Context.random(ctx) == 0.25
      assert Engine.writes(engine) == []
    end

    test "a pending child left by a crashed attempt is settled with its stored value" do
      pending =
        promise("wf/0", "pending", %{"workflow:fn" => "durable-nats:now"}, %{}, Codec.encode(77))

      {:ok, engine} = Engine.start([pending])
      {:ok, ctx} = Context.start_link("wf", 1, [pending], Engine.client(engine), "nats://w")

      assert Context.now(ctx) == 77
      assert Engine.get(engine, "wf/0")["state"] == "resolved"
    end

    test "swapping now for a step at the same position diverges" do
      {:ok, engine} = Engine.start()

      preload = [
        promise("wf/0", "resolved", %{"workflow:fn" => "durable-nats:now"}, Codec.encode(1))
      ]

      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")

      error = assert_raise NondeterminismError, fn -> Context.run(ctx, "charge", []) end
      assert error.expected == "workflow:fn=durable-nats:now"
      assert error.found == "workflow:fn=charge"

      preload = [promise("wf/0", "resolved", call_tags("charge"), Codec.encode(1))]
      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")

      error = assert_raise NondeterminismError, fn -> Context.random(ctx) end
      assert error.expected == "workflow:fn=charge"
      assert error.found == "workflow:fn=durable-nats:random"
    end

    test "the replay debugger returns stored values and reports a missing one as a new effect" do
      stored = [
        promise("wf", "pending", %{"workflow:fn" => "wf"}),
        promise("wf/0", "resolved", %{"workflow:fn" => "durable-nats:now"}, Codec.encode(42))
      ]

      {:ok, engine} = Engine.start(stored)

      fun = fn ctx, _ ->
        t = Context.now(ctx)
        r = Context.random(ctx)
        {t, r}
      end

      assert {:ok, report} = Replay.replay(Engine.client(engine), %{"wf" => fun}, "wf")
      assert {:new_effect, %{child_id: "wf/1", kind: :random}} = report.outcome

      assert [%{kind: :now, outcome: {:resolved, 42}}, %{kind: :random, outcome: :missing}] =
               report.calls

      assert Engine.writes(engine) == []
    end

    test "reserved names are rejected for registration and Context.run" do
      {:ok, engine} = Engine.start()
      client = Engine.client(engine)
      reserved = %{"durable-nats:now" => fn _, _ -> 1 end}

      assert {:error, {:reserved_function_name, "durable-nats:now"}} =
               Worker.start_link(client, reserved)

      assert {:error, {:reserved_function_name, "durable-nats:now"}} =
               Replay.replay(client, reserved, "wf")

      {:ok, ctx} = Context.start_link("wf", 1, [], client, "nats://w")
      assert_raise ArgumentError, fn -> Context.run(ctx, "durable-nats:random", []) end
    end
  end

  describe "Context.uuid" do
    defp assert_uuid_v4(value) do
      assert String.match?(
               value,
               ~r/\A[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\z/
             )
    end

    test "first arrival records an inline resolved child with the reserved identity" do
      {:ok, engine} = Engine.start()
      {:ok, ctx} = Context.start_link("wf", 1, [], Engine.client(engine), "nats://w")

      value = Context.uuid(ctx)
      assert_uuid_v4(value)

      child = Engine.get(engine, "wf/0")
      assert child["state"] == "resolved"

      assert child["tags"] == %{
               "workflow:fn" => "durable-nats:uuid",
               "workflow:parent" => "wf"
             }

      assert Codec.decode(child["value"]) == value
      assert Engine.get(engine, "wf/1") == nil
    end

    test "two calls in one run are distinct and replay returns both stored values" do
      {:ok, engine} = Engine.start()
      client = Engine.client(engine)
      {:ok, ctx} = Context.start_link("wf", 1, [], client, "nats://w")

      first = Context.uuid(ctx)
      second = Context.uuid(ctx)
      assert_uuid_v4(first)
      assert_uuid_v4(second)
      assert first != second

      journal = [Engine.get(engine, "wf/0"), Engine.get(engine, "wf/1")]
      writes = Engine.writes(engine)
      {:ok, replay} = Context.start_link("wf", 1, journal, client, "nats://w")

      assert Context.uuid(replay) == first
      assert Context.uuid(replay) == second
      assert Engine.writes(engine) == writes
    end

    test "a pending child left by a crashed attempt is settled with its stored value" do
      value = "018f4f6e-7c3d-4f2b-8a91-0f2e3d4c5b6a"

      pending =
        promise(
          "wf/0",
          "pending",
          %{"workflow:fn" => "durable-nats:uuid"},
          %{},
          Codec.encode(value)
        )

      {:ok, engine} = Engine.start([pending])
      {:ok, ctx} = Context.start_link("wf", 1, [pending], Engine.client(engine), "nats://w")

      assert Context.uuid(ctx) == value
      assert Engine.get(engine, "wf/0")["state"] == "resolved"
    end

    test "swapping uuid for a step at the same position diverges" do
      {:ok, engine} = Engine.start()

      preload = [
        promise(
          "wf/0",
          "resolved",
          %{"workflow:fn" => "durable-nats:uuid"},
          Codec.encode("018f4f6e-7c3d-4f2b-8a91-0f2e3d4c5b6a")
        )
      ]

      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")

      error = assert_raise NondeterminismError, fn -> Context.run(ctx, "charge", []) end
      assert error.expected == "workflow:fn=durable-nats:uuid"
      assert error.found == "workflow:fn=charge"

      preload = [promise("wf/0", "resolved", call_tags("charge"), Codec.encode(1))]
      {:ok, ctx} = Context.start_link("wf", 1, preload, Engine.client(engine), "nats://w")

      error = assert_raise NondeterminismError, fn -> Context.uuid(ctx) end
      assert error.expected == "workflow:fn=charge"
      assert error.found == "workflow:fn=durable-nats:uuid"
    end
  end

  describe "Replay.replay" do
    defp registry_fun(fun), do: %{"wf" => fun}

    defp stored_run(root_state, root_value) do
      [
        promise("wf", root_state, %{"workflow:fn" => "wf"}, root_value, Codec.encode([])),
        promise("wf/0", "resolved", call_tags("a"), Codec.encode(10)),
        promise("wf/1", "resolved", timer_tags())
      ]
    end

    test "completed with a matching stored value, and nothing is written" do
      {:ok, engine} = Engine.start(stored_run("resolved", Codec.encode(11)))

      fun = fn ctx, _ ->
        {:ok, a} = Context.run(ctx, "a", [])
        {:ok, nil} = Context.sleep(ctx, 5)
        a + 1
      end

      assert {:ok, report} = Replay.replay(Engine.client(engine), registry_fun(fun), "wf")
      assert {:completed, 11, true} = report.outcome
      assert [%{seq: 0, child_id: "wf/0", kind: :run, name: "a"} | _] = report.calls
      assert Enum.map(report.calls, & &1.kind) == [:run, :sleep]
      assert Engine.writes(engine) == []
    end

    test "completed with a different value is flagged" do
      {:ok, engine} = Engine.start(stored_run("resolved", Codec.encode(99)))

      fun = fn ctx, _ ->
        {:ok, a} = Context.run(ctx, "a", [])
        Context.sleep(ctx, 5)
        a
      end

      assert {:ok, %{outcome: {:completed, 10, false}}} =
               Replay.replay(Engine.client(engine), registry_fun(fun), "wf")
    end

    test "completed against a pending root has no comparison" do
      {:ok, engine} = Engine.start(stored_run("pending", %{}))

      fun = fn ctx, _ ->
        Context.run(ctx, "a", [])
        Context.sleep(ctx, 5)
        :ok
      end

      assert {:ok, %{outcome: {:completed, :ok, nil}}} =
               Replay.replay(Engine.client(engine), registry_fun(fun), "wf")
    end

    test "failed compares with a stored rejection" do
      {:ok, engine} = Engine.start(stored_run("rejected", Codec.encode("boom")))

      fun = fn ctx, _ ->
        Context.run(ctx, "a", [])
        Context.sleep(ctx, 5)
        raise "boom"
      end

      assert {:ok, %{outcome: {:failed, %RuntimeError{}, true}}} =
               Replay.replay(Engine.client(engine), registry_fun(fun), "wf")
    end

    test "diverged" do
      {:ok, engine} = Engine.start(stored_run("pending", %{}))
      fun = fn ctx, _ -> Context.run(ctx, "b", []) end
      assert {:ok, report} = Replay.replay(Engine.client(engine), registry_fun(fun), "wf")
      assert {:diverged, %NondeterminismError{child_id: "wf/0"}} = report.outcome
      assert Engine.writes(engine) == []
    end

    test "new effect past the end of the journal" do
      {:ok, engine} = Engine.start(stored_run("pending", %{}))

      fun = fn ctx, _ ->
        Context.run(ctx, "a", [])
        Context.sleep(ctx, 5)
        Context.run(ctx, "c", [])
      end

      assert {:ok, report} = Replay.replay(Engine.client(engine), registry_fun(fun), "wf")
      assert {:new_effect, %{child_id: "wf/2", name: "c"}} = report.outcome
      assert Engine.writes(engine) == []
    end

    test "frontier at a pending child" do
      stored = [
        promise("wf", "pending", %{"workflow:fn" => "wf"}),
        promise("wf/0", "pending", call_tags("a"))
      ]

      {:ok, engine} = Engine.start(stored)
      fun = fn ctx, _ -> Context.run(ctx, "a", []) end

      assert {:ok, %{outcome: {:frontier, "wf/0"}}} =
               Replay.replay(Engine.client(engine), registry_fun(fun), "wf")

      assert Engine.writes(engine) == []
    end

    test "version reads markers and never writes" do
      stored = [
        promise("wf", "pending", %{"workflow:fn" => "wf"}),
        promise("wf/0", "resolved", call_tags("a"), Codec.encode(1))
      ]

      {:ok, engine} = Engine.start(stored)

      fun = fn ctx, _ ->
        Context.run(ctx, "a", [])
        Context.version(ctx, "c", 4)
      end

      assert {:ok, %{outcome: {:completed, 4, nil}, calls: calls}} =
               Replay.replay(Engine.client(engine), registry_fun(fun), "wf")

      assert List.last(calls).kind == :version
      assert Engine.writes(engine) == []
      assert Engine.get(engine, "wf/version/c") == nil
    end

    test "accepts a bare transport function and reports missing functions" do
      {:ok, engine} = Engine.start(stored_run("pending", %{}))
      client = Engine.client(engine)

      assert {:error, {:function_not_found, "wf"}} = Replay.replay(client.transport, %{}, "wf")
      assert {:error, {404, _, _}} = Replay.replay(client.transport, %{}, "missing")
    end

    test "malformed root arguments return a replay error instead of raising" do
      malformed =
        promise("wf", "pending", %{"workflow:fn" => "wf"}, %{}, %{"data" => "not-base64"})

      {:ok, engine} = Engine.start([malformed])

      assert {:error, {:decode_error, %Jason.DecodeError{}}} =
               Replay.replay(Engine.client(engine), registry_fun(fn _ctx, _args -> :ok end), "wf")
    end

    test "malformed stored root values return a replay error instead of raising" do
      malformed =
        promise(
          "wf",
          "resolved",
          %{"workflow:fn" => "wf"},
          %{"data" => "not-base64"},
          Codec.encode([])
        )

      {:ok, engine} = Engine.start([malformed])

      assert {:ok, %{outcome: {:completed, :ok, false}}} =
               Replay.replay(Engine.client(engine), registry_fun(fn _ctx, _args -> :ok end), "wf")
    end
  end

  describe "infrastructure failures during a call" do
    defp failing_fence(error) do
      {:ok, engine} = Engine.start()
      real = Engine.client(engine)

      transport = fn
        "task.fence", _ -> {:error, error}
        kind, data -> real.transport.(kind, data)
      end

      {engine, %{real | transport: transport}}
    end

    defp run_with(engine, client, fun) do
      Agent.update(engine, fn s ->
        put_in(s.promises["wf"], promise("wf", "pending", %{"workflow:fn" => "wf"}))
      end)

      state = %{
        client: client,
        functions: %{"wf" => fun},
        worker_address: "nats://w",
        attempts: DurableNats.Attempts.new()
      }

      Worker.run_function(
        "wf",
        1,
        DurableNats.Wire.normalize_promise(Engine.get(engine, "wf")),
        [],
        state
      )

      engine |> Engine.writes() |> Enum.map(&elem(&1, 0))
    end

    test "a failed child creation releases the task instead of suspending it" do
      {engine, client} = failing_fence({503, "task.fence", %{}})

      kinds =
        run_with(engine, client, fn ctx, _ ->
          Context.run(ctx, "a", [])
        end)

      assert "task.release" in kinds
      refute "task.fulfill" in kinds
      refute "task.suspend" in kinds
    end

    test "a failed timer creation releases the task" do
      {engine, client} = failing_fence(:timeout)
      kinds = run_with(engine, client, fn ctx, _ -> Context.sleep(ctx, 10) end)

      assert "task.release" in kinds
      refute "task.fulfill" in kinds
    end

    test "a function that swallows the failure and returns is released, not settled" do
      {engine, client} = failing_fence(:econnrefused)

      kinds =
        run_with(engine, client, fn ctx, _ ->
          try do
            Context.run(ctx, "a", [])
          rescue
            DurableNats.TransientError -> :early
          end
        end)

      assert "task.release" in kinds
      refute "task.fulfill" in kinds
    end

    test "a function that swallows the failure and raises is released, not rejected" do
      {engine, client} = failing_fence(:econnrefused)

      kinds =
        run_with(engine, client, fn ctx, _ ->
          try do
            Context.run(ctx, "a", [])
          rescue
            DurableNats.TransientError -> raise "user"
          end
        end)

      assert "task.release" in kinds
      refute "task.fulfill" in kinds
    end

    test "a client error from the server is not an infrastructure failure" do
      {:ok, ctx} =
        Context.start_link(
          "wf",
          1,
          [],
          %Client{transport: fn _, _ -> {:error, {400, "task.fence", %{}}} end},
          "nats://w"
        )

      assert_raise DurableNats.RequestError, fn -> Context.run(ctx, "a", []) end
      assert Context.aborted(ctx) == nil
    end

    test "the abort is kept on the context" do
      {:ok, ctx} =
        Context.start_link(
          "wf",
          1,
          [],
          %Client{transport: fn _, _ -> {:error, :econnrefused} end},
          "nats://w"
        )

      assert_raise DurableNats.TransientError, fn -> Context.run(ctx, "a", []) end
      assert %DurableNats.TransientError{} = Context.aborted(ctx)
    end
  end

  describe "recorded values adopt the journal's retained record" do
    test "now uses the param of an existing record returned by create" do
      retained = 1_700_000_000_123

      existing =
        promise(
          "wf/0",
          "pending",
          %{"workflow:fn" => "durable-nats:now"},
          %{},
          Codec.encode(retained)
        )

      {:ok, engine} = Engine.start([existing])
      {:ok, ctx} = Context.start_link("wf", 1, [], Engine.client(engine), "nats://w")

      assert Context.now(ctx) == retained
      assert Codec.decode(Engine.get(engine, "wf/0")["param"]) == retained
      assert Codec.decode(Engine.get(engine, "wf/0")["value"]) == retained
    end

    test "random uses the param of an existing record returned by create" do
      retained = 0.25

      existing =
        promise(
          "wf/0",
          "pending",
          %{"workflow:fn" => "durable-nats:random"},
          %{},
          Codec.encode(retained)
        )

      {:ok, engine} = Engine.start([existing])
      {:ok, ctx} = Context.start_link("wf", 1, [], Engine.client(engine), "nats://w")

      assert Context.random(ctx) == retained
      assert Codec.decode(Engine.get(engine, "wf/0")["param"]) == retained
      assert Codec.decode(Engine.get(engine, "wf/0")["value"]) == retained
    end

    test "uuid uses the param of an existing record returned by create" do
      retained = "018f4f6e-7c3d-4f2b-8a91-0f2e3d4c5b6a"

      existing =
        promise(
          "wf/0",
          "pending",
          %{"workflow:fn" => "durable-nats:uuid"},
          %{},
          Codec.encode(retained)
        )

      {:ok, engine} = Engine.start([existing])
      {:ok, ctx} = Context.start_link("wf", 1, [], Engine.client(engine), "nats://w")

      assert Context.uuid(ctx) == retained
      assert Codec.decode(Engine.get(engine, "wf/0")["param"]) == retained
      assert Codec.decode(Engine.get(engine, "wf/0")["value"]) == retained
    end

    test "now returns the first settlement carried by the settle reply" do
      {:ok, engine} = Engine.start()
      winner = 1_700_000_000_999

      client =
        settle_reply(
          Engine.client(engine),
          "wf/0",
          "durable-nats:now",
          Codec.encode(1),
          Codec.encode(winner)
        )

      {:ok, ctx} = Context.start_link("wf", 1, [], client, "nats://w")

      assert Context.now(ctx) == winner
    end

    test "random returns the first settlement carried by the settle reply" do
      {:ok, engine} = Engine.start()
      winner = 0.5

      client =
        settle_reply(
          Engine.client(engine),
          "wf/0",
          "durable-nats:random",
          Codec.encode(0.0),
          Codec.encode(winner)
        )

      {:ok, ctx} = Context.start_link("wf", 1, [], client, "nats://w")

      assert Context.random(ctx) == winner
    end

    test "uuid returns the first settlement carried by the settle reply" do
      {:ok, engine} = Engine.start()
      winner = "11111111-1111-4111-8111-111111111111"

      client =
        settle_reply(
          Engine.client(engine),
          "wf/0",
          "durable-nats:uuid",
          Codec.encode("00000000-0000-4000-8000-000000000000"),
          Codec.encode(winner)
        )

      {:ok, ctx} = Context.start_link("wf", 1, [], client, "nats://w")

      assert Context.uuid(ctx) == winner
    end

    test "a pending recorded child adopts the first settlement carried by the settle reply" do
      retained = 77
      winner = 88

      pending =
        promise(
          "wf/0",
          "pending",
          %{"workflow:fn" => "durable-nats:now"},
          %{},
          Codec.encode(retained)
        )

      {:ok, engine} = Engine.start([pending])

      client =
        settle_reply(
          Engine.client(engine),
          "wf/0",
          "durable-nats:now",
          Codec.encode(retained),
          Codec.encode(winner)
        )

      {:ok, ctx} = Context.start_link("wf", 1, [pending], client, "nats://w")

      assert Context.now(ctx) == winner
    end

    defp settle_reply(client, id, name, param, value) do
      settled =
        DurableNats.Wire.normalize_promise(%{
          "id" => id,
          "state" => "resolved",
          "param" => param,
          "value" => value,
          "tags" => %{"workflow:fn" => name},
          "timeoutAt" => 0,
          "createdAt" => 0
        })

      %{
        client
        | transport: fn
            "task.fence",
            %{"action" => %{"kind" => "promise.settle", "data" => %{"id" => ^id}}} ->
              {:ok, %{data: %{action: %{data: %{promise: settled}}}}}

            kind, data ->
              client.transport.(kind, data)
          end
      }
    end
  end

  defp run_worker_task(engine, functions, task_id) do
    unless Engine.get(engine, task_id) do
      Agent.update(engine, fn s ->
        put_in(s.promises[task_id], promise(task_id, "pending", %{"workflow:fn" => task_id}))
      end)
    end

    state = %{
      client: Engine.client(engine),
      functions: functions,
      worker_address: "nats://w",
      attempts: DurableNats.Attempts.new()
    }

    Worker.run_function(
      task_id,
      1,
      DurableNats.Wire.normalize_promise(Engine.get(engine, task_id)),
      [],
      state
    )
  end

  defp assert_failed_fulfillment(engine, fun) do
    Engine.fail_next(engine, "task.fulfill", {:error, :econnrefused})
    functions = %{"wf" => {fun, idempotent: false, retry: DurableNats.RetryPolicy.never()}}
    run_worker_task(engine, functions, "wf")
    assert Engine.get(engine, "wf/inflight/0")["state"] == "pending"
    assert Engine.get(engine, "wf")["state"] == "pending"
    run_worker_task(engine, functions, "wf")
    assert Engine.get(engine, "wf")["state"] == "rejected"
    assert Engine.get(engine, "wf")["value"][:headers] == %{"workflow:error" => "interrupted"}
  end

  describe "protected replay corruption" do
    @protected_origin "replay-corruption"
    @protected_sentinel "REPLAY-PLAINTEXT-4f2a81"

    defp raw_key(byte), do: :binary.copy(<<byte>>, 32)

    defp key_material(byte), do: {:binary, raw_key(byte)}

    defp protection(current \\ "k1", keys \\ nil) do
      PayloadProtection.new(%{
        @protected_origin => %{
          "current" => current,
          "keys" =>
            keys ||
              %{
                "k1" =>
                  KeyEntry.new(%{
                    encryptionKey: key_material(1),
                    fingerprintKey: key_material(2),
                    readOnly: false
                  })
              }
        }
      })
    end

    defp protected_client(engine, config) do
      %{
        Engine.client(engine)
        | origin: @protected_origin,
          payload_protection: config
      }
    end

    defp sealed(client, id, field, value, outcome \\ nil) do
      Codec.encode(
        value,
        Codec.context_opts(client, promise_id: id, field: field, outcome: outcome)
      )
    end

    defp tamper_ciphertext(value) do
      data = Map.get(value, :data) || Map.get(value, "data")
      raw = Base.url_decode64!(data, padding: false)
      [_, ciphertext] = Regex.run(~r/"ciphertext":"([A-Za-z0-9_-]*)"/, raw)

      replacement =
        if String.starts_with?(ciphertext, "A") do
          "B" <> String.slice(ciphertext, 1, String.length(ciphertext) - 1)
        else
          "A" <> String.slice(ciphertext, 1, String.length(ciphertext) - 1)
        end

      tampered =
        String.replace(
          raw,
          ~s("ciphertext":") <> ciphertext <> ~s("),
          ~s("ciphertext":") <> replacement <> ~s(")
        )

      Map.put(value, :data, Base.url_encode64(tampered, padding: false))
    end

    test "a tampered protected root param is corrupt and never exposed" do
      config = protection()
      client = protected_client(nil, config)
      param = client |> sealed("wf", :param, [@protected_sentinel]) |> tamper_ciphertext()
      root = promise("wf", "pending", %{"workflow:fn" => "wf"}, %{}, param)
      {:ok, engine} = Engine.start([root])
      client = protected_client(engine, config)

      assert {:ok, report} =
               Replay.replay(client, %{"wf" => fn _ctx, _args -> :ok end}, "wf")

      assert {:corrupt,
              %Replay.Corrupt{type: "AuthenticationFailed", reason: :authentication_failed}} =
               report.outcome

      assert report.calls == []

      for rendered <- [inspect(report), to_string(report), Jason.encode!(report)] do
        assert rendered =~ "AuthenticationFailed"
        assert rendered =~ "authentication_failed"
        refute rendered =~ @protected_sentinel
        refute rendered =~ param.data
      end
    end

    test "a protected value replayed without protection returns a decode error tuple" do
      config = protection()
      client = protected_client(nil, config)
      param = sealed(client, "wf", :param, [@protected_sentinel])
      root = promise("wf", "pending", %{"workflow:fn" => "wf"}, %{}, param)
      {:ok, engine} = Engine.start([root])

      assert {:error, {:decode_error, %UnsupportedEnvelope{reason: :protection_not_configured}}} =
               Replay.replay(Engine.client(engine), %{"wf" => fn _ctx, _args -> :ok end}, "wf")
    end

    test "a tampered settled root value is corrupt even when code returns" do
      config = protection()
      client = protected_client(nil, config)

      param = sealed(client, "wf", :param, [])

      value =
        client
        |> sealed("wf", :value, %{"secret" => @protected_sentinel}, "resolved")
        |> tamper_ciphertext()

      root = promise("wf", "resolved", %{"workflow:fn" => "wf"}, value, param)
      {:ok, engine} = Engine.start([root])
      client = protected_client(engine, config)

      assert {:ok, report} =
               Replay.replay(
                 client,
                 %{"wf" => fn _ctx, _args -> %{"secret" => @protected_sentinel} end},
                 "wf"
               )

      assert {:corrupt,
              %Replay.Corrupt{type: "AuthenticationFailed", reason: :authentication_failed}} =
               report.outcome

      for rendered <- [inspect(report), to_string(report), Jason.encode!(report)] do
        refute rendered =~ @protected_sentinel
        refute rendered =~ value.data
      end
    end

    test "a tampered protected child value is corrupt" do
      config = protection()
      client = protected_client(nil, config)
      root_param = sealed(client, "wf", :param, [])
      child_param = sealed(client, "wf/0", :param, [])

      child_value =
        client
        |> sealed("wf/0", :value, %{"secret" => @protected_sentinel}, "resolved")
        |> tamper_ciphertext()

      stored = [
        promise("wf", "pending", %{"workflow:fn" => "wf"}, %{}, root_param),
        promise("wf/0", "resolved", call_tags("child"), child_value, child_param)
      ]

      {:ok, engine} = Engine.start(stored)
      client = protected_client(engine, config)

      fun = fn ctx, _args ->
        {:ok, value} = Context.run(ctx, "child", [])
        value
      end

      assert {:ok, report} = Replay.replay(client, %{"wf" => fun}, "wf")

      assert {:corrupt,
              %Replay.Corrupt{type: "AuthenticationFailed", reason: :authentication_failed}} =
               report.outcome

      for rendered <- [inspect(report), to_string(report), Jason.encode!(report)] do
        refute rendered =~ @protected_sentinel
        refute rendered =~ child_value.data
      end
    end

    test "a missing key alias is corrupt with only the stable type and reason" do
      config = protection()
      client = protected_client(nil, config)
      param = sealed(client, "wf", :param, [])
      root = promise("wf", "pending", %{"workflow:fn" => "wf"}, %{}, param)
      {:ok, engine} = Engine.start([root])

      other_keys = %{
        "k2" =>
          KeyEntry.new(%{
            encryptionKey: key_material(3),
            fingerprintKey: key_material(4),
            readOnly: false
          })
      }

      other = protection("k2", other_keys)

      assert {:ok, report} =
               Replay.replay(
                 protected_client(engine, other),
                 %{
                   "wf" => fn _ctx, _args -> :ok end
                 },
                 "wf"
               )

      assert {:corrupt, %Replay.Corrupt{type: "KeyNotFound", reason: :key_not_found}} =
               report.outcome

      for rendered <- [inspect(report), to_string(report), Jason.encode!(report)] do
        assert rendered =~ "KeyNotFound"
        assert rendered =~ "key_not_found"
        refute rendered =~ param.data
      end
    end

    test "lifecycle settlements are not decoded as protected Values" do
      config = protection()
      client = protected_client(nil, config)
      param = sealed(client, "wf", :param, [])

      for state <- ["rejected_timedout", "rejected_canceled"] do
        value =
          client
          |> sealed("wf", :value, %{"secret" => @protected_sentinel}, "resolved")
          |> tamper_ciphertext()

        root = promise("wf", state, %{"workflow:fn" => "wf"}, value, param)
        {:ok, engine} = Engine.start([root])

        assert {:ok, report} =
                 Replay.replay(
                   protected_client(engine, config),
                   %{"wf" => fn _ctx, _args -> raise "boom" end},
                   "wf"
                 )

        assert {:failed, %RuntimeError{message: "boom"}, false} = report.outcome
        refute match?({:corrupt, _}, report.outcome)
      end
    end

    test "a batch continues past a corrupt run, counts it, and redacts exports" do
      config = protection()
      client = protected_client(nil, config)
      clean_a = sealed(client, "a", :param, [])
      clean_c = sealed(client, "c", :param, [])
      corrupt_b = client |> sealed("b", :param, [@protected_sentinel]) |> tamper_ciphertext()

      roots = [
        promise("a", "pending", %{"workflow:fn" => "wf"}, %{}, clean_a),
        promise("b", "pending", %{"workflow:fn" => "wf"}, %{}, corrupt_b),
        promise("c", "pending", %{"workflow:fn" => "wf"}, %{}, clean_c)
      ]

      {:ok, engine} = Engine.start(roots)
      client = protected_client(engine, config)

      fun = fn _ctx, _args -> %{"secret" => @protected_sentinel} end

      assert {:ok, summary} =
               Replay.replay_pending(client, %{"wf" => fun}, "wf",
                 payload_protection: config,
                 origin: @protected_origin
               )

      assert Enum.map(summary.reports, & &1.root_id) == ["a", "b", "c"]

      assert summary.counts == %{
               completed: 2,
               failed: 0,
               diverged: 0,
               new_effect: 0,
               frontier: 0,
               corrupt: 1
             }

      refute summary.safe_to_deploy
      refute summary.truncated
      refute summary.inventory_uncertain

      assert [%{outcome: {:completed, %{"secret" => @protected_sentinel}, nil}}, _, _] =
               summary.reports

      for rendered <- [inspect(summary), to_string(summary), Jason.encode!(summary)] do
        assert rendered =~ "corrupt"
        assert rendered =~ "AuthenticationFailed"
        assert rendered =~ "authentication_failed"
        refute rendered =~ @protected_sentinel
        refute rendered =~ corrupt_b.data
      end

      assert ["promise.search"] = Engine.writes(engine) |> Enum.map(&elem(&1, 0)) |> Enum.uniq()
    end
  end
end
