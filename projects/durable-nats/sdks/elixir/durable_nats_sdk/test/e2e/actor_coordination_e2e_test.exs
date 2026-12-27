defmodule DurableNats.ActorCoordinationE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.{ActorClient, ActorWorker, Client}

  setup %{nats_url: nats, http_url: http, transport: transport} do
    {:ok, client} =
      Client.connect(nats, http, group: "coord-#{System.unique_integer([:positive])}")

    on_exit(fn -> Client.stop(client) end)
    {:ok, info} = Client.engine_info(client, transport: transport)
    assert ActorClient.coordination_capability() in info.capabilities
    peer = if transport == :nats, do: :connect, else: :nats

    %{
      client: client,
      peer: peer,
      actor: Client.actor(client, "support", "alice", transport: transport)
    }
  end

  for transport <- [:connect, :nats] do
    @tag transport: transport
    test "#{transport} retains the parent position and resumes after the other transport settles a child",
         %{actor: actor, client: client, transport: transport, peer: peer} do
      assert {:ok, %{entries: [], next_sequence: nil}} = ActorClient.inspect(actor)

      assert {:ok, _} =
               ActorClient.submit(actor, "chat", 7, invocation_id: "first", max_attempts: 1)

      assert {:ok, _} = ActorClient.submit(actor, "chat", 7, invocation_id: "second")

      parent =
        worker(client, transport, "support", fn ctx, input ->
          {:ok, child} =
            ActorWorker.call_actor(ctx, "refund", "order", "chat", input, invocation_id: "pay")

          {:ok, settled} = ActorWorker.wait_for_child(ctx, child)
          {ctx.state, settled.result}
        end)

      child = worker(client, peer, "refund", fn ctx, amount -> {ctx.state, amount * 2} end)

      assert {:ok, %{status: :suspended, attempt: 1, child: address}} =
               ActorWorker.run_once(parent)

      assert address == %{name: "refund", key: "order", invocation_id: "pay"}
      assert {:ok, :idle} = ActorWorker.run_once(parent)

      assert {:ok, %{entries: [%{status: :suspended, child: ^address}], next_sequence: 1}} =
               ActorClient.inspect(actor, limit: 1)

      assert {:ok, %{entries: [%{invocation_id: "second", attempt: 0}], next_sequence: nil}} =
               ActorClient.inspect(actor, after_sequence: 1)

      assert {:ok, %{result: 14}} = ActorWorker.run_once(child)

      for id <- ["first", "second"] do
        assert {:ok, %{invocation_id: ^id, result: 14, attempt: 1, child: nil}} =
                 ActorWorker.run_once(parent)
      end

      assert {:ok, :idle} = ActorWorker.run_once(child)
    end

    @tag transport: transport
    test "#{transport} requeues a completion racing an instruction after an empty read",
         %{actor: actor, client: client, transport: transport, peer: peer} do
      sender = Client.actor(client, "support", "alice", transport: peer)

      assert {:ok, _} =
               ActorClient.submit(actor, "chat", nil, invocation_id: "chat", max_attempts: 1)

      initial =
        worker(client, transport, "support", fn ctx, _ ->
          {:ok, []} = ActorWorker.read_steering(ctx)
          {:ok, _} = ActorClient.steer(sender, "chat", "review", instruction_id: "a")
          {42, "raced"}
        end)

      assert {:ok, %{status: :queued, attempt: 1}} = ActorWorker.run_once(initial)

      replacement =
        worker(client, peer, "support", fn ctx, _ ->
          {:ok, [%{instruction: "review", sequence: 1}]} = ActorWorker.read_steering(ctx)
          {ctx.state, ctx.state}
        end)

      assert {:ok, %{status: :succeeded, attempt: 1, result: 0}} =
               ActorWorker.run_once(replacement)

      assert {:ok, %{entries: [%{pending_instructions: 0}]}} = ActorClient.inspect(actor)
    end

    @tag transport: transport
    test "#{transport} rereads the uncommitted steering prefix after worker loss",
         %{actor: actor, client: client, transport: transport, peer: peer} do
      sender = Client.actor(client, "support", "alice", transport: peer)
      assert {:ok, _} = ActorClient.submit(actor, "chat", nil, invocation_id: "chat")

      handler = fn ctx, _ ->
        if ctx.attempt == 1 do
          {:ok, []} = ActorWorker.read_steering(ctx)
          {:ok, _} = ActorClient.steer(sender, "chat", "hold", instruction_id: "a")
          :ok = ActorWorker.steer(ctx, false, instruction_id: "b")
        end

        {:ok,
         [
           %{sequence: 1, instruction_id: "a", instruction: "hold"},
           %{sequence: 2, instruction: false}
         ]} =
          ActorWorker.read_steering(ctx)

        {:ok, []} = ActorWorker.read_steering(ctx)
        if ctx.attempt == 1, do: Process.exit(self(), :kill)
        {:ok, _} = ActorClient.steer(sender, "chat", nil, instruction_id: "c")
        :ok = ActorWorker.checkpoint(ctx, 1, "saved")

        {:ok, [%{instruction_id: "c", sequence: 3, instruction: nil}]} =
          ActorWorker.read_steering(ctx)

        {1, "done"}
      end

      assert {:ok, %{status: :queued, attempt: 1}} =
               ActorWorker.run_once(worker(client, transport, "support", handler))

      assert {:ok, %{entries: [%{pending_instructions: 2, checkpoint_index: 0}]}} =
               ActorClient.inspect(actor)

      assert {:ok, %{status: :succeeded, attempt: 2, result: "done"}} =
               ActorWorker.run_once(worker(client, peer, "support", handler))

      assert {:ok, %{entries: [%{pending_instructions: 0, checkpoint_index: 1}]}} =
               ActorClient.inspect(actor)

      assert {:ok, %{status: :succeeded}} =
               ActorClient.steer(sender, "chat", "hold", instruction_id: "a")

      assert {:error, {409, _, _}} =
               ActorClient.steer(sender, "chat", "other", instruction_id: "a")
    end
  end

  defp worker(client, transport, name, handler) do
    ActorWorker.new(client,
      name: name,
      initial_state: 0,
      handlers: %{"chat" => handler},
      transport: transport
    )
  end
end
