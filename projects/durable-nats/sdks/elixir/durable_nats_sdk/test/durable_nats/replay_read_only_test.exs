defmodule DurableNats.ReplayReadOnlyTest do
  use ExUnit.Case, async: true

  alias DurableNats.{
    Client,
    Codec,
    Context,
    Local,
    Replay,
    Replay.ReadOnly,
    Replay.WriteAttemptError
  }

  setup do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    %{local: local, client: Local.client(local)}
  end

  test "the wrapper admits reads and rejects writes before the provider", %{
    local: local
  } do
    parent = self()

    provider = fn kind, data ->
      send(parent, {:provider, kind})
      Local.request(local, kind, data)
    end

    wrapped =
      ReadOnly.wrap(provider,
        spy: fn kind, _data -> send(parent, {:spy, kind}) end
      )

    assert {:error, {404, "promise.get", "not found"}} =
             wrapped.("promise.get", %{"id" => "missing"})

    assert_receive {:spy, "promise.get"}
    assert_receive {:provider, "promise.get"}

    assert {:error, %WriteAttemptError{operation: "promise.create"}} =
             wrapped.("promise.create", %{"id" => "forbidden"})

    assert_receive {:spy, "promise.create"}
    refute_receive {:provider, "promise.create"}

    assert {:error, {404, "promise.get", "not found"}} =
             Local.request(local, "promise.get", %{"id" => "forbidden"})
  end

  test "replay spies every provider call and uses only reads", %{local: local, client: client} do
    parent = self()
    counter = :counters.new(1, [])

    functions = %{
      "step" => fn _ctx, [value] ->
        :counters.add(counter, 1, 1)
        value * 2
      end,
      "wf" => fn ctx, [value] ->
        {:ok, doubled} = Context.run(ctx, "step", [value])
        doubled
      end
    }

    {:ok, root} =
      Client.start_workflow(client, "replay-spy", "wf", param: Codec.encode([21]))

    assert {:ok, :idle} = Local.run_until_idle(local, functions)
    assert :counters.get(counter, 1) == 1

    before = length(Local.operation_log(local))

    spy = fn kind, _data -> send(parent, {:spy, kind}) end
    assert {:ok, report} = Replay.replay(client, functions, root.id, spy: spy)
    assert report.outcome == {:completed, 42, true}
    assert :counters.get(counter, 1) == 1

    provider_kinds =
      Local.operation_log(local)
      |> Enum.drop(before)
      |> Enum.map(& &1.kind)

    spied = collect_spy_calls([])

    assert spied == provider_kinds
    assert spied != []
    assert Enum.all?(spied, &ReadOnly.read_operation?/1)
  end

  test "a write through the replay client fails", %{client: client} do
    {:ok, _root} = Client.start_workflow(client, "write-root", "wf")

    workflow = fn ctx, _args ->
      replay_client = Agent.get(ctx, & &1.client)

      Client.raw_request(replay_client, "promise.create", %{
        "id" => "forbidden",
        "timeoutAt" => 10_000,
        "param" => %{},
        "tags" => %{}
      })
    end

    assert {:ok, report} = Replay.replay(client, %{"wf" => workflow}, "write-root")

    assert {:completed, {:error, %WriteAttemptError{operation: "promise.create"}}, nil} =
             report.outcome

    assert {:error, {404, "promise.get", "not found"}} =
             Client.get_promise(client, "forbidden")
  end

  test "a captured client keeps the caller's ambient authority", %{client: client} do
    {:ok, _root} = Client.start_workflow(client, "ambient-root", "wf")

    workflow = fn _ctx, _args ->
      assert {:ok, _promise} =
               Client.create_promise(client, "ambient-write",
                 tags: %{"workflow:external" => "true"},
                 timeout_ms: :infinity
               )

      :wrote_outside_the_wrapper
    end

    assert {:ok, report} = Replay.replay(client, %{"wf" => workflow}, "ambient-root")
    assert report.outcome == {:completed, :wrote_outside_the_wrapper, nil}
    assert {:ok, promise} = Client.get_promise(client, "ambient-write")
    assert promise.state == "pending"
  end

  defp collect_spy_calls(acc) do
    receive do
      {:spy, kind} -> collect_spy_calls([kind | acc])
    after
      0 -> Enum.reverse(acc)
    end
  end
end
