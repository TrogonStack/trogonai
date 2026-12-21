defmodule DurableNats.FunctionVersionE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.{Client, Codec, Context, NatsTransport, Worker}

  setup %{nats_url: nats_url, http_url: http_url} do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "fn-version-e2e-#{suffix}"

    {:ok, client} = Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    %{client: client, group: group, suffix: suffix}
  end

  test "a v1 run resumes once on v1 in a mixed fleet over the NATS request transport", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    run_mixed_fleet(client, group, suffix, fn client, id, approval_id ->
      data = %{
        "id" => id,
        "timeoutAt" => System.system_time(:millisecond) + 120_000,
        "param" => Codec.encode([approval_id]),
        "tags" => %{
          "workflow:fn" => "work",
          "workflow:fn-version" => "v1",
          "workflow:target" => Client.worker_address(group)
        }
      }

      assert {:ok, response} = NatsTransport.request(client, "promise.create", data, 5_000)
      assert response.head.status == 200
      :ok
    end)
  end

  test "a v1 run resumes once on v1 in a mixed fleet over the Connect transport", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    run_mixed_fleet(client, group, suffix, fn client, id, approval_id ->
      {:ok, _promise} =
        Client.start_workflow(client, id, "work",
          version: "v1",
          param: Codec.encode([approval_id])
        )

      :ok
    end)
  end

  test "a v2-only child parks, wakes on announce, and completes", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    parent = self()
    root_id = "parked-child-#{suffix}"

    parent_fun = fn ctx, _args ->
      {:ok, value} = Context.run(ctx, "child", [], version: "v2")
      value
    end

    child_v1 = fn _ctx, _args ->
      send(parent, {:child_ran, :v1})
      :v1
    end

    child_v2 = fn _ctx, _args ->
      send(parent, {:child_ran, :v2})
      :v2
    end

    start_worker(
      client,
      %{
        "parent" => {parent_fun, version: "v1"},
        "child" => {child_v1, version: "v1"}
      },
      group,
      "v1-only-#{suffix}"
    )

    {:ok, _promise} =
      Client.start_workflow(client, root_id, "parent", version: "v1")

    child_id = "#{root_id}/0"

    assert wait_until(fn ->
             case task(client, child_id) do
               %{parked: %{reason: "version_unavailable"}} -> true
               _ -> false
             end
           end)

    parked = task(client, child_id)
    assert parked.state == "pending"
    assert parked.version == 0
    assert parked.parked.function == "child"
    assert parked.parked.version == "v2"
    assert parked.parked.subject == "nats://#{Client.worker_subject(group, "v2")}"
    assert parked.parked.dispatchCount >= 1

    started = System.monotonic_time(:millisecond)

    start_worker(
      client,
      %{"child" => {child_v2, version: "v2"}},
      group,
      "v2-only-#{suffix}"
    )

    assert wait_until(fn -> promise_state(client, root_id) == "resolved" end, 20_000)
    elapsed = System.monotonic_time(:millisecond) - started

    assert elapsed < 15_000,
           "announce did not wake the child before the 30 second backstop"

    assert_receive {:child_ran, :v2}, 1_000
    refute_received {:child_ran, :v1}
  end

  test "a v2-only worker does not consume a v1 task", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    parent = self()
    id = "incompatible-#{suffix}"

    v2_fun = fn _ctx, _args ->
      send(parent, {:ran, :v2})
      :v2
    end

    v1_fun = fn _ctx, _args ->
      send(parent, {:ran, :v1})
      :v1
    end

    start_worker(client, %{"work" => {v2_fun, version: "v2"}}, group, "v2-#{suffix}")

    {:ok, _promise} =
      Client.start_workflow(client, id, "work", version: "v1", param: Codec.encode([]))

    assert wait_until(fn ->
             case task(client, id) do
               %{parked: %{reason: "version_unavailable"}} -> true
               _ -> false
             end
           end)

    offered = task(client, id)
    assert offered.state == "pending"
    assert offered.version == 0
    refute_received {:ran, :v2}

    start_worker(client, %{"work" => {v1_fun, version: "v1"}}, group, "v1-#{suffix}")

    assert wait_until(fn -> promise_state(client, id) == "resolved" end, 20_000)
    assert_receive {:ran, :v1}, 1_000
    refute_received {:ran, :v2}
  end

  test "legacy and versioned registrations share a group without taking each other's runs", %{
    client: client,
    group: group,
    suffix: suffix
  } do
    parent = self()

    legacy_fun = fn _ctx, [id] ->
      send(parent, {:ran, :legacy, id})
      :legacy
    end

    versioned_fun = fn _ctx, [id] ->
      send(parent, {:ran, :v1, id})
      :v1
    end

    start_worker(client, %{"work" => legacy_fun}, group, "legacy-#{suffix}")

    start_worker(
      client,
      %{"work" => {versioned_fun, version: "v1"}},
      group,
      "versioned-#{suffix}"
    )

    legacy_id = "legacy-run-#{suffix}"

    {:ok, _promise} =
      Client.start_workflow(client, legacy_id, "work", param: Codec.encode([legacy_id]))

    assert wait_until(fn -> promise_state(client, legacy_id) == "resolved" end, 20_000)
    assert_receive {:ran, :legacy, ^legacy_id}, 1_000
    refute_received {:ran, :v1, ^legacy_id}

    versioned_id = "versioned-run-#{suffix}"

    {:ok, _promise} =
      Client.start_workflow(client, versioned_id, "work",
        version: "v1",
        param: Codec.encode([versioned_id])
      )

    assert wait_until(fn -> promise_state(client, versioned_id) == "resolved" end, 20_000)
    assert_receive {:ran, :v1, ^versioned_id}, 1_000
    refute_received {:ran, :legacy, ^versioned_id}
  end

  test "a version-only worker never subscribes to legacy and leaves an untagged run unexecuted",
       %{
         client: client,
         group: group,
         suffix: suffix
       } do
    parent = self()
    id = "version-only-#{suffix}"

    versioned_fun = fn _ctx, _args ->
      send(parent, :versioned_ran)
      :v1
    end

    start_worker(
      client,
      %{"work" => {versioned_fun, version: "v1"}},
      group,
      "version-only-#{suffix}"
    )

    {:ok, _promise} = Client.start_workflow(client, id, "work", param: Codec.encode([]))

    refute_receive :versioned_ran, 2_000
    assert %{state: "pending", version: 0} = task(client, id)

    legacy_fun = fn _ctx, _args ->
      send(parent, :legacy_ran)
      :legacy
    end

    start_worker(client, %{"work" => legacy_fun}, group, "legacy-#{suffix}")

    assert wait_until(fn -> promise_state(client, id) == "resolved" end, 20_000)
    assert_receive :legacy_ran, 1_000
    refute_received :versioned_ran
  end

  defp run_mixed_fleet(client, group, suffix, start_run) do
    parent = self()
    id = "resume-#{suffix}"
    approval_id = "#{id}/approval"

    v1_fun = fn ctx, [approval] ->
      {:ok, value} = Context.external(ctx, approval)
      send(parent, {:resumed, :v1, id})
      value
    end

    v2_fun = fn _ctx, _args ->
      send(parent, {:resumed, :v2, id})
      :v2
    end

    first = start_worker(client, %{"work" => {v1_fun, version: "v1"}}, group, "first-#{suffix}")
    :ok = start_run.(client, id, approval_id)

    assert wait_until(fn -> task_state(client, id) == "suspended" end, 15_000)
    :ok = Worker.stop(first, 5_000)

    start_worker(client, %{"work" => {v1_fun, version: "v1"}}, group, "v1-#{suffix}")
    start_worker(client, %{"work" => {v2_fun, version: "v2"}}, group, "v2-#{suffix}")

    assert {:ok, _approval} =
             Client.resolve_external(client, approval_id, %{"approved" => true})

    assert wait_until(fn -> promise_state(client, id) == "resolved" end, 20_000)
    assert_receive {:resumed, :v1, ^id}, 1_000
    refute_receive {:resumed, :v1, ^id}, 1_000
    refute_received {:resumed, :v2, ^id}
  end

  defp start_worker(client, functions, group, pid) do
    {:ok, worker} = Worker.start_link(client, functions, group: group, pid: pid)
    on_exit(fn -> stop_worker(worker) end)
    worker
  end

  defp stop_worker(worker) do
    if Process.alive?(worker) do
      try do
        Worker.stop(worker, 5_000)
      catch
        :exit, _ -> :ok
      end
    end

    :ok
  end

  defp task(client, id) do
    case Client.raw_request(client, "task.get", %{"id" => id}) do
      {:ok, response} -> response.data[:task]
      {:error, _reason} -> nil
    end
  end

  defp task_state(client, id) do
    case task(client, id) do
      %{state: state} -> state
      _ -> nil
    end
  end

  defp promise_state(client, id) do
    case Client.get_promise(client, id) do
      {:ok, promise} -> promise.state
      {:error, _reason} -> nil
    end
  end

  defp wait_until(fun, timeout_ms \\ 15_000) do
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
        Process.sleep(50)
        do_wait_until(fun, deadline)
    end
  end
end
