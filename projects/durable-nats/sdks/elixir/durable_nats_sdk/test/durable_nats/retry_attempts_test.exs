defmodule DurableNats.RetryAttemptsTest do
  use ExUnit.Case, async: true

  # Upper bound for events that are expected to arrive. It only caps a hang and
  # is generous so a starved host does not turn slow into failed.
  @hang_timeout_ms 30_000

  alias DurableNats.{Client, Context, RetryPolicy, Worker}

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

  defp client(test_pid, mode) do
    {:ok, nats} = FakeNats.start_link(nil)

    transport = fn
      "task.acquire", %{"id" => id, "version" => version} ->
        send(test_pid, {:acquire, id, version})

        {:ok,
         %{
           data: %{
             task: %{version: version},
             promise: %{id: id, tags: %{"workflow:fn" => "wf"}, param: %{}}
           }
         }}

      "promise.get", _ ->
        {:error, {404, "promise.get", "not found"}}

      "task.fence", %{"action" => %{"kind" => kind, "data" => data}} ->
        send(test_pid, {:fence, kind})

        case Agent.get(mode, & &1) do
          :ok ->
            {:ok, %{data: %{action: %{data: %{promise: fenced(data)}}}}}

          {:error, _reason} = error ->
            error
        end

      "task.suspend", _ ->
        {:ok, %{head: %{status: 200}, data: %{}}}

      "task.release", %{"id" => id} ->
        send(test_pid, {:release, id, System.monotonic_time(:millisecond)})
        {:ok, %{data: %{}}}

      "task.fulfill", %{"action" => %{"data" => %{"state" => state}}} ->
        send(test_pid, {:fulfill, state})
        {:ok, %{data: %{}}}

      kind, _ ->
        send(test_pid, {:request, kind})
        {:ok, %{data: %{}}}
    end

    %Client{
      group: "g",
      origin: "g",
      http_url: "http://unused",
      lazy_nats: nats,
      transport: transport
    }
  end

  defp fenced(data) do
    DurableNats.Wire.normalize_promise(%{
      "id" => data["id"],
      "state" => "pending",
      "param" => data["param"] || %{},
      "value" => %{},
      "tags" => data["tags"] || %{},
      "timeoutAt" => data["timeoutAt"] || 0,
      "createdAt" => 0
    })
  end

  defp execute(worker, id, version) do
    body = Jason.encode!(%{kind: "execute", data: %{task: %{id: id, version: version}}})
    send(worker, {:msg, %{body: body}})
  end

  # Waits until the worker has no handler task left, so a later change to the
  # fake engine mode cannot race with a task that is still reading it.
  defp wait_idle(worker) do
    deadline = System.monotonic_time(:millisecond) + @hang_timeout_ms
    do_wait_idle(worker, deadline)
  end

  defp do_wait_idle(worker, deadline) do
    state = :sys.get_state(worker, @hang_timeout_ms)

    cond do
      state.running == 0 and map_size(state.monitors) == 0 ->
        :ok

      System.monotonic_time(:millisecond) >= deadline ->
        flunk("worker still had running tasks at the deadline")

      true ->
        Process.sleep(10)
        do_wait_idle(worker, deadline)
    end
  end

  defp seen(agent), do: agent |> Agent.get(& &1) |> Enum.reverse()

  test "a permanent application failure spends the worker-local budget and rejects" do
    test_pid = self()
    {:ok, mode} = Agent.start_link(fn -> :ok end)
    {:ok, attempts_seen} = Agent.start_link(fn -> [] end)
    delay = 40

    failing = fn ctx, _args ->
      Agent.update(attempts_seen, &[Context.retry_attempt(ctx) | &1])
      raise "boom"
    end

    {:ok, worker} =
      Worker.start_link(
        client(test_pid, mode),
        %{"wf" => {failing, retry: RetryPolicy.constant(max_attempts: 3, delay_ms: delay)}}
      )

    started = System.monotonic_time(:millisecond)

    execute(worker, "wf", 1)
    assert_receive {:release, "wf", first_release}, @hang_timeout_ms
    assert first_release - started >= delay
    assert Worker.retry_attempt(worker, "wf") == 1

    execute(worker, "wf", 2)
    assert_receive {:release, "wf", second_release}, @hang_timeout_ms
    assert second_release - first_release >= delay
    assert Worker.retry_attempt(worker, "wf") == 2

    execute(worker, "wf", 3)
    assert_receive {:fulfill, "rejected"}, @hang_timeout_ms
    refute_receive {:release, _, _}, 50
    assert Worker.retry_attempt(worker, "wf") == 0
    assert seen(attempts_seen) == [0, 1, 2]
  end

  test "transport errors, engine unavailability, and lease loss do not spend the budget" do
    test_pid = self()
    {:ok, mode} = Agent.start_link(fn -> :ok end)
    {:ok, attempts_seen} = Agent.start_link(fn -> [] end)

    function = fn ctx, _args ->
      Agent.update(attempts_seen, &[Context.retry_attempt(ctx) | &1])

      case Agent.get(mode, & &1) do
        :application -> raise "boom"
        _ -> Context.run(ctx, "child", [])
      end
    end

    {:ok, worker} =
      Worker.start_link(
        client(test_pid, mode),
        %{"wf" => {function, retry: RetryPolicy.constant(max_attempts: 2, delay_ms: 1)}}
      )

    Agent.update(mode, fn _ -> {:error, :econnrefused} end)
    execute(worker, "wf", 1)
    assert_receive {:release, "wf", _}, @hang_timeout_ms
    assert Worker.retry_attempt(worker, "wf") == 0

    Agent.update(mode, fn _ -> {:error, {503, "task.fence", "unavailable"}} end)
    execute(worker, "wf", 2)
    assert_receive {:release, "wf", _}, @hang_timeout_ms
    assert Worker.retry_attempt(worker, "wf") == 0

    Agent.update(mode, fn _ -> {:error, {409, "task.fence", "conflict"}} end)
    execute(worker, "wf", 3)
    wait_idle(worker)
    refute_receive {:release, _, _}, 100
    refute_receive {:fulfill, _}, 100
    assert Worker.retry_attempt(worker, "wf") == 0

    Agent.update(mode, fn _ -> :application end)
    execute(worker, "wf", 4)
    assert_receive {:release, "wf", _}, @hang_timeout_ms
    assert Worker.retry_attempt(worker, "wf") == 1

    execute(worker, "wf", 5)
    assert_receive {:fulfill, "rejected"}, @hang_timeout_ms
    assert Worker.retry_attempt(worker, "wf") == 0
    assert seen(attempts_seen) == [0, 0, 0, 0, 1]
  end

  test "a replacement worker starts with a fresh application retry budget" do
    test_pid = self()
    {:ok, mode_one} = Agent.start_link(fn -> :ok end)
    {:ok, mode_two} = Agent.start_link(fn -> :ok end)
    {:ok, seen_one} = Agent.start_link(fn -> [] end)
    {:ok, seen_two} = Agent.start_link(fn -> [] end)

    always_fails = fn ctx, _args ->
      Agent.update(seen_one, &[Context.retry_attempt(ctx) | &1])
      raise "boom"
    end

    {:ok, worker_one} =
      Worker.start_link(
        client(test_pid, mode_one),
        %{
          "wf" => {always_fails, retry: RetryPolicy.constant(max_attempts: 3, delay_ms: 1)}
        }
      )

    execute(worker_one, "wf", 1)
    assert_receive {:release, "wf", _}, @hang_timeout_ms
    execute(worker_one, "wf", 2)
    assert_receive {:release, "wf", _}, @hang_timeout_ms

    assert Worker.retry_attempt(worker_one, "wf") == 2
    assert seen(seen_one) == [0, 1]

    succeeds_on_third = fn ctx, _args ->
      attempt = Context.retry_attempt(ctx)
      Agent.update(seen_two, &[attempt | &1])
      if attempt < 2, do: raise("boom"), else: :ok
    end

    {:ok, worker_two} =
      Worker.start_link(
        client(test_pid, mode_two),
        %{
          "wf" => {succeeds_on_third, retry: RetryPolicy.constant(max_attempts: 3, delay_ms: 1)}
        }
      )

    assert Worker.retry_attempt(worker_two, "wf") == 0

    execute(worker_two, "wf", 1)
    assert_receive {:release, "wf", _}, @hang_timeout_ms
    execute(worker_two, "wf", 2)
    assert_receive {:release, "wf", _}, @hang_timeout_ms
    execute(worker_two, "wf", 3)
    assert_receive {:fulfill, "resolved"}, @hang_timeout_ms

    assert seen(seen_two) == [0, 1, 2]
    assert Worker.retry_attempt(worker_one, "wf") == 2
    assert Worker.retry_attempt(worker_two, "wf") == 0
  end

  test "a branch on retry_attempt changes after a replacement worker takes over" do
    test_pid = self()
    {:ok, mode_one} = Agent.start_link(fn -> :ok end)
    {:ok, mode_two} = Agent.start_link(fn -> :ok end)
    {:ok, branches} = Agent.start_link(fn -> [] end)

    branch = fn ctx, _args ->
      value = if Context.retry_attempt(ctx) == 0, do: :fresh, else: :retry
      Agent.update(branches, &[value | &1])
      raise "boom"
    end

    policy = RetryPolicy.constant(max_attempts: 5, delay_ms: 1)

    {:ok, worker_one} =
      Worker.start_link(client(test_pid, mode_one), %{"wf" => {branch, retry: policy}})

    execute(worker_one, "wf", 1)
    assert_receive {:release, "wf", _}, @hang_timeout_ms
    execute(worker_one, "wf", 2)
    assert_receive {:release, "wf", _}, @hang_timeout_ms

    {:ok, worker_two} =
      Worker.start_link(client(test_pid, mode_two), %{"wf" => {branch, retry: policy}})

    execute(worker_two, "wf", 1)
    assert_receive {:release, "wf", _}, @hang_timeout_ms

    assert seen(branches) == [:fresh, :retry, :fresh]
  end
end
