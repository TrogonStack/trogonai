defmodule DurableNats.CancellationTaggingTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Client, Context, Race}

  defp start_transport do
    {:ok, store} = Agent.start_link(fn -> %{} end)
    parent = self()

    transport =
      fn kind, data ->
        send(parent, {:engine_request, kind, data})

        case kind do
          "promise.create" ->
            created = promise(data)
            Agent.update(store, &Map.put(&1, data["id"], created))
            {:ok, %{data: %{promise: created}}}

          "task.fence" ->
            action = data["action"]
            action_data = action["data"]

            promise =
              case action["kind"] do
                "promise.create" ->
                  promise = promise(action_data)
                  Agent.update(store, &Map.put(&1, action_data["id"], promise))
                  promise

                "promise.settle" ->
                  existing = Agent.get(store, &Map.get(&1, action_data["id"]))

                  settled =
                    Map.merge(existing || %{}, %{
                      id: action_data["id"],
                      state: action_data["state"],
                      value: action_data["value"]
                    })

                  Agent.update(store, &Map.put(&1, action_data["id"], settled))
                  settled
              end

            {:ok, %{data: %{action: %{head: %{status: 200}, data: %{promise: promise}}}}}

          "promise.get" ->
            case Agent.get(store, &Map.get(&1, data["id"])) do
              nil -> {:error, {404, "promise.get", %{"code" => "not_found"}}}
              promise -> {:ok, %{data: %{promise: promise}}}
            end

          _ ->
            {:ok, %{data: %{}}}
        end
      end

    {store, transport}
  end

  defp promise(data) do
    %{
      id: data["id"],
      state: "pending",
      param: data["param"] || %{},
      value: %{},
      tags: data["tags"] || %{},
      timeoutAt: data["timeoutAt"] || 0,
      createdAt: 0
    }
  end

  defp start_context(transport) do
    {:ok, ctx} =
      Context.start_link(
        "run",
        1,
        [],
        %Client{origin: "test", transport: transport, request_timeout_ms: 100},
        "nats://workers.test",
        capabilities: MapSet.new([Race.settlement_capability()])
      )

    ctx
  end

  defp requests do
    receive do
      {:engine_request, kind, data} -> [{kind, data} | requests()]
    after
      20 -> []
    end
  end

  defp creates(requests) do
    for {"task.fence", %{"action" => %{"kind" => "promise.create", "data" => data}}} <-
          requests,
        do: data
  end

  test "normal child paths carry the parent run tag" do
    {_store, transport} = start_transport()
    ctx = start_context(transport)

    assert_raise DurableNats.SuspendError, fn -> Context.run(ctx, "child", []) end
    run_creates = creates(requests())
    assert [%{"id" => "run/0", "tags" => run_tags}] = run_creates
    assert run_tags["workflow:parent"] == "run"

    assert_raise DurableNats.SuspendError, fn -> Context.sleep(ctx, 10) end
    assert [%{"id" => "run/1", "tags" => sleep_tags}] = creates(requests())
    assert sleep_tags["workflow:parent"] == "run"

    assert is_integer(Context.now(ctx))
    assert [%{"id" => "run/2", "tags" => now_tags}] = creates(requests())
    assert now_tags["workflow:parent"] == "run"

    assert is_float(Context.random(ctx))
    assert [%{"id" => "run/3", "tags" => random_tags}] = creates(requests())
    assert random_tags["workflow:parent"] == "run"

    assert is_binary(Context.uuid(ctx))
    assert [%{"id" => "run/4", "tags" => uuid_tags}] = creates(requests())
    assert uuid_tags["workflow:parent"] == "run"

    assert Context.version(ctx, "change", 1) == 1
    assert [%{"id" => "run/version/change", "tags" => version_tags}] = creates(requests())
    refute Map.has_key?(version_tags, "workflow:parent")
  end

  test "race child and timer paths carry the parent run tag" do
    {_store, transport} = start_transport()
    ctx = start_context(transport)

    assert_raise DurableNats.SuspendError, fn ->
      Context.race(ctx, [{:run, "child", []}, {:sleep, 10}])
    end

    creates = creates(requests())
    assert length(creates) == 3

    for data <- creates do
      assert data["tags"]["workflow:parent"] == "run"
    end

    assert Enum.any?(creates, &(&1["tags"]["workflow:fn"] == Race.choice_name()))
    assert Enum.any?(creates, &(&1["tags"]["workflow:fn"] == "child"))
    assert Enum.any?(creates, &(&1["tags"]["workflow:timer"] == "true"))
  end

  test "external waits and in-flight markers do not gain a parent tag" do
    {_store, transport} = start_transport()
    ctx = start_context(transport)

    assert_raise DurableNats.SuspendError, fn -> Context.external(ctx, "approval") end
    assert [%{"id" => "approval", "tags" => external_tags}] = creates(requests())
    assert external_tags == %{"workflow:external" => "true"}
    refute Map.has_key?(external_tags, "workflow:parent")

    client = %Client{origin: "test", transport: transport, request_timeout_ms: 100}

    assert {:ok, _promise} =
             Client.create_promise(client, "run/inflight/0",
               tags: %{"workflow:marker" => "inflight"}
             )

    assert_receive {:engine_request, "promise.create", marker}
    assert marker["tags"] == %{"workflow:marker" => "inflight"}
    refute Map.has_key?(marker["tags"], "workflow:parent")
  end
end
