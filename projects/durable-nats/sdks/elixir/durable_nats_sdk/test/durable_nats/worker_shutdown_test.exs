defmodule DurableNats.WorkerShutdownTest do
  use ExUnit.Case, async: false

  import ExUnit.CaptureLog

  alias DurableNats.{Client, Worker}

  @receive_timeout 5_000

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(owner), do: GenServer.start_link(__MODULE__, owner)

    @impl true
    def init(owner), do: {:ok, owner}

    @impl true
    def handle_call({:subscribe, subject, group}, _from, owner) do
      send(owner, {:subscribed, subject, group})
      {:reply, {:ok, make_ref()}, owner}
    end

    def handle_call({:unsubscribe, subscription_id}, _from, owner) do
      send(owner, {:unsubscribed, subscription_id})
      {:reply, :ok, owner}
    end
  end

  test "a delivery admitted before stop is handled to completion before stop returns" do
    {:ok, worker} = start_worker(gated_function(), [])

    execute(worker, "admitted", 0)
    assert_receive {:handler_started, "admitted", handler}, @receive_timeout

    stopping = Task.async(fn -> Worker.stop(worker, @receive_timeout) end)
    assert_receive {:unsubscribed, _subscription_id}, @receive_timeout
    assert %{stopping_from: stopping_from} = :sys.get_state(worker)
    assert stopping_from != nil
    assert Task.yield(stopping, 0) == nil

    send(handler, {:release, "admitted"})

    assert_receive {:fulfilled, "admitted", 0}, @receive_timeout
    assert Task.await(stopping, @receive_timeout) == :ok
    refute Process.alive?(worker)
  end

  test "a delivery received after stop begins is ignored while active work drains" do
    {:ok, worker} = start_worker(gated_function(), [])

    execute(worker, "active", 0)
    assert_receive {:handler_started, "active", handler}, @receive_timeout

    stopping = Task.async(fn -> Worker.stop(worker, @receive_timeout) end)
    assert_receive {:unsubscribed, _subscription_id}, @receive_timeout
    assert %{stopping_from: stopping_from} = :sys.get_state(worker)
    assert stopping_from != nil

    execute(worker, "late-during-drain", 0)
    assert %{pending: pending} = :sys.get_state(worker)
    assert :queue.is_empty(pending)

    send(handler, {:release, "active"})

    assert_receive {:fulfilled, "active", 0}, @receive_timeout
    assert Task.await(stopping, @receive_timeout) == :ok
    refute_received {:acquired, "late-during-drain", _}
    refute_received {:handler_started, "late-during-drain", _}
    refute_received {:fulfilled, "late-during-drain", _}
  end

  test "a delivery waiting for a permit is not started and acquires no lease" do
    {:ok, worker} = start_worker(gated_function(), max_concurrency: 1)

    execute(worker, "running", 0)
    assert_receive {:handler_started, "running", running}, @receive_timeout

    execute(worker, "queued", 0)
    assert %{pending: pending} = :sys.get_state(worker)
    assert :queue.len(pending) == 1

    stopping = Task.async(fn -> Worker.stop(worker, @receive_timeout) end)
    assert_receive {:unsubscribed, _subscription_id}, @receive_timeout
    assert %{pending: stopped_pending} = :sys.get_state(worker)
    assert :queue.is_empty(stopped_pending)

    send(running, {:release, "running"})

    assert_receive {:fulfilled, "running", 0}, @receive_timeout
    assert Task.await(stopping, @receive_timeout) == :ok
    refute_received {:acquired, "queued", _}
    refute_received {:handler_started, "queued", _}
    refute_received {:fulfilled, "queued", _}
  end

  test "a drain deadline reports the active task as unknown and it can still settle" do
    {:ok, worker} = start_worker(gated_function(), [])

    execute(worker, "deadline", 0)
    assert_receive {:handler_started, "deadline", handler}, @receive_timeout

    assert {:deadline, %{active: 1, outcome: :unknown}} =
             Worker.stop_with_deadline(worker, 250)

    send(handler, {:release, "deadline"})

    assert_receive {:fulfilled, "deadline", 0}, @receive_timeout
  end

  test "a heartbeat in flight during a successful stop is gone before stop returns" do
    owner = self()

    heartbeat = fn _data ->
      send(owner, {:heartbeat_started, self()})

      receive do
        :finish ->
          send(owner, {:heartbeat_finished, self()})
          {:ok, %{data: %{}}}
      end
    end

    {:ok, worker} = start_worker(gated_function(), heartbeat: heartbeat, ttl: 2_000)

    execute(worker, "heartbeat", 0)
    assert_receive {:handler_started, "heartbeat", handler}, @receive_timeout
    assert_receive {:heartbeat_started, heartbeat_pid}, @receive_timeout
    heartbeat_monitor = Process.monitor(heartbeat_pid)

    log =
      capture_log(fn ->
        stopping = Task.async(fn -> Worker.stop(worker, @receive_timeout) end)
        assert_receive {:unsubscribed, _subscription_id}, @receive_timeout
        assert %{stopping_from: stopping_from} = :sys.get_state(worker)
        assert stopping_from != nil

        send(handler, {:release, "heartbeat"})

        assert_receive {:fulfilled, "heartbeat", 0}, @receive_timeout
        assert Task.await(stopping, @receive_timeout) == :ok

        assert_receive {:DOWN, ^heartbeat_monitor, :process, ^heartbeat_pid, _reason},
                       @receive_timeout

        send(heartbeat_pid, :finish)
      end)

    refute log =~ "[error]"
    refute log =~ "[warning]"
    refute_received {:heartbeat_finished, _}
  end

  test "a late delivery on the old subscription cannot run after stop succeeds" do
    {:ok, worker} = start_worker(gated_function(), [])
    worker_monitor = Process.monitor(worker)

    assert :ok = Worker.stop(worker)
    assert_receive {:DOWN, ^worker_monitor, :process, ^worker, _reason}, @receive_timeout

    execute(worker, "after-stop", 0)

    refute_received {:acquired, "after-stop", _}
    refute_received {:handler_started, "after-stop", _}
    refute_received {:fulfilled, "after-stop", _}
  end

  test "an abrupt worker exit terminates its admitted handler and heartbeat" do
    owner = self()

    heartbeat = fn _data ->
      send(owner, {:heartbeat_started, self()})

      receive do
        :finish -> {:ok, %{data: %{}}}
      end
    end

    {:ok, worker} = start_worker(gated_function(), heartbeat: heartbeat, ttl: 2_000)
    Process.unlink(worker)

    execute(worker, "abrupt", 0)
    assert_receive {:handler_started, "abrupt", handler}, @receive_timeout
    assert_receive {:heartbeat_started, heartbeat_pid}, @receive_timeout

    handler_monitor = Process.monitor(handler)
    heartbeat_monitor = Process.monitor(heartbeat_pid)

    log =
      capture_log(fn ->
        Process.exit(worker, :kill)

        assert_receive {:DOWN, ^handler_monitor, :process, ^handler, _reason},
                       @receive_timeout

        assert_receive {:DOWN, ^heartbeat_monitor, :process, ^heartbeat_pid, _reason},
                       @receive_timeout
      end)

    refute log =~ "[error]"
  end

  defp start_worker(function, opts) do
    owner = self()
    heartbeat = Keyword.get(opts, :heartbeat, fn _data -> {:ok, %{data: %{}}} end)
    {:ok, nats} = FakeNats.start_link(owner)

    transport = fn
      "task.acquire", %{"id" => id, "version" => version} ->
        send(owner, {:acquired, id, version})

        {:ok,
         %{
           data: %{
             task: %{version: version},
             promise: %{id: id, tags: %{"workflow:fn" => "fun"}, param: %{}}
           }
         }}

      "promise.get", _data ->
        {:error, {404, "promise.get", "not found"}}

      "task.heartbeat", data ->
        heartbeat.(data)

      "task.fulfill", %{"id" => id, "version" => version} ->
        send(owner, {:fulfilled, id, version})
        {:ok, %{data: %{}}}

      "task.release", %{"id" => id, "version" => version} ->
        send(owner, {:released, id, version})
        {:ok, %{data: %{}}}

      kind, data ->
        {:error, {:unexpected_request, kind, data}}
    end

    client = %Client{
      group: "shutdown-test",
      origin: "shutdown-test",
      http_url: "http://unused",
      lazy_nats: nats,
      transport: transport
    }

    worker_opts =
      opts
      |> Keyword.take([:max_concurrency, :ttl])
      |> Keyword.put_new(:group, "shutdown-test")
      |> Keyword.put_new(:pid, "shutdown-test-worker")

    Worker.start_link(client, %{"fun" => function}, worker_opts)
  end

  defp gated_function do
    owner = self()

    fn ctx, _args ->
      task_id = Agent.get(ctx, & &1.task_id)
      send(owner, {:handler_started, task_id, self()})

      receive do
        {:release, ^task_id} -> task_id
      end
    end
  end

  defp execute(worker, id, version) do
    body = Jason.encode!(%{kind: "execute", data: %{task: %{id: id, version: version}}})
    send(worker, {:msg, %{body: body}})
  end
end
