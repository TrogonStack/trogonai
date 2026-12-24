defmodule DurableNats.DeliveryDedupTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Attempts, Client, RetryPolicy, Worker}

  @receive_timeout 5_000

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(_), do: GenServer.start_link(__MODULE__, nil)
    @impl true
    def init(nil), do: {:ok, nil}
    @impl true
    def handle_call({:subscribe, _subject, _group}, _from, s), do: {:reply, {:ok, make_ref()}, s}

    @impl true
    def handle_call({:unsubscribe, _subscription_id}, _from, s), do: {:reply, :ok, s}
  end

  defp client(test_pid) do
    {:ok, nats} = FakeNats.start_link(nil)

    transport = fn
      "task.acquire", %{"id" => id, "version" => version} ->
        send(test_pid, {:acquire, id, version})

        {:ok,
         %{
           data: %{
             task: %{version: version},
             promise: %{id: id, tags: %{"workflow:fn" => "fun"}, param: %{}}
           }
         }}

      "promise.get", _ ->
        {:error, {404, "promise.get", "not found"}}

      "task.fulfill", %{"id" => id, "version" => version} ->
        send(test_pid, {:fulfill, id, version})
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

  defp execute(worker, id, version) do
    body = Jason.encode!(%{kind: "execute", data: %{task: %{id: id, version: version}}})
    send(worker, {:msg, %{body: body}})
  end

  defp admission_client(test_pid) do
    {:ok, nats} = FakeNats.start_link(nil)

    transport = fn
      "task.acquire", %{"id" => id, "version" => version} ->
        send(test_pid, {:acquire, id, version})

        {:ok,
         %{
           data: %{
             task: %{version: version},
             promise: %{id: id, tags: %{"workflow:fn" => "fun"}, param: %{}}
           }
         }}

      "promise.get", %{"id" => id} ->
        if String.contains?(id, "/") do
          {:error, {404, "promise.get", "not found"}}
        else
          {:ok, %{data: %{promise: %{id: id, tags: %{"workflow:fn" => "fun"}, param: %{}}}}}
        end

      "task.fulfill", %{"id" => id, "version" => version} ->
        send(test_pid, {:fulfill, id, version})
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

  defp sync(worker), do: :sys.get_state(worker)

  test "the same delivery sent twice acquires and runs once" do
    test_pid = self()

    fun = fn _ctx, _args ->
      send(test_pid, {:running, self()})

      receive do
        :release -> :done
      end
    end

    {:ok, worker} = Worker.start_link(client(test_pid), %{"fun" => fun})

    execute(worker, "t1", 1)
    assert_receive {:running, runner}, @receive_timeout
    execute(worker, "t1", 1)
    sync(worker)

    send(runner, :release)
    assert_receive {:fulfill, "t1", 1}, @receive_timeout

    assert_received {:acquire, "t1", 1}
    refute_received {:acquire, "t1", 1}
    refute_received {:running, _}
  end

  test "a higher version after the first attempt finished still runs" do
    test_pid = self()

    fun = fn _ctx, _args ->
      send(test_pid, :ran)
      :done
    end

    {:ok, worker} = Worker.start_link(client(test_pid), %{"fun" => fun})

    execute(worker, "t2", 1)
    assert_receive {:fulfill, "t2", 1}, @receive_timeout
    assert_receive :ran, @receive_timeout

    wait_until_released(worker)

    execute(worker, "t2", 2)
    assert_receive {:fulfill, "t2", 2}, @receive_timeout
    assert_receive :ran, @receive_timeout
  end

  test "acquisition loss clears stale application retry state" do
    for acquire_status <- [404, 409] do
      test_pid = self()

      {:ok, nats} = FakeNats.start_link(nil)
      {:ok, acquire_count} = Agent.start_link(fn -> 0 end)
      {:ok, failures} = Agent.start_link(fn -> 0 end)

      transport = fn
        "task.acquire", %{"id" => id, "version" => version} ->
          count = Agent.get_and_update(acquire_count, fn count -> {count, count + 1} end)

          if count == 0 do
            {:error, {acquire_status, "task.acquire", "acquisition refused"}}
          else
            send(test_pid, {:acquire, id, version})

            {:ok,
             %{
               data: %{
                 task: %{version: version},
                 promise: %{id: id, tags: %{"workflow:fn" => "retrying"}, param: %{}}
               }
             }}
          end

        "promise.get", _ ->
          {:error, {404, "promise.get", "not found"}}

        "task.release", %{"id" => id} ->
          send(test_pid, {:release, id})
          {:ok, %{data: %{}}}

        "task.fulfill", %{"id" => id} ->
          send(test_pid, {:fulfill, id})
          {:ok, %{data: %{}}}
      end

      client = %Client{
        group: "g",
        origin: "g",
        http_url: "http://unused",
        lazy_nats: nats,
        transport: transport
      }

      function = fn _ctx, _args ->
        if Agent.get_and_update(failures, fn count -> {count, count + 1} end) == 0 do
          raise "retry me"
        else
          :done
        end
      end

      {:ok, worker} =
        Worker.start_link(
          client,
          %{
            "retrying" => {function, retry: RetryPolicy.constant(max_attempts: 2, delay_ms: 1)}
          }
        )

      attempts = :sys.get_state(worker).attempts
      assert Attempts.record_failure(attempts, "retry-task") == 1

      execute(worker, "retry-task", 1)
      sync(worker)
      wait_until_released(worker)

      execute(worker, "retry-task", 1)
      sync(worker)
      assert_receive {:release, "retry-task"}, @receive_timeout
      wait_until_released(worker)
      refute_received {:fulfill, "retry-task"}
    end
  end

  test "graceful stop waits for an active handler" do
    test_pid = self()

    fun = fn _ctx, _args ->
      send(test_pid, {:running, self()})

      receive do
        :release -> :done
      end
    end

    {:ok, worker} = Worker.start_link(client(test_pid), %{"fun" => fun})
    execute(worker, "drain", 1)
    assert_receive {:running, runner}, @receive_timeout

    stopping = Task.async(fn -> Worker.stop(worker) end)
    wait_until_stopping(worker)
    assert Task.yield(stopping, 0) == nil

    send(runner, :release)
    assert_receive {:fulfill, "drain", 1}, @receive_timeout
    assert Task.await(stopping, @receive_timeout) == :ok
  end

  test "deadline-aware stop reports an uncertain active handler" do
    test_pid = self()

    fun = fn _ctx, _args ->
      send(test_pid, {:running, self()})

      receive do
        :release -> :done
      end
    end

    {:ok, worker} = Worker.start_link(client(test_pid), %{"fun" => fun})
    execute(worker, "deadline", 1)
    assert_receive {:running, runner}, @receive_timeout

    assert {:deadline, %{active: 1, outcome: :unknown}} = Worker.stop_with_deadline(worker, 20)

    send(runner, :release)
    assert_receive {:fulfill, "deadline", 1}, @receive_timeout
  end

  test "max concurrency queues deliveries while one handler runs" do
    test_pid = self()

    fun = fn _ctx, _args ->
      send(test_pid, {:running, self()})

      receive do
        :release -> :done
      end
    end

    {:ok, worker} =
      Worker.start_link(admission_client(test_pid), %{"fun" => fun}, max_concurrency: 1)

    execute(worker, "a1", 1)
    assert_receive {:running, first}, @receive_timeout
    execute(worker, "a2", 1)
    execute(worker, "a3", 1)
    wait_until(fn -> :queue.len(:sys.get_state(worker).pending) == 2 end)
    refute_received {:running, _}

    send(first, :release)
    assert_receive {:fulfill, "a1", 1}, @receive_timeout
    assert_receive {:running, second}, @receive_timeout
    wait_until(fn -> :queue.len(:sys.get_state(worker).pending) == 1 end)
    refute_received {:running, _}

    send(second, :release)
    assert_receive {:fulfill, "a2", 1}, @receive_timeout
    assert_receive {:running, third}, @receive_timeout
    send(third, :release)
    assert_receive {:fulfill, "a3", 1}, @receive_timeout
  end

  defp wait_until_stopping(worker) do
    wait_until(fn ->
      match?(
        %{stopping_from: stopping_from} when not is_nil(stopping_from),
        :sys.get_state(worker)
      )
    end)
  end

  defp wait_until_released(worker) do
    wait_until(fn -> :sys.get_state(worker).held == MapSet.new() end)
  end

  defp wait_until(fun, timeout_ms \\ @receive_timeout) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_until(fun, deadline)
  end

  defp do_wait_until(fun, deadline) do
    cond do
      fun.() ->
        :ok

      System.monotonic_time(:millisecond) >= deadline ->
        flunk("condition was not met within #{@receive_timeout} ms")

      true ->
        Process.sleep(10)
        do_wait_until(fun, deadline)
    end
  end
end
