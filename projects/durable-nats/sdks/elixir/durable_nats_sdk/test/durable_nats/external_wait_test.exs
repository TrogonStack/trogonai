defmodule DurableNats.ExternalWaitTest do
  use ExUnit.Case, async: false

  alias DurableNats.{
    Attempts,
    Client,
    Codec,
    Context,
    ExternalWait,
    Replay,
    RetryPolicy,
    Worker
  }

  @max_i64 9_223_372_036_854_775_807
  @external_tag "workflow:external"

  defmodule Engine do
    @moduledoc false

    alias DurableNats.Wire

    def start(promises \\ []) do
      Agent.start_link(fn ->
        %{promises: Map.new(promises, &{&1.id, &1}), log: [], clock: 1}
      end)
    end

    def client(engine) do
      %Client{group: "test", origin: "test", transport: &handle(engine, &1, &2)}
    end

    def get(engine, id), do: Agent.get(engine, & &1.promises[id])

    def log(engine), do: engine |> Agent.get(& &1.log) |> Enum.reverse()

    def writes(engine) do
      engine
      |> log()
      |> Enum.reject(fn {kind, _data} -> kind == "promise.get" end)
    end

    defp handle(engine, kind, data) do
      Agent.get_and_update(engine, fn state ->
        state = %{state | log: [{kind, data} | state.log]}
        apply_request(kind, data, state)
      end)
    end

    defp apply_request("promise.get", %{"id" => id}, state) do
      reply =
        case state.promises[id] do
          nil -> {:error, {404, "promise.get", "not found"}}
          promise -> {:ok, %{data: %{promise: promise}}}
        end

      {reply, state}
    end

    defp apply_request("promise.create", data, state) do
      {promise, state} = create(data, state)
      {{:ok, %{data: %{promise: promise}}}, state}
    end

    defp apply_request("promise.settle", data, state) do
      {promise, state} = settle(data, state)
      {{:ok, %{data: %{promise: promise}}}, state}
    end

    defp apply_request(
           "task.fence",
           %{"action" => %{"kind" => "promise.create", "data" => data}},
           state
         ) do
      {promise, state} = create(data, state)

      reply =
        {:ok, %{data: %{action: %{data: %{promise: promise}}, preload: []}}}

      {reply, state}
    end

    defp apply_request(
           "task.fence",
           %{"action" => %{"kind" => "promise.settle", "data" => data}},
           state
         ) do
      {promise, state} = settle(data, state)

      reply =
        {:ok, %{data: %{action: %{data: %{promise: promise}}, preload: []}}}

      {reply, state}
    end

    defp apply_request("task.suspend", _data, state) do
      {{:ok, %{head: %{status: 200}, data: %{}}}, state}
    end

    defp apply_request("task.fulfill", %{"action" => %{"data" => data}}, state) do
      {promise, state} = settle(data, state)
      {{:ok, %{data: %{promise: promise}}}, state}
    end

    defp apply_request(_kind, _data, state), do: {{:ok, %{data: %{}}}, state}

    defp create(data, state) do
      id = data["id"]

      case state.promises[id] do
        nil ->
          promise = %{
            id: id,
            state: "pending",
            param: Wire.normalize_value(data["param"] || %{}),
            value: %{},
            tags: data["tags"] || %{},
            timeoutAt: data["timeoutAt"] || 0,
            createdAt: 0
          }

          {promise, put_in(state.promises[id], promise)}

        promise ->
          {promise, state}
      end
    end

    defp settle(data, state) do
      id = data["id"]

      case state.promises[id] do
        nil ->
          {nil, state}

        %{state: "pending"} = promise ->
          settled =
            promise
            |> Map.put(:state, data["state"])
            |> Map.put(:value, Wire.normalize_value(data["value"] || %{}))
            |> Map.put(:settledAt, state.clock)

          state = %{state | clock: state.clock + 1}
          {settled, put_in(state.promises[id], settled)}

        promise ->
          {promise, state}
      end
    end
  end

  defp root(id, approval_id, state \\ "pending", value \\ %{}) do
    %{
      id: id,
      state: state,
      param: Codec.encode([approval_id]),
      value: value,
      tags: %{"workflow:fn" => "approval_workflow"},
      timeoutAt: @max_i64,
      createdAt: 0
    }
  end

  defp external_promise(id, state, value) do
    %{
      id: id,
      state: state,
      param: %{},
      value: Codec.encode(value),
      tags: %{@external_tag => "true"},
      timeoutAt: @max_i64,
      createdAt: 0
    }
  end

  defp timer_promise(id, state, value) do
    %{
      id: id,
      state: state,
      param: %{},
      value: Codec.encode(value),
      tags: %{"workflow:timer" => "true"},
      timeoutAt: @max_i64,
      createdAt: 0
    }
  end

  defp approval_workflow(ctx, [approval_id]) do
    case Context.external(ctx, approval_id) do
      {:ok, decision} -> decision
      {:error, error} -> raise error
    end
  end

  defp approval_then_sleep(ctx, [approval_id]) do
    case Context.external(ctx, approval_id) do
      {:ok, _decision} -> :ok
      {:error, error} -> raise error
    end

    case Context.sleep(ctx, 5_000) do
      {:ok, nil} -> :ok
      {:error, error} -> raise error
    end

    %{"approved" => true}
  end

  defp run_worker(engine, functions, root_id) do
    state = %{
      client: Engine.client(engine),
      functions: functions,
      attempts: Attempts.new(),
      worker_address: "nats://workers.test"
    }

    Worker.run_function(root_id, 1, Engine.get(engine, root_id), [], state)
  end

  defp approval_functions(retry \\ nil) do
    fun = &approval_workflow/2

    case retry do
      nil -> %{"approval_workflow" => fun}
      policy -> %{"approval_workflow" => {fun, retry: policy}}
    end
  end

  test "an approval settled before the waiter starts completes without suspending" do
    approval_id = "order-42/approval"
    {:ok, engine} = Engine.start([root("order-42", approval_id)])
    client = Engine.client(engine)

    assert {:ok, _settled} =
             Client.resolve_external(client, approval_id, %{approved: true})

    assert :ok = run_worker(engine, approval_functions(), "order-42")

    stored = Engine.get(engine, "order-42")
    assert stored.state == "resolved"
    assert Codec.decode(stored.value) == %{"approved" => true}

    refute Enum.any?(Engine.writes(engine), fn {kind, _} -> kind == "task.suspend" end)
  end

  test "an approval settled after suspension resumes the same run" do
    approval_id = "order-43/approval"
    {:ok, engine} = Engine.start([root("order-43", approval_id)])
    client = Engine.client(engine)

    assert :ok = run_worker(engine, approval_functions(), "order-43")

    pending = Engine.get(engine, approval_id)
    assert pending.state == "pending"
    assert pending.tags == %{@external_tag => "true"}
    assert Enum.any?(Engine.writes(engine), fn {kind, _} -> kind == "task.suspend" end)

    assert {:ok, _} = Client.resolve_external(client, approval_id, %{approved: true})
    assert :ok = run_worker(engine, approval_functions(), "order-43")

    stored = Engine.get(engine, "order-43")
    assert stored.state == "resolved"
    assert Codec.decode(stored.value) == %{"approved" => true}
  end

  test "an external wait does not consume a workflow sequence number" do
    approval_id = "order-sequence/approval"
    {:ok, engine} = Engine.start()
    client = Engine.client(engine)

    assert {:ok, _} = Client.resolve_external(client, approval_id, "approved")
    {:ok, ctx} = Context.start_link("order-sequence", 1, [], client, "nats://workers.test")

    assert {:ok, "approved"} = Context.external(ctx, approval_id)
    assert_raise DurableNats.SuspendError, fn -> Context.run(ctx, "charge", []) end
    assert Engine.get(engine, "order-sequence/0")
    assert Engine.get(engine, "order-sequence/1") == nil

    Agent.stop(ctx)
  end

  test "settlement uses the shared external-promise wire contract" do
    approval_id = "order-wire/approval"
    {:ok, engine} = Engine.start()
    client = Engine.client(engine)

    assert {:ok, _} = Client.resolve_external(client, approval_id, %{approved: true})

    {_, create} =
      Enum.find(Engine.log(engine), fn {kind, _} -> kind == "promise.create" end)

    assert create == %{
             "id" => approval_id,
             "timeoutAt" => @max_i64,
             "param" => %{},
             "tags" => %{@external_tag => "true"}
           }

    {_, settle} =
      Enum.find(Engine.log(engine), fn {kind, _} -> kind == "promise.settle" end)

    assert settle == %{
             "id" => approval_id,
             "state" => "resolved",
             "value" => Codec.encode(%{approved: true})
           }
  end

  test "repeated identical settlement is accepted and keeps the recorded outcome" do
    approval_id = "order-44/approval"
    {:ok, engine} = Engine.start()
    client = Engine.client(engine)

    assert {:ok, first} = Client.resolve_external(client, approval_id, %{approved: true})
    assert {:ok, repeated} = Client.resolve_external(client, approval_id, %{approved: true})

    assert repeated.state == "resolved"
    assert Codec.decode(repeated.value) == %{"approved" => true}
    assert repeated.settledAt == first.settledAt
  end

  test "a conflicting settlement returns an error and cannot overwrite the first decision" do
    approval_id = "order-45/approval"
    {:ok, engine} = Engine.start()
    client = Engine.client(engine)

    assert {:ok, first} =
             Client.resolve_external(client, approval_id, %{approved: true})

    assert {:error, %ExternalWait.ConflictError{} = conflict} =
             Client.resolve_external(client, approval_id, %{approved: false})

    assert conflict.id == approval_id
    assert Codec.decode(conflict.existing.value) == %{"approved" => true}

    assert {:error, %ExternalWait.ConflictError{}} =
             Client.reject_external(client, approval_id, "too late")

    stored = Engine.get(engine, approval_id)
    assert stored.state == "resolved"
    assert Codec.decode(stored.value) == %{"approved" => true}
    assert stored.settledAt == first.settledAt
  end

  test "an unrelated resolved promise is never accepted as an external approval" do
    approval_id = "order-46/approval"
    {:ok, engine} = Engine.start([root("order-46", approval_id)])
    client = Engine.client(engine)

    assert {:ok, _} =
             Client.raw_request(client, "promise.create", %{
               "id" => approval_id,
               "timeoutAt" => @max_i64,
               "param" => %{},
               "tags" => %{"workflow:fn" => "ordinary"}
             })

    assert {:ok, _} =
             Client.raw_request(client, "promise.settle", %{
               "id" => approval_id,
               "state" => "resolved",
               "value" => Codec.encode("unrelated")
             })

    assert {:error, %ExternalWait.NotExternalError{}} =
             Client.resolve_external(client, approval_id, %{approved: true})

    assert Codec.decode(Engine.get(engine, approval_id).value) == "unrelated"

    {:ok, ctx} = Context.start_link("order-46", 1, [], client, "nats://workers.test")

    assert {:error, %ExternalWait.NotExternalError{}} =
             Context.external(ctx, approval_id)

    Agent.stop(ctx)

    assert :ok =
             run_worker(
               engine,
               approval_functions(RetryPolicy.never()),
               "order-46"
             )

    rejected = Engine.get(engine, "order-46")
    assert rejected.state == "rejected"
    assert Codec.decode(rejected.value) =~ "not an external wait"
  end

  test "replay resumes a recorded external wait without writing or suspending again" do
    approval_id = "order-47/approval"
    value = %{"approved" => true}

    {:ok, engine} =
      Engine.start([
        root("order-47", approval_id, "resolved", Codec.encode(value)),
        external_promise(approval_id, "resolved", value)
      ])

    assert {:ok, report} =
             Replay.replay(
               Engine.client(engine),
               approval_functions(),
               "order-47"
             )

    assert report.outcome == {:completed, value, true}

    assert Enum.any?(report.calls, fn call ->
             call.kind == :external and call.child_id == approval_id
           end)

    assert Engine.writes(engine) == []
  end

  test "replay labels an external wait external and a real timer sleep" do
    approval_id = "order-49/approval"
    timer_id = "order-49/0"
    value = %{"approved" => true}

    {:ok, engine} =
      Engine.start([
        root("order-49", approval_id, "resolved", Codec.encode(value)),
        external_promise(approval_id, "resolved", value),
        timer_promise(timer_id, "resolved", nil)
      ])

    functions = %{"approval_workflow" => &approval_then_sleep/2}

    assert {:ok, report} =
             Replay.replay(Engine.client(engine), functions, "order-49")

    assert Enum.map(report.calls, & &1.kind) == [:external, :sleep]
    assert Enum.map(report.calls, & &1.seq) == [0, 0]
    assert Enum.map(report.calls, & &1.child_id) == [approval_id, timer_id]
    assert report.outcome == {:completed, value, true}
    assert Engine.writes(engine) == []
  end

  test "a rejected external wait reaches the workflow as a typed error" do
    approval_id = "order-48/approval"
    {:ok, engine} = Engine.start()
    client = Engine.client(engine)

    assert {:ok, _} = Client.reject_external(client, approval_id, "denied")
    {:ok, ctx} = Context.start_link("order-48", 1, [], client, "nats://workers.test")

    assert {:error, %ExternalWait.RejectedError{state: "rejected", reason: "denied"}} =
             Context.external(ctx, approval_id)

    Agent.stop(ctx)
  end
end
