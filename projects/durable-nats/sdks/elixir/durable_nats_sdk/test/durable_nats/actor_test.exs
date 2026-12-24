defmodule DurableNats.ActorTest do
  use ExUnit.Case, async: true

  alias DurableNats.{ActorClient, ActorWorker, Client, Local, Object, PayloadTooLargeError}
  alias DurableNats.Object.Wire

  @key %{"name" => "counter", "key" => "alice"}
  @claim %{"name" => "counter", "action" => "claim", "method" => "add", "leaseMs" => 1000}

  setup do
    {:ok, local} = Local.start_link()
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)
    actor = Client.actor(client, "counter", "alice")

    counter =
      Object.new(
        name: "counter",
        initial_state: 0,
        handlers: %{"add" => &add/2},
        views: %{"read" => & &1.state}
      )

    %{local: local, client: client, actor: actor, object: Client.object(client, counter, "alice")}
  end

  defp add(ctx, n), do: {ctx.state + n, ctx.state + n}

  defp worker(client, handlers \\ %{"add" => &add/2}) do
    ActorWorker.new(client,
      name: "counter",
      initial_state: 0,
      handlers: handlers,
      lease_ms: 1_000
    )
  end

  defp submit(actor, id, input \\ 1),
    do: ActorClient.submit(actor, "add", input, invocation_id: id)

  defp invoke(client, data), do: Client.raw_request(client, "object.invoke", data)

  test "durable intent and terminal results are retained across clients and transports", %{
    local: local,
    actor: actor
  } do
    assert Local.capability?("object.invoke.v1")
    assert Local.capability?(:object_invoke)
    assert {:error, :invocation_not_found} = ActorClient.get(actor, "id")

    assert {:ok, %{status: :queued, sequence: 1, attempt: 0, max_attempts: 3} = queued} =
             submit(actor, "id", 2)

    client = Local.client(local)
    nats = Client.actor(client, "counter", "alice", transport: :nats)
    assert {:ok, ^queued} = submit(nats, "id", 2)
    assert {:error, :invocation_conflict} = submit(nats, "id", 2.0)

    assert {:error, :invocation_conflict} =
             ActorClient.submit(nats, "sub", 2, invocation_id: "id")

    assert {:error, :invocation_conflict} =
             ActorClient.submit(nats, "add", 2, invocation_id: "id", max_attempts: 2)

    assert {:ok, :idle} = ActorWorker.run_once(worker(Local.client(local, group: "other")))
    assert {:ok, :idle} = ActorWorker.run_once(worker(client, %{"sub" => &add/2}))

    assert {:ok, %{status: :succeeded, attempt: 1, result: 2} = done} =
             ActorWorker.run_once(worker(client))

    assert {:ok, ^done} = ActorClient.get(actor, "id")
    assert {:ok, ^done} = submit(nats, "id", 2)
    assert {:ok, ^done} = ActorClient.cancel(actor, "id")
    assert {:ok, :idle} = ActorWorker.run_once(worker(client))
  end

  test "input uses recursively sorted UTF-8 JSON and normalizes empty headers", %{
    actor: actor,
    client: client
  } do
    input = %{"z" => [%{"z" => "α", "a" => nil}], "a" => false}
    assert {:ok, %{input: ^input}} = submit(actor, "one", input)
    encoded = Base.url_encode64(~s({"a":false,"z":[{"a":null,"z":"α"}]}), padding: false)

    request =
      Map.merge(@key, %{
        "action" => "submit",
        "method" => "add",
        "invocationId" => "one",
        "input" => %{"data" => encoded, "headers" => %{}}
      })

    assert {:ok, %{data: %{"sequence" => 1}}} = invoke(client, request)
  end

  test "retries preserve state and multiple checkpoints at the same FIFO position", %{
    client: client,
    actor: actor,
    object: object
  } do
    assert {:ok, 1} = Object.call(object, "add", 1, command_id: "before")
    assert {:ok, _} = submit(actor, "a", 2)
    assert {:ok, %{sequence: 2}} = submit(actor, "b", 4)

    handler = fn
      %{attempt: 1, state: 1, invocation_id: "a", checkpoint_index: 0} = ctx, 2 ->
        :ok = ActorWorker.checkpoint(ctx, 3, 1)
        :ok = ActorWorker.checkpoint(ctx, 5, %{"count" => 2})
        raise "retry"

      %{attempt: 2, state: 5, invocation_id: "a", checkpoint_index: 2, progress: %{"count" => 2}},
      2 ->
        {5, nil}
    end

    worker = worker(client, %{"add" => handler})

    assert {:ok, %{status: :queued, attempt: 1, sequence: 1, checkpoint_index: 2}} =
             ActorWorker.run_once(worker)

    assert {:ok, 5} = Object.view(object, "read")
    assert {:ok, 1} = Object.call(object, "add", 1, command_id: "before")
    assert {:error, :turn_busy} = Object.call(object, "add", 20)

    assert {:ok, %{status: :succeeded, result: nil, attempt: 2, sequence: 1}} =
             ActorWorker.run_once(worker)

    assert {:ok, %{status: :succeeded, result: 9, sequence: 2}} =
             ActorWorker.run_once(worker(client))

    assert {:ok, 9} = Object.view(object, "read")
  end

  test "active and queued cancellation preserve checkpoints and release only their own position",
       %{client: client, actor: actor, object: object} do
    for id <- ["a", "b", "c"], do: assert({:ok, _} = submit(actor, id))
    observer = self()

    handler = fn ctx, _ ->
      :ok = ActorWorker.checkpoint(ctx, 10, nil)
      send(observer, {:checkpointed, self()})

      receive do
        :continue -> {99, 99}
      after
        5_000 -> raise "test handler timeout"
      end
    end

    task = Task.async(fn -> ActorWorker.run_once(worker(client, %{"add" => handler})) end)
    assert_receive {:checkpointed, pid}, 2_000
    assert {:ok, %{status: :cancelled, attempt: 0}} = ActorClient.cancel(actor, "b")
    assert {:ok, :idle} = ActorWorker.run_once(worker(client))
    assert {:ok, _} = submit(Client.actor(client, "counter", "bob"), "a", 7)
    assert {:ok, %{key: "bob", result: 7}} = ActorWorker.run_once(worker(client))
    assert {:ok, %{status: :cancelled, checkpoint_index: 1}} = ActorClient.cancel(actor, "a")
    send(pid, :continue)
    assert {:error, :turn_lost} = Task.await(task)
    assert {:ok, 10} = Object.view(object, "read")
    assert {:ok, %{sequence: 3, result: 11}} = ActorWorker.run_once(worker(client))
  end

  test "permanent failure, process death and retry limits unblock the next invocation", %{
    actor: actor,
    client: client
  } do
    for id <- ["permanent", "kill", "retry"],
        do:
          assert(
            {:ok, _} = ActorClient.submit(actor, id, nil, invocation_id: id, max_attempts: 2)
          )

    worker =
      worker(client, %{
        "permanent" => fn _, nil -> {:error, :terminal} end,
        "kill" => fn _, nil -> Process.exit(self(), :kill) end,
        "retry" => fn _, nil -> {:error, :retry} end
      })

    assert {:ok, %{status: :failed, attempt: 1}} = ActorWorker.run_once(worker)

    for method <- ["kill", "retry"] do
      assert {:ok, %{method: ^method, status: :queued, attempt: 1}} = ActorWorker.run_once(worker)
      assert {:ok, %{method: ^method, status: :failed, attempt: 2}} = ActorWorker.run_once(worker)
    end

    assert {:ok, :idle} = ActorWorker.run_once(worker)
  end

  test "expired tokens and stale indexes cannot publish, renew or fail", %{
    local: local,
    client: client,
    actor: actor,
    object: object
  } do
    assert {:ok, _} = ActorClient.submit(actor, "add", 2, invocation_id: "a", max_attempts: 2)
    assert {:ok, %{data: %{"turnToken" => token}}} = invoke(client, @claim)
    owner = Map.merge(@key, %{"invocationId" => "a", "turnToken" => token})

    checkpoint =
      Map.merge(owner, %{
        "action" => "checkpoint",
        "checkpointIndex" => 0,
        "state" => Wire.encode(2),
        "progress" => Wire.encode(1)
      })

    assert {:ok, %{data: %{"checkpointIndex" => 1}}} = invoke(client, checkpoint)
    assert {:error, {409, "object.invoke", %{"code" => "turn_lost"}}} = invoke(client, checkpoint)
    Local.advance(local, 1_000)

    complete =
      Map.merge(owner, %{
        "action" => "complete",
        "checkpointIndex" => 1,
        "state" => Wire.encode(3),
        "result" => Wire.encode(3)
      })

    assert {:error, {409, _, _}} = invoke(client, complete)

    assert {:ok, %{data: %{"turnToken" => token2, "attempt" => 2, "checkpointIndex" => 1}}} =
             invoke(client, @claim)

    refute token == token2

    for data <- [
          complete,
          %{checkpoint | "checkpointIndex" => 1},
          Map.merge(owner, %{"action" => "renew", "leaseMs" => 1_000}),
          Map.merge(owner, %{"action" => "fail", "retryable" => false})
        ] do
      assert {:error, {409, "object.invoke", %{"code" => "turn_lost"}}} = invoke(client, data)
    end

    Local.advance(local, 1_000)

    assert {:ok, %{status: :failed, attempt: 2, checkpoint_index: 1}} =
             ActorClient.get(actor, "a")

    assert {:ok, 2} = Object.view(object, "read")
    assert {:ok, 3} = Object.call_exclusive(object, "add", 1)
  end

  test "live waiters and accepted invocations share one FIFO order", %{
    client: client,
    actor: actor,
    object: object
  } do
    turn = fn data ->
      {:ok, %{data: reply}} = Client.raw_request(client, "object.turn", Map.merge(@key, data))
      reply
    end

    acquire = %{"action" => "acquire", "leaseMs" => 1_000}
    enqueue = %{"action" => "enqueue", "leaseMs" => 1_000, "waiterId" => "live"}
    assert %{"turnToken" => token} = turn.(acquire)
    assert {:ok, _} = submit(actor, "a")
    assert %{"position" => 1} = turn.(enqueue)
    assert {:ok, _} = submit(actor, "b")
    assert {:ok, :idle} = ActorWorker.run_once(worker(client))
    assert %{"granted" => true} = turn.(%{"action" => "release", "turnToken" => token})
    assert %{"granted" => false} = turn.(acquire)
    assert %{"position" => 1} = turn.(%{enqueue | "action" => "poll"})
    assert {:error, :turn_busy} = Object.call(object, "add", 10)
    assert {:ok, %{sequence: 1, result: 1}} = ActorWorker.run_once(worker(client))
    assert {:ok, :idle} = ActorWorker.run_once(worker(client))
    assert %{"turnToken" => second} = turn.(%{enqueue | "action" => "poll"})
    assert {:ok, :idle} = ActorWorker.run_once(worker(client))
    assert %{"granted" => true} = turn.(%{"action" => "release", "turnToken" => second})
    assert {:ok, %{sequence: 2, result: 2}} = ActorWorker.run_once(worker(client))
  end

  test "ambiguous checkpoint and completion replies never trigger a second mutation", %{
    local: local,
    client: client,
    actor: actor
  } do
    observer = self()

    handler = fn ctx, n ->
      if ctx.checkpoint_index == 0 do
        :ok = ActorWorker.checkpoint(ctx, n, "saved")
        send(observer, :continued)
      end

      {ctx.state, ctx.state}
    end

    assert {:ok, _} = submit(actor, "a", 3)

    for action <- ["checkpoint", "complete"] do
      transport = fn kind, data ->
        send(observer, {:sent, data["action"]})
        result = client.transport.(kind, data)
        if data["action"] == action, do: {:error, :timeout}, else: result
      end

      assert {:error, :timeout} =
               ActorWorker.run_once(worker(%{client | transport: transport}, %{"add" => handler}))

      assert_received {:sent, "claim"}
      assert_received {:sent, ^action}
      refute_received {:sent, _}
      refute_received :continued
      Local.advance(local, 1_000)
    end

    assert {:ok, %{status: :succeeded, attempt: 2, result: 3}} = submit(actor, "a", 3)
    assert {:ok, :idle} = ActorWorker.run_once(worker(client))
  end

  test "continuous workers renew blocked handlers, stop interrupts them and expiry recovers", %{
    actor: actor,
    client: client,
    local: local
  } do
    observer = self()

    handler = fn _, _ ->
      send(observer, {:entered, self()})
      Process.sleep(:infinity)
    end

    transport = fn kind, data ->
      reply = client.transport.(kind, data)
      if data["action"] == "renew", do: send(observer, :renewed)
      reply
    end

    assert {:ok, pid} =
             ActorWorker.start_link(worker(%{client | transport: transport}, %{"add" => handler}))

    assert {:ok, _} = submit(actor, "a")
    assert_receive {:entered, handler_pid}, 2_000
    monitor = Process.monitor(handler_pid)
    Local.advance(local, 800)
    assert_receive :renewed, 2_000
    Local.advance(local, 500)
    assert {:ok, :idle} = ActorWorker.run_once(worker(client))
    assert :ok = ActorWorker.stop(pid)
    assert_receive {:DOWN, ^monitor, :process, ^handler_pid, _}, 2_000
    Local.advance(local, 1_000)
    assert {:ok, %{status: :succeeded, attempt: 2}} = ActorWorker.run_once(worker(client))
  end

  test "an invalid renewal interrupts the handler before another mutation", %{
    actor: actor,
    client: client,
    local: local
  } do
    observer = self()

    transport = fn kind, data ->
      send(observer, {:sent, data["action"]})
      {:ok, %{data: record}} = client.transport.(kind, data)

      if data["action"] == "renew",
        do: {:ok, %{data: %{record | "attempt" => 2}}},
        else: {:ok, %{data: record}}
    end

    handler = fn _, _ ->
      send(observer, {:entered, self()})
      Process.sleep(:infinity)
    end

    assert {:ok, _} = submit(actor, "a")
    worker = worker(%{client | transport: transport}, %{"add" => handler})
    task = Task.async(fn -> ActorWorker.run_once(worker) end)
    assert_receive {:entered, pid}, 2_000
    monitor = Process.monitor(pid)
    assert {:error, :invalid_object_reply} = Task.await(task)
    assert_receive {:DOWN, ^monitor, :process, ^pid, _}, 2_000
    assert_received {:sent, "claim"}
    assert_received {:sent, "renew"}
    refute_received {:sent, _}
    Local.advance(local, 1_000)
    assert {:ok, %{status: :succeeded, attempt: 2}} = ActorWorker.run_once(worker(client))
  end

  test "payload limits roll back rejected submissions and publications", %{local: local} do
    client = Local.client(%{local | payload_limit: 1_500})
    actor = Client.actor(client, "counter", "alice")
    large = String.duplicate("a", 2_000)
    assert {:error, %PayloadTooLargeError{}} = submit(actor, "a", large)
    assert {:error, :invocation_not_found} = ActorClient.get(actor, "a")
    assert {:ok, %{sequence: 1}} = submit(actor, "a")

    handler = fn ctx, _ ->
      :ok = ActorWorker.checkpoint(ctx, large, 1)
      {1, nil}
    end

    assert {:error, %PayloadTooLargeError{}} =
             ActorWorker.run_once(worker(client, %{"add" => handler}))

    assert {:ok, %{checkpoint_index: 0, status: :running}} = ActorClient.get(actor, "a")
    assert Local.snapshot(local).objects == %{}
  end

  test "invalid arguments and malformed wire values fail before handlers run", %{
    client: client,
    actor: actor
  } do
    protected = %{client | payload_protection: :present}
    assert_raise ArgumentError, fn -> Client.actor(protected, "counter", "alice") end
    assert_raise ArgumentError, fn -> worker(protected) end
    assert_raise ArgumentError, fn -> worker(client, %{}) end
    assert_raise ArgumentError, fn -> worker(client, %{"add" => & &1}) end
    assert_raise ArgumentError, fn -> submit(actor, "") end
    assert_raise ArgumentError, fn -> submit(actor, "id", %{unsupported: true}) end

    assert_raise ArgumentError, fn ->
      ActorClient.submit(actor, "add", 0, invocation_id: "x", max_attempts: 101)
    end

    for request <- [
          Map.put(@claim, "key", "extra"),
          %{@claim | "leaseMs" => 0},
          Map.merge(@key, %{
            "action" => "submit",
            "method" => "add",
            "invocationId" => "id",
            "input" => %{}
          })
        ] do
      assert {:error, {400, _, _}} = invoke(client, request)
    end

    assert {:ok, _} = submit(actor, "a")

    assert {:ok, %{data: record}} =
             invoke(client, Map.merge(@key, %{"action" => "get", "invocationId" => "a"}))

    for invalid <- [
          %{"status" => "idle"},
          Map.put(record, "turnToken", "unexpected"),
          %{record | "input" => 1},
          %{record | "attempt" => 4},
          %{record | "key" => "wrong"},
          Map.put(record, "result", Wire.encode(1))
        ] do
      broken = %{client | transport: fn _, _ -> {:ok, %{data: invalid}} end}
      assert {:error, :invalid_object_reply} = submit(%{actor | client: broken}, "a")
    end
  end

  test "decodes suspended invocations and retained steering and outbox metadata" do
    wire = %{
      "name" => "counter",
      "key" => "alice",
      "invocationId" => "approval",
      "method" => "add",
      "status" => "suspended",
      "sequence" => 1,
      "attempt" => 1,
      "maxAttempts" => 3,
      "checkpointIndex" => 1,
      "input" => Wire.encode(1),
      "progress" => Wire.encode(%{"phase" => "approval"}),
      "resumeValue" => Wire.encode(%{"approved" => true}),
      "waitId" => "approval/1",
      "steering" => [Wire.encode("use-card-on-file")],
      "outbox" => [Wire.encode(%{"messageId" => "m1"})]
    }

    assert {:ok, invocation} = DurableNats.ActorInvocation.decode(wire, %{"action" => "get"})
    assert invocation.status == :suspended
    assert invocation.wait_id == "approval/1"
    assert invocation.resume_value == %{"approved" => true}
    assert invocation.steering == ["use-card-on-file"]
    assert invocation.outbox == [%{"messageId" => "m1"}]
  end

  test "suspension, steering, resume, and durable message intents share FIFO state", %{
    client: client,
    local: local,
    actor: actor,
    object: object
  } do
    assert {:ok, _} = ActorClient.submit(actor, "wait", 3, invocation_id: "wait", max_attempts: 1)
    assert {:ok, _} = submit(actor, "add", 4)

    handler = fn ctx, value ->
      if ctx.progress == nil do
        :ok = ActorWorker.checkpoint(ctx, ctx.state + value, "waiting")
        {:suspend, "approval"}
      else
        assert ctx.steering == [%{"approved" => true}]
        assert ctx.resume_value == true
        {ctx.state, ctx.state}
      end
    end

    worker = worker(client, %{"wait" => handler, "add" => &add/2})

    assert {:ok, %{status: :suspended, wait_id: "approval", checkpoint_index: 1}} =
             ActorWorker.run_once(worker)

    Local.advance(local, 86_400_000)
    assert {:ok, :idle} = ActorWorker.run_once(worker)
    assert {:ok, suspended} = ActorClient.get(actor, "wait")
    assert suspended.status == :suspended
    assert {:ok, _} = ActorClient.steer(actor, "wait", %{"approved" => true})

    assert {:ok, %{status: :queued}} =
             ActorClient.resume(actor, "wait", true, wait_id: "approval")

    assert {:ok, %{status: :succeeded, result: 3, attempt: 1}} = ActorWorker.run_once(worker)
    assert {:ok, %{status: :succeeded, result: 7}} = ActorWorker.run_once(worker)

    assert {:ok, _} = submit(actor, "send", 1)

    assert {:ok, queued} =
             ActorClient.send_intent(actor, "send", "m1", "counter", "bob", %{"ok" => true})

    assert queued.outbox == [
             %{
               "messageId" => "m1",
               "targetName" => "counter",
               "targetKey" => "bob",
               "payload" => %{"ok" => true}
             }
           ]

    assert {:ok, ^queued} =
             ActorClient.send_intent(actor, "send", "m1", "counter", "bob", %{"ok" => true})

    assert {:error, {409, "object.invoke", %{"code" => "message_conflict"}}} =
             ActorClient.send_intent(actor, "send", "m1", "counter", "alice", %{"ok" => true})

    assert {:ok, %{status: :succeeded}} = ActorWorker.run_once(worker(client))

    assert {:ok, %{status: :succeeded}} =
             ActorClient.send_intent(actor, "send", "m2", "counter", "bob", %{"ok" => true})

    assert {:ok, 8} = Object.view(object, "read")
  end

  test "only the current named wait can be resumed", %{client: client, actor: actor} do
    assert {:ok, _} = submit(actor, "a")
    assert {:ok, _} = ActorClient.suspend(actor, "a", "approval")
    assert_raise ArgumentError, fn -> apply(ActorClient, :resume, [actor, "a", "approval"]) end
    assert_raise ArgumentError, fn -> ActorClient.resume(actor, "a", true, []) end
    assert_raise ArgumentError, fn -> ActorClient.resume(actor, "a", wait_id: "") end

    assert_raise ArgumentError, fn ->
      ActorClient.resume(actor, "a", wait_id: "approval", wait_id: "other")
    end

    request = Map.merge(@key, %{"action" => "resume", "invocationId" => "a"})
    assert {:error, {409, _, %{"code" => "not_suspended"}}} = invoke(client, request)

    assert {:error, {409, _, %{"code" => "not_suspended"}}} =
             ActorClient.resume(actor, "a", wait_id: "wrong")

    assert {:ok, %{status: :queued}} = ActorClient.resume(actor, "a", wait_id: "approval")

    assert {:error, {409, _, %{"code" => "not_suspended"}}} =
             ActorClient.resume(actor, "a", wait_id: "approval")

    assert {:ok, _} = ActorClient.suspend(actor, "a", "review")

    assert {:error, {409, _, %{"code" => "not_suspended"}}} =
             ActorClient.resume(actor, "a", wait_id: "approval")

    assert {:ok, %{status: :suspended, wait_id: "review"}} = ActorClient.get(actor, "a")
    assert {:ok, %{status: :cancelled, wait_id: nil}} = ActorClient.cancel(actor, "a")

    assert {:error, {409, _, %{"code" => "not_suspended"}}} =
             ActorClient.resume(actor, "a", wait_id: "review")
  end

  test "suspending a queued follower preserves the head's lease", %{actor: actor, client: client} do
    assert {:ok, _} = submit(actor, "head")
    assert {:ok, _} = submit(actor, "follower")
    assert {:ok, %{data: %{"turnToken" => token}}} = invoke(client, @claim)
    assert {:ok, _} = ActorClient.suspend(actor, "follower", "approval")
    assert {:ok, _} = ActorClient.resume(actor, "follower", true, wait_id: "approval")

    renew =
      Map.merge(@key, %{
        "action" => "renew",
        "invocationId" => "head",
        "turnToken" => token,
        "leaseMs" => 1000
      })

    assert {:ok, %{data: %{"status" => "running"}}} = invoke(client, renew)
  end

  test "a pending approval survives a second wait and a lost lease until checkpoint", %{
    local: local,
    client: client,
    actor: actor
  } do
    assert {:ok, _} = submit(actor, "a")
    assert {:ok, _} = ActorClient.suspend(actor, "a", "approval")
    assert {:ok, _} = ActorClient.resume(actor, "a", nil, wait_id: "approval")
    assert {:ok, _} = ActorClient.suspend(actor, "a", "maintenance")

    assert {:error, {409, _, %{"code" => "resume_pending"}}} =
             ActorClient.resume(actor, "a", false, wait_id: "maintenance")

    assert {:ok, _} = ActorClient.resume(actor, "a", wait_id: "maintenance")

    assert {:ok, %{data: record}} =
             invoke(client, Map.merge(@key, %{"action" => "get", "invocationId" => "a"}))

    refute Map.has_key?(record, "resumeValue")
    value = Wire.encode(nil)
    assert {:ok, %{data: %{"resumeValue" => ^value}}} = invoke(client, @claim)
    Local.advance(local, 1_000)

    assert {:ok, %{data: %{"resumeValue" => ^value, "attempt" => 2, "turnToken" => token}}} =
             invoke(client, @claim)

    checkpoint =
      Map.merge(@key, %{
        "action" => "checkpoint",
        "invocationId" => "a",
        "turnToken" => token,
        "checkpointIndex" => 0,
        "state" => Wire.encode(1),
        "progress" => Wire.encode(1)
      })

    assert {:ok, _} = invoke(client, checkpoint)
    Local.advance(local, 1_000)

    assert {:ok, %{data: %{"attempt" => 3, "checkpointIndex" => 1} = next}} =
             invoke(client, @claim)

    refute Map.has_key?(next, "resumeValue")
  end

  test "child actor calls require a stable invocation ID", %{actor: actor} do
    assert_raise ArgumentError, ~r/actor invocation_id/, fn ->
      ActorClient.call_actor(actor, "counter", "bob", "add", 1)
    end
  end

  test "checkpoint and completion can atomically retain outgoing intents", %{
    client: client,
    actor: actor
  } do
    assert {:ok, _} = ActorClient.submit(actor, "checkpoint", 2, invocation_id: "checkpoint")

    handler = fn ctx, value ->
      :ok =
        ActorWorker.checkpoint(ctx, ctx.state + value, "saved",
          messages: [
            %{
              message_id: "checkpoint-message",
              target_name: "counter",
              target_key: "sink",
              payload: value
            }
          ]
        )

      {ctx.state, "done",
       [
         %{
           message_id: "complete-message",
           target_name: "counter",
           target_key: "sink",
           payload: true
         }
       ]}
    end

    worker = worker(client, %{"checkpoint" => handler})
    assert {:ok, %{status: :succeeded, result: "done"} = done} = ActorWorker.run_once(worker)

    assert done.outbox == [
             %{
               "messageId" => "checkpoint-message",
               "targetName" => "counter",
               "targetKey" => "sink",
               "payload" => 2
             },
             %{
               "messageId" => "complete-message",
               "targetName" => "counter",
               "targetKey" => "sink",
               "payload" => true
             }
           ]
  end

  test "local actor messages dispatch to recipient workers and deduplicate retries", %{
    client: client
  } do
    sender = Client.actor(client, "sender", "source")
    observer = self()

    receiver =
      ActorWorker.new(client,
        name: "receiver",
        initial_state: 0,
        handlers: %{
          "message" => fn ctx, value ->
            send(observer, {:received, ctx.invocation_id, value})
            {ctx.state, value}
          end
        },
        lease_ms: 1_000
      )

    sender_worker =
      ActorWorker.new(client,
        name: "sender",
        initial_state: 0,
        handlers: %{
          "checkpoint" => fn ctx, value ->
            :ok =
              ActorWorker.checkpoint(ctx, ctx.state, "saved",
                messages: [
                  %{
                    message_id: "message-1",
                    target_name: "receiver",
                    target_key: "target",
                    payload: value
                  }
                ]
              )

            {ctx.state, "checkpointed"}
          end
        },
        lease_ms: 1_000
      )

    assert {:ok, _} =
             ActorClient.submit(sender, "checkpoint", %{"value" => 7},
               invocation_id: "checkpoint"
             )

    assert {:ok, %{status: :succeeded}} = ActorWorker.run_once(sender_worker)

    assert {:ok, %{method: "message", invocation_id: "message-1", result: %{"value" => 7}}} =
             ActorWorker.run_once(receiver)

    assert_received {:received, "message-1", %{"value" => 7}}

    retry_worker =
      ActorWorker.new(client,
        name: "sender",
        initial_state: 0,
        handlers: %{
          "retry" => fn ctx, value ->
            :ok = ActorWorker.send_intent(ctx, "message-2", "receiver", "target", value)
            if ctx.attempt == 1, do: raise("retry")
            {ctx.state, "retried"}
          end
        },
        lease_ms: 1_000
      )

    assert {:ok, _} =
             ActorClient.submit(sender, "retry", %{"value" => 8}, invocation_id: "retry")

    assert {:ok, %{status: :queued}} = ActorWorker.run_once(retry_worker)
    assert {:ok, %{status: :succeeded}} = ActorWorker.run_once(retry_worker)

    assert {:ok, %{method: "message", invocation_id: "message-2", result: %{"value" => 8}}} =
             ActorWorker.run_once(receiver)

    assert {:ok, :idle} = ActorWorker.run_once(receiver)
    assert_received {:received, "message-2", %{"value" => 8}}
  end

  test "actor client starts a workflow with a stable ID", %{actor: actor} do
    assert {:ok, promise} = ActorClient.start_workflow(actor, "workflow-from-actor", "workflow")
    assert promise.id == "workflow-from-actor"
  end

  describe "ActorWorker.stop/1" do
    test "returns :ok for a worker that already exited", %{client: client} do
      {:ok, pid} = ActorWorker.start_link(worker(client))
      monitor = Process.monitor(pid)
      GenServer.stop(pid)
      assert_receive {:DOWN, ^monitor, :process, ^pid, _}

      assert :ok = ActorWorker.stop(pid)
      assert :ok = ActorWorker.stop(pid)
    end

    test "returns :ok for a worker that exits with its linked owner", %{client: client} do
      parent = self()

      {owner, owner_monitor} =
        spawn_monitor(fn ->
          {:ok, pid} = ActorWorker.start_link(worker(client))
          send(parent, {:started, pid})
          receive do: (:exit -> exit(:shutdown))
        end)

      assert_receive {:started, pid}
      monitor = Process.monitor(pid)
      send(owner, :exit)
      assert_receive {:DOWN, ^owner_monitor, :process, ^owner, :shutdown}
      assert_receive {:DOWN, ^monitor, :process, ^pid, _}

      assert :ok = ActorWorker.stop(pid)
    end
  end
end
