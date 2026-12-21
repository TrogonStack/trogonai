defmodule DurableNats.RetryTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Attempts, Client, Context, RequestError, RetryPolicy, Worker}

  describe "RetryPolicy" do
    test "the default allows three attempts with exponential back-off" do
      policy = RetryPolicy.default()

      assert RetryPolicy.next_delay_ms(policy, 0) == 0
      assert RetryPolicy.next_delay_ms(policy, 1) == 1_000
      assert RetryPolicy.next_delay_ms(policy, 2) == 2_000
      assert RetryPolicy.next_delay_ms(policy, 3) == nil
    end

    test "exponential delays are capped at max_delay_ms" do
      policy = RetryPolicy.exponential(base_delay_ms: 100, max_delay_ms: 350, multiplier: 2)

      assert Enum.map(1..5, &RetryPolicy.next_delay_ms(policy, &1)) == [100, 200, 350, 350, 350]
      assert RetryPolicy.next_delay_ms(policy, 10_000) == 350
    end

    test "jitter stays within max_delay_ms" do
      policy = RetryPolicy.exponential(base_delay_ms: 100, max_delay_ms: 150, jitter: true)

      for attempt <- 1..20 do
        delay = RetryPolicy.next_delay_ms(policy, attempt)
        assert delay >= 100 and delay <= 150
      end
    end

    test "constant waits the same delay until attempts run out" do
      policy = RetryPolicy.constant(max_attempts: 3, delay_ms: 50)

      assert Enum.map(0..3, &RetryPolicy.next_delay_ms(policy, &1)) == [0, 50, 50, nil]
    end

    test "never gives up after the first failure" do
      assert RetryPolicy.next_delay_ms(RetryPolicy.never(), 0) == 0
      assert RetryPolicy.next_delay_ms(RetryPolicy.never(), 1) == nil
    end

    test "max_attempts is bounded by the largest safe integer" do
      max_safe = 9_007_199_254_740_991

      assert RetryPolicy.constant(max_attempts: max_safe).max_attempts == max_safe

      assert_raise FunctionClauseError, fn ->
        RetryPolicy.constant(max_attempts: max_safe + 1)
      end

      assert_raise FunctionClauseError, fn -> RetryPolicy.constant(max_attempts: 0) end
      assert_raise FunctionClauseError, fn -> RetryPolicy.constant(max_attempts: -1) end

      assert %{"maxAttempts" => ^max_safe} =
               RetryPolicy.constant(max_attempts: max_safe)
               |> RetryPolicy.to_json()
               |> Jason.decode!()

      assert RetryPolicy.from_json(
               RetryPolicy.to_json(RetryPolicy.constant(max_attempts: max_safe))
             ).max_attempts ==
               max_safe
    end
  end

  describe "a function that raises" do
    test "is released for retry until attempts run out, then rejected" do
      run = runner(%{"wf" => {fn _, _ -> raise "boom" end, retry: fast(3)}})

      assert run.() == ["task.release"]
      assert run.() == ["task.release"]
      assert run.() == ["task.fulfill"]
      assert_received {:fulfill, "rejected"}
    end

    test "waits the back-off delay before releasing" do
      retry = RetryPolicy.constant(max_attempts: 2, delay_ms: 100)
      run = runner(%{"wf" => {fn _, _ -> raise "boom" end, retry: retry}})

      {elapsed_us, kinds} = :timer.tc(run)

      assert kinds == ["task.release"]
      assert elapsed_us >= 100_000
    end

    test "uses the default policy when none is registered" do
      run = runner(%{"wf" => fn _, _ -> raise "boom" end})

      {elapsed_us, kinds} = :timer.tc(run)

      assert kinds == ["task.release"]
      assert elapsed_us >= 1_000_000
    end

    test "a success clears the failed attempts" do
      {:ok, failing} = Agent.start_link(fn -> true end)

      flaky = fn _, _ ->
        if Agent.get(failing, & &1), do: raise("boom"), else: :ok
      end

      attempts = Attempts.new()
      fail = runner(%{"wf" => {flaky, retry: fast(2)}}, attempts: attempts)

      assert fail.() == ["task.release"]

      Agent.update(failing, fn _ -> false end)
      assert fail.() == ["task.fulfill"]
      assert_received {:fulfill, "resolved"}

      Agent.update(failing, fn _ -> true end)
      assert fail.() == ["task.release"]
    end

    test "infrastructure releases and suspends do not spend attempts" do
      attempts = Attempts.new()
      registry = fn fun -> %{"wf" => {fun, retry: fast(2)}} end

      infra = runner(registry.(&run_child/2), attempts: attempts, fence: {:error, :econnrefused})
      assert infra.() == ["task.fence", "task.release"]
      assert infra.() == ["task.fence", "task.release"]

      suspended = runner(registry.(&run_child/2), attempts: attempts)
      assert suspended.() == ["task.fence", "task.suspend"]

      raising = runner(registry.(fn _, _ -> raise "boom" end), attempts: attempts)
      assert raising.() == ["task.release"]
      assert raising.() == ["task.fulfill"]
    end
  end

  describe "a client error on the fenced child creation" do
    test "raises RequestError instead of suspending on a child that does not exist" do
      client = %Client{transport: fn _, _ -> {:error, {400, "task.fence", "bad request"}} end}
      {:ok, ctx} = Context.start_link("wf", 1, [], client, "nats://w")

      error = assert_raise RequestError, fn -> Context.run(ctx, "a", []) end
      assert error.child_id == "wf/0"
      assert Context.aborted(ctx) == nil
    end

    test "fails the attempt instead of suspending the task" do
      run =
        runner(%{"wf" => {&run_child/2, retry: RetryPolicy.never()}},
          fence: {:error, {400, "task.fence", "bad request"}}
        )

      assert run.() == ["task.fence", "task.fulfill"]
      assert_received {:fulfill, "rejected"}
    end

    test "fails a timer the same way" do
      run =
        runner(%{"wf" => {fn ctx, _ -> Context.sleep(ctx, 10) end, retry: fast(2)}},
          fence: {:error, {404, "task.fence", "not found"}}
        )

      assert run.() == ["task.fence", "task.release"]
    end
  end

  describe "a failed task.suspend" do
    test "a client error fails the attempt through the retry policy" do
      run =
        runner(%{"wf" => {&run_child/2, retry: fast(2)}},
          suspend: {:error, {422, "task.suspend", "awaited promise not found"}}
        )

      assert run.() == ["task.fence", "task.suspend", "task.release"]
      assert run.() == ["task.fence", "task.suspend", "task.fulfill"]
      assert_received {:fulfill, "rejected"}
    end

    test "an infrastructure error releases the task without spending an attempt" do
      attempts = Attempts.new()

      run =
        runner(%{"wf" => {&run_child/2, retry: RetryPolicy.never()}},
          attempts: attempts,
          suspend: {:error, {503, "task.suspend", "unavailable"}}
        )

      assert run.() == ["task.fence", "task.suspend", "task.release"]

      timeout =
        runner(%{"wf" => {&run_child/2, retry: RetryPolicy.never()}},
          attempts: attempts,
          suspend: {:error, :timeout}
        )

      assert timeout.() == ["task.fence", "task.suspend", "task.release"]
    end
  end

  describe "a lost lease" do
    @conflict {:error, {409, "task.fence", "conflict"}}

    test "abandons a child creation without releasing, settling, or spending an attempt" do
      attempts = Attempts.new()

      lost =
        runner(%{"wf" => {&run_child/2, retry: RetryPolicy.never()}},
          attempts: attempts,
          fence: @conflict
        )

      assert lost.() == ["task.fence"]
      assert lost.() == ["task.fence"]

      raising =
        runner(%{"wf" => {fn _, _ -> raise "boom" end, retry: fast(2)}}, attempts: attempts)

      assert raising.() == ["task.release"]
    end

    test "abandons a recorded value write" do
      run = runner(%{"wf" => {&now/2, retry: RetryPolicy.never()}}, fence: @conflict)

      assert run.() == ["task.fence"]
    end

    test "abandons a version marker write" do
      run = runner(%{"wf" => {&version/2, retry: RetryPolicy.never()}}, fence: @conflict)

      assert run.() == ["task.fence"]
    end

    test "abandons a refused task.suspend" do
      run =
        runner(%{"wf" => {&run_child/2, retry: RetryPolicy.never()}},
          suspend: {:error, {409, "task.suspend", "conflict"}}
        )

      assert run.() == ["task.fence", "task.suspend"]
    end

    test "is kept on the context when the function swallows it" do
      swallow = fn ctx, _ ->
        try do
          Context.run(ctx, "child", [])
        rescue
          DurableNats.LeaseLostError -> :early
        end
      end

      run = runner(%{"wf" => {swallow, retry: RetryPolicy.never()}}, fence: @conflict)

      assert run.() == ["task.fence"]
    end
  end

  describe "a client error on a recorded value write" do
    test "fails the attempt through the retry policy" do
      run =
        runner(%{"wf" => {&now/2, retry: fast(2)}},
          fence: {:error, {400, "task.fence", "bad request"}}
        )

      assert run.() == ["task.fence", "task.release"]
      assert run.() == ["task.fence", "task.fulfill"]
      assert_received {:fulfill, "rejected"}
    end

    test "an infrastructure error releases the task without spending an attempt" do
      run =
        runner(%{"wf" => {&now/2, retry: RetryPolicy.never()}},
          fence: {:error, {503, "task.fence", "unavailable"}}
        )

      assert run.() == ["task.fence", "task.release"]
      assert run.() == ["task.fence", "task.release"]
    end
  end

  describe "a client error on a version marker" do
    test "write fails the attempt through the retry policy" do
      run =
        runner(%{"wf" => {&version/2, retry: fast(2)}},
          fence: {:error, {422, "task.fence", "unprocessable"}}
        )

      assert run.() == ["task.fence", "task.release"]
      assert run.() == ["task.fence", "task.fulfill"]
      assert_received {:fulfill, "rejected"}
    end

    test "read fails the attempt through the retry policy" do
      run =
        runner(%{"wf" => {&version/2, retry: fast(2)}},
          get: %{"wf/version/c" => {:error, {400, "promise.get", "bad request"}}}
        )

      assert run.() == ["task.release"]
      assert run.() == ["task.fulfill"]
      assert_received {:fulfill, "rejected"}
    end

    test "read infrastructure error releases the task without spending an attempt" do
      run =
        runner(%{"wf" => {&version/2, retry: RetryPolicy.never()}},
          get: %{"wf/version/c" => {:error, :econnrefused}}
        )

      assert run.() == ["task.release"]
      assert run.() == ["task.release"]
    end
  end

  describe "a client error loading the journal" do
    test "fails the attempt through the retry policy" do
      run =
        runner(%{"wf" => {fn _, _ -> :ok end, retry: fast(2)}},
          get: %{"wf/0" => {:error, {400, "promise.get", "bad request"}}}
        )

      assert run.() == ["task.release"]
      assert run.() == ["task.fulfill"]
      assert_received {:fulfill, "rejected"}
    end

    test "an infrastructure error releases the task without spending an attempt" do
      run =
        runner(%{"wf" => {fn _, _ -> :ok end, retry: RetryPolicy.never()}},
          get: %{"wf/0" => {:error, {500, "promise.get", "internal"}}}
        )

      assert run.() == ["task.release"]
      assert run.() == ["task.release"]
    end
  end

  describe "a client error on the in-flight marker" do
    test "load fails the attempt through the retry policy" do
      run =
        runner(%{"wf" => {fn _, _ -> :ok end, retry: fast(2), idempotent: false}},
          get: %{"wf/inflight/0" => {:error, {403, "promise.get", "forbidden"}}}
        )

      assert run.() == ["task.release"]
      assert run.() == ["task.fulfill"]
      assert_received {:fulfill, "rejected"}
    end

    test "creation fails the attempt through the retry policy" do
      run =
        runner(%{"wf" => {fn _, _ -> :ok end, retry: RetryPolicy.never(), idempotent: false}},
          create: {:error, {400, "promise.create", "bad request"}}
        )

      assert run.() == ["promise.create", "task.fulfill"]
      assert_received {:fulfill, "rejected"}
    end

    test "an infrastructure error releases the task without spending an attempt" do
      run =
        runner(%{"wf" => {fn _, _ -> :ok end, retry: RetryPolicy.never(), idempotent: false}},
          get: %{"wf/inflight/0" => {:error, :timeout}}
        )

      assert run.() == ["task.release"]
      assert run.() == ["task.release"]
    end
  end

  describe "an inner action refused inside a successful task.fence reply" do
    test "fails the attempt for a client error on child creation" do
      run =
        runner(%{"wf" => {&run_child/2, retry: fast(2)}}, fence: inner_status(400))

      assert run.() == ["task.fence", "task.release"]
      assert run.() == ["task.fence", "task.fulfill"]
      assert_received {:fulfill, "rejected"}
    end

    test "fails the attempt for a client error on a recorded value write" do
      run = runner(%{"wf" => {&now/2, retry: fast(2)}}, fence: inner_status(404))

      assert run.() == ["task.fence", "task.release"]
    end

    test "releases without spending an attempt for a server error" do
      run =
        runner(%{"wf" => {&run_child/2, retry: RetryPolicy.never()}}, fence: inner_status(503))

      assert run.() == ["task.fence", "task.release"]
      assert run.() == ["task.fence", "task.release"]
    end

    test "accepts a success status" do
      run =
        runner(%{"wf" => {&run_child/2, retry: RetryPolicy.never()}}, fence: inner_status(200))

      assert run.() == ["task.fence", "task.suspend"]
    end
  end

  describe "a refused settle of a journaled recorded value" do
    test "abandons a lost lease even when the function swallows it" do
      run =
        runner(%{"wf" => {swallowing(&now/2), retry: RetryPolicy.never()}},
          fence: @conflict,
          preload: [pending_now()]
        )

      assert run.() == ["task.fence"]
    end

    test "releases an infrastructure error even when the function swallows it" do
      run =
        runner(%{"wf" => {swallowing(&now/2), retry: RetryPolicy.never()}},
          fence: {:error, :econnrefused},
          preload: [pending_now()]
        )

      assert run.() == ["task.fence", "task.release"]
      assert run.() == ["task.fence", "task.release"]
    end

    test "releases a server error reported by the inner status" do
      run =
        runner(%{"wf" => {swallowing(&now/2), retry: RetryPolicy.never()}},
          fence: inner_status(503),
          preload: [pending_now()]
        )

      assert run.() == ["task.fence", "task.release"]
    end
  end

  defp swallowing(fun) do
    fn ctx, args ->
      try do
        fun.(ctx, args)
      rescue
        e in [DurableNats.LeaseLostError, DurableNats.TransientError] -> {:swallowed, e}
      end
    end
  end

  defp pending_now do
    %{
      "id" => "wf/0",
      "state" => "pending",
      "param" => %{},
      "value" => %{},
      "tags" => %{"workflow:fn" => DurableNats.Registry.now_name()},
      "timeoutAt" => 9_223_372_036_854_775_807,
      "createdAt" => 0
    }
  end

  defp inner_status(status),
    do: {:ok, %{data: %{action: %{head: %{status: status}, data: %{promise: %{}}}}}}

  defp run_child(ctx, _args), do: Context.run(ctx, "child", [])

  defp version(ctx, _args), do: Context.version(ctx, "c", 1)

  defp now(ctx, _args), do: Context.now(ctx)

  defp fast(max_attempts), do: RetryPolicy.constant(max_attempts: max_attempts, delay_ms: 1)

  defp runner(functions, opts \\ []) do
    test_pid = self()
    fence = Keyword.get(opts, :fence)
    gets = Keyword.get(opts, :get, %{})
    create = Keyword.get(opts, :create, {:ok, %{data: %{promise: %{}}}})
    suspend = Keyword.get(opts, :suspend, {:ok, %{head: %{status: 200}, data: %{}}})

    transport = fn
      "promise.get", %{"id" => id} ->
        Map.get(gets, id, {:error, {404, "promise.get", "not found"}})

      "promise.create", _ ->
        send(test_pid, {:request, "promise.create"})
        create

      "task.fence", %{"action" => %{"data" => data}} ->
        send(test_pid, {:request, "task.fence"})
        fence || {:ok, %{data: %{action: %{data: %{promise: fenced(data)}}}}}

      "task.suspend", _ ->
        send(test_pid, {:request, "task.suspend"})
        suspend

      "task.fulfill", %{"action" => %{"data" => %{"state" => state}}} ->
        send(test_pid, {:request, "task.fulfill"})
        send(test_pid, {:fulfill, state})
        {:ok, %{data: %{}}}

      kind, _ ->
        send(test_pid, {:request, kind})
        {:ok, %{data: %{}}}
    end

    state = %{
      client: %Client{group: "default", origin: "default", transport: transport},
      functions: functions,
      worker_address: "nats://w",
      attempts: Keyword.get_lazy(opts, :attempts, &Attempts.new/0)
    }

    promise = %{id: "wf", tags: %{"workflow:fn" => "wf"}, param: %{}}

    preload = Keyword.get(opts, :preload, [])

    fn ->
      Worker.run_function("wf", 1, promise, preload, state)
      drain()
    end
  end

  defp fenced(data) do
    DurableNats.Wire.normalize_promise(%{
      "id" => data["id"],
      "state" => "pending",
      "param" => data["param"],
      "value" => %{},
      "tags" => data["tags"],
      "timeoutAt" => data["timeoutAt"],
      "createdAt" => 0
    })
  end

  defp drain(acc \\ []) do
    receive do
      {:request, kind} -> drain([kind | acc])
    after
      0 -> Enum.reverse(acc)
    end
  end
end
