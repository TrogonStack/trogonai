defmodule DurableNats.RetryAccountingE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.{Client, Context, RetryPolicy, Worker}

  test "a replacement worker continues the retained count and exhausts the policy",
       %{nats_url: nats_url, http_url: http_url} do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "e2e-retry-replacement-#{suffix}"
    task_id = "retry-replacement-#{suffix}"
    policy = RetryPolicy.constant(max_attempts: 3, delay_ms: 2_000)

    {:ok, first_seen} = Agent.start_link(fn -> [] end)
    {:ok, second_seen} = Agent.start_link(fn -> [] end)
    {:ok, client} = Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    first_function =
      {fn ctx, _args ->
         Agent.update(first_seen, &[Context.retry_attempt(ctx) | &1])
         raise "application failure"
       end, retry: policy}

    {:ok, first_worker} =
      Worker.start_link(
        client,
        %{"flaky" => first_function},
        group: group,
        pid: "retry-worker-one-#{suffix}",
        ttl: 1_000
      )

    Process.unlink(first_worker)

    {:ok, _promise} = Client.start_workflow(client, task_id, "flaky")

    assert wait_until(fn ->
             task = fetch_task(client, task_id)
             task && task[:attemptCount] == 1
           end),
           "first worker did not charge the retry"

    second_function =
      {fn ctx, _args ->
         Agent.update(second_seen, &[Context.retry_attempt(ctx) | &1])
         raise "application failure"
       end, retry: policy}

    {:ok, second_worker} =
      Worker.start_link(
        client,
        %{"flaky" => second_function},
        group: group,
        pid: "retry-worker-two-#{suffix}",
        ttl: 1_000
      )

    Process.unlink(second_worker)

    on_exit(fn ->
      if Process.alive?(first_worker), do: Process.exit(first_worker, :kill)
      if Process.alive?(second_worker), do: Process.exit(second_worker, :kill)
    end)

    Process.exit(first_worker, :kill)

    assert wait_until(
             fn ->
               case Client.get_workflow(client, task_id) do
                 {:ok, %{state: "rejected"}} -> true
                 _ -> false
               end
             end,
             30_000
           ),
           "replacement worker did not exhaust the policy"

    assert Enum.reverse(Agent.get(first_seen, & &1)) == [0]
    assert Enum.reverse(Agent.get(second_seen, & &1)) == [1, 2]

    task = fetch_task(client, task_id)
    assert task[:attemptCount] == 2
    assert task[:policyId] == RetryPolicy.policy_id(policy)
    assert task[:failureClass] == "business"
    assert is_integer(task[:nextRetryAt])
  end

  test "lease loss does not consume the retry budget",
       %{nats_url: nats_url, http_url: http_url} do
    test_pid = self()
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "e2e-retry-lease-#{suffix}"
    task_id = "retry-lease-#{suffix}"
    policy = RetryPolicy.constant(max_attempts: 2, delay_ms: 0)

    {:ok, seen} = Agent.start_link(fn -> [] end)
    {:ok, client} = Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    blocked =
      {fn _ctx, _args ->
         send(test_pid, {:lease_handler_started, self()})

         receive do
           :unreachable -> :ok
         end
       end, retry: policy}

    {:ok, first_worker} =
      Worker.start_link(
        client,
        %{"slow" => blocked},
        group: group,
        pid: "lease-worker-one-#{suffix}",
        ttl: 1_000
      )

    Process.unlink(first_worker)

    {:ok, promise} = Client.start_workflow(client, task_id, "slow")
    assert_receive {:lease_handler_started, handler}, 10_000
    handler_monitor = Process.monitor(handler)
    assert fetch_task(client, task_id).state == "acquired"

    replacement =
      {fn ctx, _args ->
         Agent.update(seen, &[Context.retry_attempt(ctx) | &1])
         "done"
       end, retry: policy}

    {:ok, second_worker} =
      Worker.start_link(
        client,
        %{"slow" => replacement},
        group: group,
        pid: "lease-worker-two-#{suffix}",
        ttl: 1_000
      )

    Process.unlink(second_worker)

    on_exit(fn ->
      if Process.alive?(first_worker), do: Process.exit(first_worker, :kill)
      if Process.alive?(second_worker), do: Process.exit(second_worker, :kill)
    end)

    Process.exit(first_worker, :kill)
    assert_receive {:DOWN, ^handler_monitor, :process, ^handler, _reason}, 5_000

    handle = DurableNats.Handle.new(promise.id, client)
    assert {:ok, settled} = DurableNats.Handle.result(handle, 30_000)
    assert settled.state == "resolved"
    assert DurableNats.Codec.decode(settled.value) == "done"
    assert Enum.reverse(Agent.get(seen, & &1)) == [0]

    task = fetch_task(client, task_id)
    refute Map.has_key?(task, :attemptCount)
    refute Map.has_key?(task, :policyId)
    refute Map.has_key?(task, :failureClass)
    refute Map.has_key?(task, :nextRetryAt)
    assert Worker.retry_accounting_mode(second_worker) == :run_wide
    assert Worker.retry_attempt(second_worker, task_id) == 0
  end

  defp fetch_task(client, task_id) do
    case Client.raw_request(client, "task.get", %{"id" => task_id}) do
      {:ok, %{data: %{task: task}}} -> task
      _ -> nil
    end
  end

  defp wait_until(fun, timeout_ms \\ 10_000) when is_function(fun, 0) do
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
        Process.sleep(25)
        do_wait_until(fun, deadline)
    end
  end
end
