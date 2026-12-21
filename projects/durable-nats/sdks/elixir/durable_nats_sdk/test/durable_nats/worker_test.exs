defmodule DurableNats.WorkerTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Codec, Context}

  describe "worker routing" do
    test "worker traffic stays outside the engine's request stream space" do
      assert DurableNats.Client.worker_subject("grp") == "workers.grp"
      assert DurableNats.Client.worker_address("grp") == "nats://workers.grp"
    end
  end

  describe "Codec" do
    test "encode/decode round-trip for a list" do
      value = [1, "two", 3]
      assert Codec.decode(Codec.encode(value)) == value
    end

    test "encode nil returns empty map" do
      assert Codec.encode(nil) == %{}
    end

    test "decode empty map returns nil" do
      assert Codec.decode(%{}) == nil
    end

    test "decode map with atom key" do
      encoded = Codec.encode("hello")
      assert Codec.decode(encoded) == "hello"
    end

    test "decode map with string key" do
      encoded = Codec.encode(42)
      # Convert atom keys to string keys
      string_keyed = %{"data" => encoded.data}
      assert Codec.decode(string_keyed) == 42
    end

    test "encode/decode map" do
      value = %{"a" => 1, "b" => [2, 3]}
      assert Codec.decode(Codec.encode(value)) == value
    end

    test "malformed function arguments reject the task instead of crashing the worker" do
      parent = self()

      client = %DurableNats.Client{
        group: "default",
        origin: "default",
        transport: fn kind, data ->
          send(parent, {kind, data})
          {:ok, %{data: %{}}}
        end
      }

      state = %{
        client: client,
        functions: %{"wf" => {fn _ctx, _args -> :unused end, []}},
        attempts: DurableNats.Attempts.new(),
        worker_address: "nats://workers.default"
      }

      promise = %{
        id: "wf",
        tags: %{"workflow:fn" => "wf"},
        param: %{"data" => "not-base64"}
      }

      assert {:ok, _} = DurableNats.Worker.run_function("wf", 1, promise, [], state)
      assert_receive {"task.fulfill", %{"id" => "wf", "version" => 1, "action" => action}}
      assert action["data"]["state"] == "rejected"
    end
  end

  describe "child ID sequencing" do
    test "child IDs increment from 0" do
      # Use a stub client that captures requests
      stub_client = make_stub_client()

      {:ok, ctx} = Context.start_link("wf-abc", 1, [], stub_client, "nats://workers.default")

      # Manually advance the seq counter and check child IDs
      {child0, _state0} =
        Agent.get_and_update(ctx, fn s ->
          child_id = "#{s.task_id}/#{s.seq}"
          {{child_id, s}, %{s | seq: s.seq + 1}}
        end)

      {child1, _state1} =
        Agent.get_and_update(ctx, fn s ->
          child_id = "#{s.task_id}/#{s.seq}"
          {{child_id, s}, %{s | seq: s.seq + 1}}
        end)

      {child2, _state2} =
        Agent.get_and_update(ctx, fn s ->
          child_id = "#{s.task_id}/#{s.seq}"
          {{child_id, s}, %{s | seq: s.seq + 1}}
        end)

      Agent.stop(ctx)

      assert child0 == "wf-abc/0"
      assert child1 == "wf-abc/1"
      assert child2 == "wf-abc/2"
    end
  end

  describe "Context.run" do
    test "returns cached value without calling fence when child is in preload" do
      encoded_value = Codec.encode(42)

      preload = [
        %{
          "id" => "wf-abc/0",
          "state" => "resolved",
          "value" => encoded_value,
          "param" => %{},
          "tags" => %{},
          "timeoutAt" => 0,
          "createdAt" => 0
        }
      ]

      stub_client = make_stub_client()
      {:ok, ctx} = Context.start_link("wf-abc", 1, preload, stub_client, "nats://workers.test")

      result = Context.run(ctx, "step_a", [])
      Agent.stop(ctx)

      assert result == {:ok, 42}
    end

    test "raises SuspendError on cache miss" do
      stub_client = make_stub_client()
      {:ok, ctx} = Context.start_link("wf-abc", 1, [], stub_client, "nats://workers.test")

      assert_raise DurableNats.SuspendError, fn ->
        Context.run(ctx, "step_a", [1, 2])
      end

      Agent.stop(ctx)
    end

    test "seq increments correctly across multiple cache hits" do
      encoded_a = Codec.encode("result_a")
      encoded_b = Codec.encode("result_b")

      preload = [
        %{
          "id" => "wf-abc/0",
          "state" => "resolved",
          "value" => encoded_a,
          "param" => %{},
          "tags" => %{},
          "timeoutAt" => 0,
          "createdAt" => 0
        },
        %{
          "id" => "wf-abc/1",
          "state" => "resolved",
          "value" => encoded_b,
          "param" => %{},
          "tags" => %{},
          "timeoutAt" => 0,
          "createdAt" => 0
        }
      ]

      stub_client = make_stub_client()
      {:ok, ctx} = Context.start_link("wf-abc", 1, preload, stub_client, "nats://workers.test")

      assert {:ok, "result_a"} = Context.run(ctx, "step_a", [])
      assert {:ok, "result_b"} = Context.run(ctx, "step_b", [])
      Agent.stop(ctx)
    end
  end

  describe "Context.sleep" do
    test "raises SuspendError on cache miss" do
      stub_client = make_stub_client()
      {:ok, ctx} = Context.start_link("wf-abc", 1, [], stub_client, "nats://workers.test")

      assert_raise DurableNats.SuspendError, fn ->
        Context.sleep(ctx, 500)
      end

      Agent.stop(ctx)
    end

    test "returns {:ok, nil} when child is in preload" do
      preload = [
        %{
          "id" => "wf-abc/0",
          "state" => "resolved",
          "value" => %{},
          "param" => %{},
          "tags" => %{},
          "timeoutAt" => 0,
          "createdAt" => 0
        }
      ]

      stub_client = make_stub_client()
      {:ok, ctx} = Context.start_link("wf-abc", 1, preload, stub_client, "nats://workers.test")

      assert {:ok, nil} = Context.sleep(ctx, 500)
      Agent.stop(ctx)
    end
  end

  describe "SuspendError" do
    test "message includes child_id" do
      err = %DurableNats.SuspendError{child_id: "wf-abc/0"}
      assert Exception.message(err) == "suspend awaiting wf-abc/0"
    end
  end

  defp make_stub_client do
    %DurableNats.Client{
      group: "default",
      origin: "default",
      transport: fn _kind, _data -> {:ok, %{data: %{}}} end
    }
  end
end
