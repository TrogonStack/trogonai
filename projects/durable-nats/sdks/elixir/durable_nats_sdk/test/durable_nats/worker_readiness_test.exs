defmodule DurableNats.WorkerReadinessTest do
  use ExUnit.Case, async: false

  alias DurableNats.{Client, LazyNats, Worker}

  @receive_timeout 5_000
  @poll_timeout 6_000
  @readiness_probe_id "durable-nats-sdk-readiness-probe"

  defmodule FakeNats do
    @moduledoc false
    use GenServer

    def start_link(owner, opts \\ []) do
      GenServer.start_link(__MODULE__, {owner, opts})
    end

    def set_fail_subscribe(pid, value) do
      GenServer.call(pid, {:set_fail_subscribe, value})
    end

    def connection(pid), do: GenServer.call(pid, :connection)

    @impl true
    def init({owner, opts}) do
      {:ok,
       %{
         owner: owner,
         conn: Keyword.get(opts, :conn),
         fail_subscribe: false
       }}
    end

    @impl true
    def handle_call({:set_fail_subscribe, value}, _from, state) do
      {:reply, :ok, %{state | fail_subscribe: value}}
    end

    def handle_call(:connection, _from, state), do: {:reply, state.conn, state}

    def handle_call({:subscribe, subject, group}, _from, state) do
      send(state.owner, {:subscribed, subject, group})

      if state.fail_subscribe do
        {:reply, {:error, :unavailable}, state}
      else
        conn = live_connection(state.conn, state.owner)
        {:reply, {:ok, make_ref()}, %{state | conn: conn}}
      end
    end

    def handle_call({:unsubscribe, subscription_id}, _from, state) do
      send(state.owner, {:unsubscribed, subscription_id})
      {:reply, :ok, state}
    end

    defp live_connection(conn, _owner) when is_pid(conn) do
      if Process.alive?(conn), do: conn, else: start_connection()
    end

    defp live_connection(_conn, _owner), do: start_connection()

    defp start_connection do
      spawn(fn ->
        receive do
          :stop -> :ok
        end
      end)
    end
  end

  defmodule FakeGnat do
    @moduledoc false
    use GenServer

    def start_link do
      GenServer.start_link(__MODULE__, %{})
    end

    @impl true
    def init(state), do: {:ok, state}

    @impl true
    def handle_call({:sub, receiver, topic, _opts}, _from, state) do
      sid = System.unique_integer([:positive])
      {:reply, {:ok, sid}, Map.put(state, sid, {topic, receiver})}
    end

    def handle_call({:unsub, sid, _opts}, _from, state) do
      {:reply, :ok, Map.delete(state, sid)}
    end

    def handle_call({:pub, topic, message, _opts}, _from, state) do
      for {_sid, {^topic, receiver}} <- state do
        send(receiver, {:msg, %{topic: topic, body: message, gnat: self()}})
      end

      {:reply, :ok, state}
    end

    def handle_call(:stop, _from, state), do: {:stop, :normal, :ok, state}
  end

  test "startup is reported until the request transport answers" do
    %{worker: worker} = start_worker()

    assert Worker.readiness(worker) == %{state: :startup}
    assert :sys.get_state(worker).probe_timer == nil

    execute(worker, "startup", 0)

    assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)
    assert :sys.get_state(worker).probe_timer != nil
  end

  test "the request probe interval matches the heartbeat cadence" do
    %{worker: worker} = start_worker(ttl: 10_000)

    assert :sys.get_state(worker).probe_interval_ms == max(1_000, div(10_000, 2))
  end

  test "a stray probe trigger while a probe runs does not arm the timer before the first result" do
    %{worker: worker, transport_agent: agent} = start_worker(ttl: 1_000)
    :ok = set_probe_gate(agent, self())

    assert Worker.readiness(worker) == %{state: :startup}

    send(worker, :run_request_probe)
    assert_receive {:probe_started, probe}, @receive_timeout
    assert wait_until(fn -> :sys.get_state(worker).probe_pid == probe end)

    send(worker, :run_request_probe)

    state = :sys.get_state(worker)
    assert state.request == :unknown
    assert state.probe_pid == probe
    assert state.probe_timer == nil

    send(probe, :release_probe)
    assert wait_until(fn -> :sys.get_state(worker).probe_timer != nil end)
  end

  test "a running request probe is not started a second time" do
    %{worker: worker, transport_agent: agent} = start_worker(ttl: 1_000)
    :ok = set_probe_gate(agent, self())

    execute(worker, "probe-guard", 0)
    assert_receive {:fulfilled, "probe-guard", 0}, @receive_timeout

    assert_receive {:probe_started, probe}, @receive_timeout
    assert wait_until(fn -> :sys.get_state(worker).probe_pid == probe end)

    send(worker, :run_request_probe)

    state = :sys.get_state(worker)
    assert state.probe_pid == probe
    assert state.probe_timer != nil

    send(probe, :release_probe)
    assert wait_until(fn -> :sys.get_state(worker).probe_pid == nil end)
  end

  test "healthy follows an active delivery subscription and a successful request" do
    %{worker: worker} = start_worker()

    execute(worker, "healthy", 0)

    assert_receive {:fulfilled, "healthy", 0}, @receive_timeout
    assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)
  end

  test "a delivery drop reports degraded delivery and resubscribing restores healthy" do
    %{worker: worker, nats: nats} = start_worker()

    execute(worker, "delivery", 0)
    assert_receive {:fulfilled, "delivery", 0}, @receive_timeout
    assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)

    :ok = FakeNats.set_fail_subscribe(nats, true)
    conn = FakeNats.connection(nats)
    Process.exit(conn, :kill)

    assert wait_until(fn ->
             Worker.readiness(worker) == %{state: :degraded, transport: :delivery}
           end)

    :ok = FakeNats.set_fail_subscribe(nats, false)

    assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)
    assert FakeNats.connection(nats) != conn
  end

  test "delivery takes precedence when both transports are down" do
    %{worker: worker, nats: nats, transport_agent: agent} = start_worker()

    execute(worker, "both-down", 0)
    assert_receive {:fulfilled, "both-down", 0}, @receive_timeout
    assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)

    :ok = FakeNats.set_fail_subscribe(nats, true)
    :ok = set_transport_mode(agent, :down)

    connection = FakeNats.connection(nats)
    Process.exit(connection, :kill)

    assert wait_until(fn -> :sys.get_state(worker).delivery == :down end)

    execute(worker, "both-down-again", 0)

    assert wait_until(fn -> :sys.get_state(worker).request == :down end)
    assert Worker.readiness(worker) == %{state: :degraded, transport: :delivery}
  end

  test "a request transport drop reports degraded request and recovery restores healthy" do
    %{worker: worker, transport_agent: agent} = start_worker(ttl: 2_000)

    execute(worker, "request", 0)
    assert_receive {:fulfilled, "request", 0}, @receive_timeout
    assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)

    :ok = set_transport_mode(agent, :down)

    assert wait_until(fn ->
             Worker.readiness(worker) == %{state: :degraded, transport: :request}
           end)

    :ok = set_transport_mode(agent, :up)

    assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)
  end

  test "draining reports active work, finishes it once, and ignores new deliveries" do
    owner = self()

    function =
      gated_function(owner, fn task_id ->
        receive do
          {:release, ^task_id} -> task_id
        end
      end)

    %{worker: worker} = start_worker(function: function)

    execute(worker, "active", 0)
    assert_receive {:handler_started, "active", handler}, @receive_timeout

    stopping = Task.async(fn -> Worker.stop(worker, @receive_timeout) end)
    assert_receive {:unsubscribed, _subscription_id}, @receive_timeout

    assert wait_until(fn ->
             Worker.readiness(worker) == %{state: :draining, active: 1}
           end)

    execute(worker, "late", 0)
    send(handler, {:release, "active"})

    assert_receive {:fulfilled, "active", 0}, @receive_timeout
    assert Task.await(stopping, @receive_timeout) == :ok
    refute_received {:fulfilled, "active", 0}
    refute_received {:acquired, "late", _}
    refute_received {:handler_started, "late", _}
  end

  test "an application-owned connection that exits ends in closed" do
    connection = spawn(fn -> receive do: (:stop -> :ok) end)

    %{worker: worker} =
      start_worker(conn: connection, nats_ownership: :external)

    assert Worker.readiness(worker) == %{state: :startup}

    Process.exit(connection, :kill)

    assert wait_until(fn ->
             Worker.readiness(worker) == %{state: :closed, reason: :connection_closed}
           end)

    assert Process.alive?(worker)
    assert :ok = Worker.stop(worker)
  end

  test "a delivery message is ignored after the worker is closed" do
    connection = spawn(fn -> receive do: (:stop -> :ok) end)

    %{worker: worker} =
      start_worker(conn: connection, nats_ownership: :external)

    Process.exit(connection, :kill)

    assert wait_until(fn ->
             Worker.readiness(worker) == %{state: :closed, reason: :connection_closed}
           end)

    execute(worker, "after-closed", 0)

    refute_receive {:acquired, "after-closed", _}, 1_000
    refute_receive {:fulfilled, "after-closed", _}, 1_000
    assert Worker.readiness(worker) == %{state: :closed, reason: :connection_closed}
    assert Process.alive?(worker)
  end

  test "a late request result is ignored after the worker is closed" do
    connection = spawn(fn -> receive do: (:stop -> :ok) end)

    %{worker: worker} =
      start_worker(conn: connection, nats_ownership: :external)

    execute(worker, "late-result", 0)
    assert_receive {:fulfilled, "late-result", 0}, @receive_timeout
    assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)

    Process.exit(connection, :kill)

    assert wait_until(fn ->
             Worker.readiness(worker) == %{state: :closed, reason: :connection_closed}
           end)

    send(worker, {:request_transport_result, :error})

    assert :sys.get_state(worker).request == :up
    assert Worker.readiness(worker) == %{state: :closed, reason: :connection_closed}
  end

  test "entering closed cancels the request probe" do
    connection = spawn(fn -> receive do: (:stop -> :ok) end)

    %{worker: worker} =
      start_worker(conn: connection, nats_ownership: :external)

    execute(worker, "close-probe", 0)
    assert_receive {:fulfilled, "close-probe", 0}, @receive_timeout
    assert wait_until(fn -> Worker.readiness(worker) == %{state: :healthy} end)
    assert :sys.get_state(worker).probe_timer != nil

    Process.exit(connection, :kill)

    assert wait_until(fn ->
             Worker.readiness(worker) == %{state: :closed, reason: :connection_closed}
           end)

    assert :sys.get_state(worker).probe_timer == nil
  end

  test "an application-owned connection loss closes while a worker-owned loss stays degraded" do
    external = spawn(fn -> receive do: (:stop -> :ok) end)

    %{worker: external_worker} =
      start_worker(conn: external, nats_ownership: :external)

    Process.exit(external, :kill)

    assert wait_until(fn ->
             Worker.readiness(external_worker) ==
               %{state: :closed, reason: :connection_closed}
           end)

    assert :ok = Worker.stop(external_worker)

    %{worker: owned_worker, nats: nats} = start_worker()
    :ok = FakeNats.set_fail_subscribe(nats, true)
    connection = FakeNats.connection(nats)
    Process.exit(connection, :kill)

    assert wait_until(fn ->
             Worker.readiness(owned_worker) == %{state: :degraded, transport: :delivery}
           end)
  end

  test "a connection holder that exits ends in closed" do
    %{worker: worker, nats: nats} = start_worker()
    Process.unlink(nats)
    Process.exit(nats, :kill)

    assert wait_until(fn ->
             Worker.readiness(worker) == %{state: :closed, reason: :connection_closed}
           end)

    assert Process.alive?(worker)
    assert :ok = Worker.stop(worker)
  end

  test "stopping a worker leaves an application-owned connection usable" do
    {:ok, gnat} = FakeGnat.start_link()
    on_exit(fn -> if Process.alive?(gnat), do: GenServer.stop(gnat) end)

    {:ok, client} =
      Client.connect("nats://127.0.0.1:1", "http://unused", nats_connection: gnat)

    {_transport_agent, transport} = request_transport(self())
    client = %{client | transport: transport}

    {:ok, worker} =
      Worker.start_link(client, %{"fun" => fn _ctx, _args -> :done end},
        group: "owned-by-application",
        pid: "application-connection-worker"
      )

    execute(worker, "application-owned", 0)
    assert_receive {:fulfilled, "application-owned", 0}, @receive_timeout
    assert :ok = Worker.stop(worker)

    assert Process.alive?(gnat)
    assert {:ok, sid} = Gnat.sub(gnat, self(), "after-stop")
    assert :ok = Gnat.pub(gnat, "after-stop", "payload")
    assert_receive {:msg, %{topic: "after-stop", body: "payload", gnat: ^gnat}}, @receive_timeout
    assert :ok = Gnat.unsub(gnat, sid)

    assert :ok = Client.stop(client)
    assert Process.alive?(gnat)
  end

  test "worker-owned mode rejects an application-owned connection" do
    {:ok, gnat} = FakeGnat.start_link()
    on_exit(fn -> if Process.alive?(gnat), do: GenServer.stop(gnat) end)

    {:ok, client} =
      Client.connect("nats://127.0.0.1:1", "http://unused", nats_connection: gnat)

    assert {:error, {:invalid_connection_ownership, :external}} =
             Worker.start_link(client, %{"fun" => fn _ctx, _args -> :done end},
               own_connection: true
             )

    assert Process.alive?(gnat)
    assert :ok = Client.stop(client)
  end

  test "an application-owned connection that is already gone fails the connect call" do
    connection = spawn(fn -> :ok end)
    ref = Process.monitor(connection)
    assert_receive {:DOWN, ^ref, :process, ^connection, _reason}, @receive_timeout

    assert {:error, :connection_closed} =
             Client.connect("nats://127.0.0.1:1", "http://unused", nats_connection: connection)
  end

  test "stopping a worker that owns its connection closes that connection" do
    {:ok, gnat} = FakeGnat.start_link()
    gnat_monitor = Process.monitor(gnat)

    {:ok, lazy_nats} =
      LazyNats.start_link(nats_url: "nats://unused", connection: gnat, ownership: :owned)

    {_transport_agent, transport} = request_transport(self())

    client = %Client{
      group: "worker-owned",
      origin: "worker-owned",
      http_url: "http://unused",
      lazy_nats: lazy_nats,
      transport: transport,
      nats_ownership: :owned
    }

    {:ok, worker} =
      Worker.start_link(client, %{"fun" => fn _ctx, _args -> :done end},
        group: "worker-owned",
        pid: "worker-owned-connection",
        own_connection: true
      )

    execute(worker, "worker-owned", 0)
    assert_receive {:fulfilled, "worker-owned", 0}, @receive_timeout
    assert :ok = Worker.stop(worker)

    assert_receive {:DOWN, ^gnat_monitor, :process, ^gnat, _reason}, @receive_timeout
    assert wait_until(fn -> not Process.alive?(lazy_nats) end)
  end

  defp start_worker(opts \\ []) do
    owner = self()
    {transport_agent, transport} = request_transport(owner)
    conn = Keyword.get(opts, :conn)
    ownership = Keyword.get(opts, :nats_ownership, :owned)

    {:ok, nats} =
      if conn do
        FakeNats.start_link(owner, conn: conn)
      else
        FakeNats.start_link(owner)
      end

    client = %Client{
      group: "readiness",
      origin: "readiness",
      http_url: "http://unused",
      lazy_nats: nats,
      transport: transport,
      nats_ownership: ownership
    }

    function = Keyword.get(opts, :function, fn _ctx, _args -> :done end)

    worker_opts =
      opts
      |> Keyword.take([:ttl, :max_concurrency, :own_connection])
      |> Keyword.put_new(:group, "readiness")
      |> Keyword.put_new(:pid, "readiness-worker")

    {:ok, worker} = Worker.start_link(client, %{"fun" => function}, worker_opts)

    %{worker: worker, nats: nats, transport_agent: transport_agent}
  end

  defp request_transport(owner) do
    {:ok, agent} = Agent.start_link(fn -> {:up, nil} end)

    transport =
      fn kind, data ->
        case Agent.get(agent, & &1) do
          {:down, _gate} ->
            {:error, {:request_timeout, 100, kind}}

          {:up, gate} ->
            gate_probe(kind, data, gate)
            handle_request(kind, data, owner)
        end
      end

    {agent, transport}
  end

  defp set_transport_mode(agent, mode) do
    Agent.update(agent, fn {_mode, gate} -> {mode, gate} end)
  end

  defp set_probe_gate(agent, gate) do
    Agent.update(agent, fn {mode, _gate} -> {mode, gate} end)
  end

  defp gate_probe("promise.get", %{"id" => id}, gate)
       when id == @readiness_probe_id and is_pid(gate) do
    # Holding the probe open lets the test fire the timer while it is running.
    send(gate, {:probe_started, self()})

    receive do
      :release_probe -> :ok
    after
      10_000 -> :ok
    end
  end

  defp gate_probe(_kind, _data, _gate), do: :ok

  defp handle_request("task.acquire", %{"id" => id, "version" => version}, owner) do
    send(owner, {:acquired, id, version})

    {:ok,
     %{
       data: %{
         task: %{version: version},
         promise: %{id: id, tags: %{"workflow:fn" => "fun"}, param: %{}}
       }
     }}
  end

  defp handle_request("promise.get", _data, _owner) do
    {:error, {404, "promise.get", "not found"}}
  end

  defp handle_request("task.heartbeat", _data, _owner), do: {:ok, %{data: %{}}}

  defp handle_request("task.fulfill", %{"id" => id, "version" => version}, owner) do
    send(owner, {:fulfilled, id, version})
    {:ok, %{data: %{}}}
  end

  defp handle_request("task.release", %{"id" => id, "version" => version}, owner) do
    send(owner, {:released, id, version})
    {:ok, %{data: %{}}}
  end

  defp handle_request("task.suspend", _data, _owner) do
    {:ok, %{head: %{status: 200}, data: %{}}}
  end

  defp handle_request(kind, data, _owner) do
    {:error, {:unexpected_request, kind, data}}
  end

  defp gated_function(owner, finish) do
    fn ctx, _args ->
      task_id = Agent.get(ctx, & &1.task_id)
      send(owner, {:handler_started, task_id, self()})
      finish.(task_id)
    end
  end

  defp execute(worker, id, version) do
    body = Jason.encode!(%{kind: "execute", data: %{task: %{id: id, version: version}}})
    send(worker, {:msg, %{body: body}})
  end

  defp wait_until(fun, timeout \\ @poll_timeout) do
    deadline = System.monotonic_time(:millisecond) + timeout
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
