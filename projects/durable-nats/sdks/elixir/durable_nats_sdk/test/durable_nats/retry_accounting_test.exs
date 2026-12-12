defmodule DurableNats.RetryAccountingTest do
  use ExUnit.Case, async: true

  alias DurableNats.{
    Attempts,
    ChildRejectedError,
    Client,
    Context,
    ExternalWait,
    InterruptedError,
    RetryAccounting,
    RetryPolicy,
    RetryPolicyMismatchError,
    Wire,
    Worker
  }

  @capability RetryAccounting.capability()

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(_), do: GenServer.start_link(__MODULE__, nil)

    @impl true
    def init(nil), do: {:ok, nil}

    @impl true
    def handle_call({:subscribe, _subject, _group}, _from, state),
      do: {:reply, {:ok, make_ref()}, state}

    @impl true
    def handle_call({:unsubscribe, _subscription_id}, _from, state),
      do: {:reply, :ok, state}
  end

  test "retry policy identity is stable, bounded, and changes with the policy" do
    policy = RetryPolicy.constant(max_attempts: 3, delay_ms: 50)
    same = RetryPolicy.constant(max_attempts: 3, delay_ms: 50)
    changed = RetryPolicy.constant(max_attempts: 3, delay_ms: 51)

    assert RetryPolicy.policy_id(policy) == RetryPolicy.policy_id(same)
    refute RetryPolicy.policy_id(policy) == RetryPolicy.policy_id(changed)
    assert String.starts_with?(RetryPolicy.policy_id(policy), "retry-policy-v1:")
    assert byte_size(RetryPolicy.policy_id(policy)) == 80
  end

  test "retry decisions accept every engine failure class" do
    for class <- RetryAccounting.failure_classes() do
      assert {:ok, decision} =
               Wire.normalize_retry_decision(%{
                 "policyId" => "policy-a",
                 "failureClass" => class,
                 "retryAfter" => 0
               })

      assert decision["failureClass"] == class
    end
  end

  test "failure classes use the engine vocabulary produced by the SDK" do
    assert RetryAccounting.failure_class(%RuntimeError{message: "boom"}) == "business"

    assert RetryAccounting.failure_class(%InterruptedError{child_id: "wf/0"}) ==
             "unknown_provider_outcome"

    assert RetryAccounting.failure_class(%ChildRejectedError{
             child_id: "wf/0",
             state: "rejected_timedout",
             reason: nil
           }) == "timeout"

    assert RetryAccounting.failure_class(%ChildRejectedError{
             child_id: "wf/0",
             state: "rejected_canceled",
             reason: nil
           }) == "cancellation"

    assert RetryAccounting.failure_class(%ExternalWait.RejectedError{
             id: "approval",
             state: "rejected_timedout",
             reason: nil
           }) == "timeout"

    assert RetryAccounting.failure_class(%ExternalWait.RejectedError{
             id: "approval",
             state: "rejected_canceled",
             reason: nil
           }) == "cancellation"
  end

  test "retry policy mismatch is a typed error on NATS and Connect replies" do
    nats_reason =
      {409, "task.release",
       %{
         "code" => "retry_policy_mismatch",
         "expectedPolicyId" => "policy-a",
         "providedPolicyId" => "policy-b"
       }}

    error = RetryPolicyMismatchError.from_reason("wf", 2, nats_reason)

    assert %RetryPolicyMismatchError{} = error
    assert error.expected_policy_id == "policy-a"
    assert error.provided_policy_id == "policy-b"
    assert RetryPolicyMismatchError.code() == "retry_policy_mismatch"

    connect_reason =
      {409, "task.release", "task.release failed: retry_policy_mismatch: retry policy mismatch"}

    assert %RetryPolicyMismatchError{} =
             RetryPolicyMismatchError.from_reason("wf", 2, connect_reason)

    assert RetryPolicyMismatchError.from_reason("wf", 2, {409, "task.release", "conflict"}) ==
             nil
  end

  test "a durable application failure commits a retry decision on release" do
    test_pid = self()
    {:ok, seen} = Agent.start_link(fn -> [] end)
    policy = RetryPolicy.constant(max_attempts: 3, delay_ms: 25)

    function =
      {fn ctx, _args ->
         Agent.update(
           seen,
           &[{Context.retry_attempt(ctx), Context.retry_attempt_scope(ctx)} | &1]
         )

         raise "boom"
       end, retry: policy}

    state =
      direct_state(test_pid, %{"wf" => function}, policy,
        retry_scope: :run_wide,
        retry_attempt: 1,
        retry_policy_id: RetryPolicy.policy_id(policy)
      )

    Worker.run_function("wf", 1, promise(), [], state)

    assert_receive {:release, data}, 1_000
    assert data["id"] == "wf"
    assert data["version"] == 1

    assert data["retry"] == %{
             "policyId" => RetryPolicy.policy_id(policy),
             "failureClass" => "business",
             "retryAfter" => 25
           }

    assert Agent.get(seen, &Enum.reverse/1) == [{1, :run_wide}]
    assert Attempts.count(state.attempts, "wf") == 2
  end

  test "durable exhaustion rejects at the policy limit without a release" do
    test_pid = self()
    {:ok, seen} = Agent.start_link(fn -> [] end)
    policy = RetryPolicy.constant(max_attempts: 3, delay_ms: 25)

    function =
      {fn ctx, _args ->
         Agent.update(seen, &[Context.retry_attempt(ctx) | &1])
         raise "boom"
       end, retry: policy}

    state =
      direct_state(test_pid, %{"wf" => function}, policy,
        retry_scope: :run_wide,
        retry_attempt: 2,
        retry_policy_id: RetryPolicy.policy_id(policy)
      )

    Worker.run_function("wf", 1, promise(), [], state)

    assert_receive {:fulfill, data}, 1_000
    assert get_in(data, ["action", "data", "state"]) == "rejected"
    refute_receive {:release, _data}, 100
    assert Agent.get(seen, &Enum.reverse/1) == [2]
    assert Attempts.count(state.attempts, "wf") == 0
  end

  test "a worker reads the retained count and commits through the engine capability" do
    test_pid = self()
    {:ok, seen} = Agent.start_link(fn -> [] end)
    policy = RetryPolicy.constant(max_attempts: 3, delay_ms: 25)

    function =
      {fn ctx, _args ->
         Agent.update(
           seen,
           &[{Context.retry_attempt(ctx), Context.retry_attempt_scope(ctx)} | &1]
         )

         raise "boom"
       end, retry: policy}

    worker =
      start_worker(test_pid, %{"wf" => function},
        capability: true,
        task: %{
          attemptCount: 1,
          policyId: RetryPolicy.policy_id(policy),
          failureClass: "business",
          nextRetryAt: 1_000
        }
      )

    execute(worker, "wf", 1)

    assert_receive {:release, data}, 1_000
    assert data["retry"]["retryAfter"] == 25
    assert Agent.get(seen, &Enum.reverse/1) == [{1, :run_wide}]
    assert Worker.retry_accounting_mode(worker) == :run_wide
    assert Worker.retry_attempt(worker, "wf") == 2
  end

  test "without the capability the worker stays worker-local and sends no decision" do
    test_pid = self()
    {:ok, seen} = Agent.start_link(fn -> [] end)
    policy = RetryPolicy.constant(max_attempts: 3, delay_ms: 25)

    function =
      {fn ctx, _args ->
         Agent.update(
           seen,
           &[{Context.retry_attempt(ctx), Context.retry_attempt_scope(ctx)} | &1]
         )

         raise "boom"
       end, retry: policy}

    worker =
      start_worker(test_pid, %{"wf" => function},
        capability: false,
        task: %{
          attemptCount: 1,
          policyId: RetryPolicy.policy_id(policy),
          failureClass: "business",
          nextRetryAt: 1_000
        }
      )

    assert Worker.retry_accounting_mode(worker) == :worker_local

    execute(worker, "wf", 1)

    assert_receive {:release, data}, 1_000
    refute Map.has_key?(data, "retry")
    assert Agent.get(seen, &Enum.reverse/1) == [{0, :worker_local}]
    assert Worker.retry_accounting_mode(worker) == :worker_local
  end

  test "an acquired policy mismatch rejects the run before the handler" do
    test_pid = self()
    {:ok, calls} = Agent.start_link(fn -> 0 end)
    policy = RetryPolicy.constant(max_attempts: 3, delay_ms: 25)

    function =
      {fn _ctx, _args ->
         Agent.update(calls, &(&1 + 1))
         :ok
       end, retry: policy}

    worker =
      start_worker(test_pid, %{"wf" => function},
        capability: true,
        task: %{
          attemptCount: 1,
          policyId: "retained-policy",
          failureClass: "business",
          nextRetryAt: 1_000
        }
      )

    execute(worker, "wf", 1)

    assert_receive {:fulfill, data}, 1_000
    value = get_in(data, ["action", "data", "value"])
    assert value[:headers]["workflow:error"] == "retry_policy_mismatch"
    assert value[:headers]["error"] =~ "retained-policy"
    assert Agent.get(calls, & &1) == 0
    refute_receive {:release, _data}, 100
  end

  test "a release policy mismatch rejects the run with the typed error value" do
    test_pid = self()
    policy = RetryPolicy.constant(max_attempts: 3, delay_ms: 25)
    provided = RetryPolicy.policy_id(policy)

    function = {fn _ctx, _args -> raise "boom" end, retry: policy}

    release_error =
      {409, "task.release",
       %{
         "code" => "retry_policy_mismatch",
         "expectedPolicyId" => "retained-policy",
         "providedPolicyId" => provided
       }}

    worker =
      start_worker(test_pid, %{"wf" => function},
        capability: true,
        release_error: release_error
      )

    execute(worker, "wf", 1)

    assert_receive {:release, _data}, 1_000
    assert_receive {:fulfill, data}, 1_000
    value = get_in(data, ["action", "data", "value"])
    assert value[:headers]["workflow:error"] == "retry_policy_mismatch"
    assert value[:headers]["error"] =~ "retained-policy"
    assert value[:headers]["error"] =~ provided
  end

  defp direct_state(test_pid, functions, policy, opts) do
    transport = transport(test_pid, opts)

    %{
      client: %Client{group: "g", origin: "g", transport: transport},
      functions: functions,
      worker_address: "nats://workers.g",
      attempts: Attempts.new(),
      retry_scope: Keyword.fetch!(opts, :retry_scope),
      retry_attempt: Keyword.fetch!(opts, :retry_attempt),
      retry_policy_id: Keyword.fetch!(opts, :retry_policy_id) || RetryPolicy.policy_id(policy)
    }
  end

  defp start_worker(test_pid, functions, opts) do
    {:ok, nats} = FakeNats.start_link(nil)
    capability = Keyword.get(opts, :capability, false)

    client = %Client{
      group: "g",
      origin: "g",
      http_url: "http://unused",
      lazy_nats: nats,
      transport: transport(test_pid, opts),
      capabilities: %{@capability => capability}
    }

    {:ok, worker} = Worker.start_link(client, functions, group: "g", pid: "worker-test")

    on_exit(fn ->
      if Process.alive?(worker) do
        try do
          Worker.stop(worker, 500)
        catch
          :exit, _ -> :ok
        end
      end
    end)

    worker
  end

  defp transport(test_pid, opts) do
    capability = Keyword.get(opts, :capability, false)
    acquired_fields = Keyword.get(opts, :task, %{})
    release_error = Keyword.get(opts, :release_error)

    fn
      "engine.info", _data ->
        capabilities = if capability, do: [@capability], else: []
        send(test_pid, {:engine_info, capabilities})

        {:ok,
         %{
           data: %{
             "protocolVersion" => "2026-04-01",
             "engineVersion" => "test",
             "instanceId" => "engine-test",
             "scope" => "responding_instance",
             "capabilities" => capabilities
           }
         }}

      "task.acquire", %{"id" => id, "version" => version} ->
        task =
          Map.merge(
            %{id: id, state: "acquired", version: version + 1, resumes: [], attempt: 1},
            acquired_fields
          )

        {:ok,
         %{
           data: %{
             task: task,
             promise: %{
               id: id,
               state: "pending",
               param: %{},
               value: %{},
               tags: %{"workflow:fn" => "wf"},
               timeoutAt: 9_223_372_036_854_775_807,
               createdAt: 0
             },
             preload: []
           }
         }}

      "promise.get", %{"id" => id} ->
        {:error, {404, "promise.get", "#{id} not found"}}

      "task.release", data ->
        send(test_pid, {:release, data})
        if release_error, do: {:error, release_error}, else: {:ok, %{data: %{}}}

      "task.fulfill", data ->
        send(test_pid, {:fulfill, data})
        {:ok, %{data: %{}}}

      "task.fence", _data ->
        {:error, {404, "task.fence", "not found"}}

      kind, data ->
        send(test_pid, {:request, kind, data})
        {:ok, %{data: %{}}}
    end
  end

  defp execute(worker, id, version) do
    body = Jason.encode!(%{kind: "execute", data: %{task: %{id: id, version: version}}})
    send(worker, {:msg, %{body: body}})
  end

  defp promise do
    %{id: "wf", tags: %{"workflow:fn" => "wf"}, param: %{}}
  end
end
