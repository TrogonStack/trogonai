defmodule DurableNats.ChildRejectedErrorTest do
  use ExUnit.Case, async: true

  alias DurableNats.{
    ChildRejectedError,
    Client,
    Codec,
    Context,
    Handle,
    InterruptedError,
    Local,
    Replay,
    RetryPolicy,
    Wire
  }

  @reason %{"code" => "declined", "retryable" => false}

  setup do
    {:ok, local} = Local.start(now_ms: 1_000)
    on_exit(fn -> Local.stop(local) end)
    %{local: local, client: Local.client(local)}
  end

  test "a rejected child returns ChildRejectedError with a decoded reason" do
    preload = [
      promise("wf/0", "rejected", call_tags("charge"), Codec.encode(@reason))
    ]

    {:ok, ctx} = Context.start_link("wf", 1, preload, offline_client(), "nats://w")

    assert {:error, %ChildRejectedError{child_id: "wf/0", state: "rejected", reason: reason}} =
             Context.run(ctx, "charge", [])

    assert reason == @reason
  end

  test "a later attempt reads a settled rejected child as ChildRejectedError", %{
    local: local,
    client: client
  } do
    parent = self()

    functions = %{
      "child" => fn _ctx, _args -> :ok end,
      "parent" => fn ctx, _args ->
        send(parent, {:later_attempt, Context.run(ctx, "child", [])})
        "handled"
      end
    }

    assert {:ok, _root} = Client.start_workflow(client, "later", "parent")
    assert {:ok, %{task_id: "later"}} = Local.run_once(local, functions)
    assert {:ok, _child} = Client.reject_promise(client, "later/0", Codec.encode(@reason))
    assert {:ok, :idle} = Local.run_until_idle(local, functions)

    assert_receive {:later_attempt,
                    {:error,
                     %ChildRejectedError{
                       child_id: "later/0",
                       state: "rejected",
                       reason: reason
                     }}}

    assert reason == @reason
  end

  test "read-only replay returns ChildRejectedError and records the rejected outcome", %{
    client: client
  } do
    assert {:ok, _root} = Client.start_workflow(client, "replay", "wf")

    assert {:ok, _child} =
             Client.create_promise(client, "replay/0",
               tags: call_tags("child"),
               timeout_ms: :infinity
             )

    assert {:ok, _child} = Client.reject_promise(client, "replay/0", Codec.encode(@reason))

    workflow = fn ctx, _args -> Context.run(ctx, "child", []) end

    assert {:ok, report} = Replay.replay(client, %{"wf" => workflow}, "replay")

    assert {:completed,
            {:error,
             %ChildRejectedError{
               child_id: "replay/0",
               state: "rejected",
               reason: reason
             }}, nil} =
             report.outcome

    assert reason == @reason
    assert [%{child_id: "replay/0", kind: :run, outcome: {:rejected, recorded}}] = report.calls
    assert recorded == @reason
  end

  test "the local backend returns ChildRejectedError for a rejected child", %{
    local: local,
    client: client
  } do
    parent = self()

    functions = %{
      "child" => {fn _ctx, _args -> raise "boom" end, retry: RetryPolicy.never()},
      "parent" => fn ctx, _args ->
        send(parent, {:local_child, Context.run(ctx, "child", [])})
        "handled"
      end
    }

    assert {:ok, root} = Client.start_workflow(client, "local-wf", "parent")
    assert {:ok, :idle} = Local.run_until_idle(local, functions)

    assert_receive {:local_child,
                    {:error,
                     %ChildRejectedError{
                       child_id: "local-wf/0",
                       state: "rejected",
                       reason: "boom"
                     }}}

    assert {:ok, settled} = Client.get_workflow(client, root.id)
    assert settled.state == "resolved"
    assert Codec.decode(settled.value) == "handled"
  end

  test "a resolved child still returns its decoded value" do
    value = %{"answer" => 42}

    preload = [
      promise("wf/0", "resolved", call_tags("charge"), Codec.encode(value))
    ]

    {:ok, ctx} = Context.start_link("wf", 1, preload, offline_client(), "nats://w")

    assert {:ok, decoded} = Context.run(ctx, "charge", [])
    assert decoded == value
  end

  test "an interrupted child still returns InterruptedError" do
    value =
      "interrupted"
      |> Codec.encode()
      |> Map.put(:headers, %{"workflow:error" => "interrupted"})

    preload = [promise("wf/0", "rejected", call_tags("charge"), value)]
    {:ok, ctx} = Context.start_link("wf", 1, preload, offline_client(), "nats://w")

    assert {:error, %InterruptedError{child_id: "wf/0"}} = Context.run(ctx, "charge", [])
  end

  test "a settled sleep still returns ok nil" do
    preload = [promise("wf/0", "resolved", timer_tags(), %{})]
    {:ok, ctx} = Context.start_link("wf", 1, preload, offline_client(), "nats://w")

    assert {:ok, nil} = Context.sleep(ctx, 5)
  end

  test "the error message names the child id, settlement state, and inspected reason" do
    for state <- ["rejected", "rejected_timedout", "rejected_canceled"] do
      error = %ChildRejectedError{child_id: "wf/0", state: state, reason: @reason}
      message = Exception.message(error)

      assert message =~ "wf/0"
      assert message =~ state
      assert message =~ inspect(@reason)
    end
  end

  test "handle result_value returns ChildRejectedError for a rejected child" do
    promise =
      Wire.normalize_promise(%{
        "id" => "wf/0",
        "state" => "rejected",
        "param" => %{},
        "value" => Codec.encode(@reason),
        "tags" => %{},
        "timeoutAt" => 0,
        "createdAt" => 0
      })

    client = %Client{
      group: "test",
      origin: "test",
      transport: fn
        "promise.get", _data -> {:ok, %{data: %{promise: promise}}}
        kind, _data -> {:error, {404, kind, "not found"}}
      end
    }

    assert {:error, %ChildRejectedError{child_id: "wf/0", state: "rejected", reason: reason}} =
             Handle.result_value(Handle.new("wf/0", client), 100)

    assert reason == @reason
  end

  test "a timed-out child returns ChildRejectedError with its state", %{
    local: local,
    client: client
  } do
    parent = self()

    functions = %{
      "parent" => fn ctx, _args ->
        send(parent, {:timed_out_child, Context.run(ctx, "child", [])})
        "handled"
      end
    }

    assert {:ok, _root} = Client.start_workflow(client, "timeout-child", "parent")
    assert {:ok, _ran} = Local.run_once(local, functions)
    assert {:ok, ["timeout-child/0"]} = Local.advance(local, 24 * 60 * 60 * 1_000)
    assert {:ok, :idle} = Local.run_until_idle(local, functions)

    assert_receive {:timed_out_child,
                    {:error,
                     %ChildRejectedError{
                       child_id: "timeout-child/0",
                       state: "rejected_timedout",
                       reason: reason
                     }}}

    assert reason == nil
  end

  test "a canceled child returns ChildRejectedError with its state", %{
    local: local,
    client: client
  } do
    parent = self()

    functions = %{
      "parent" => fn ctx, _args ->
        send(parent, {:canceled_child, Context.run(ctx, "child", [])})
        "handled"
      end
    }

    assert {:ok, _root} = Client.start_workflow(client, "cancel-child", "parent")
    assert {:ok, _ran} = Local.run_once(local, functions)

    assert {:ok, %{data: %{promise: %{state: "rejected_canceled"}}}} =
             Client.raw_request(client, "promise.settle", %{
               "id" => "cancel-child/0",
               "state" => "rejected_canceled",
               "value" => Codec.encode(@reason)
             })

    assert {:ok, :idle} = Local.run_until_idle(local, functions)

    assert_receive {:canceled_child,
                    {:error,
                     %ChildRejectedError{
                       child_id: "cancel-child/0",
                       state: "rejected_canceled",
                       reason: reason
                     }}}

    assert reason == @reason
  end

  test "read-only replay returns ChildRejectedError for a timed-out child", %{
    local: local,
    client: client
  } do
    assert {:ok, _root} = Client.start_workflow(client, "replay-timeout", "wf")

    assert {:ok, _child} =
             Client.create_promise(client, "replay-timeout/0",
               tags: call_tags("child"),
               timeout_ms: 5
             )

    assert {:ok, ["replay-timeout/0"]} = Local.advance(local, 5)

    workflow = fn ctx, _args -> Context.run(ctx, "child", []) end

    assert {:ok, report} = Replay.replay(client, %{"wf" => workflow}, "replay-timeout")

    assert {:completed,
            {:error,
             %ChildRejectedError{
               child_id: "replay-timeout/0",
               state: "rejected_timedout",
               reason: reason
             }}, nil} = report.outcome

    assert reason == nil

    assert [%{child_id: "replay-timeout/0", kind: :run, outcome: {:rejected, recorded}}] =
             report.calls

    assert recorded == nil
  end

  test "read-only replay returns ChildRejectedError for a canceled child", %{client: client} do
    assert {:ok, _root} = Client.start_workflow(client, "replay-cancel", "wf")

    assert {:ok, _child} =
             Client.create_promise(client, "replay-cancel/0",
               tags: call_tags("child"),
               timeout_ms: :infinity
             )

    assert {:ok, %{data: %{promise: %{state: "rejected_canceled"}}}} =
             Client.raw_request(client, "promise.settle", %{
               "id" => "replay-cancel/0",
               "state" => "rejected_canceled",
               "value" => Codec.encode(@reason)
             })

    workflow = fn ctx, _args -> Context.run(ctx, "child", []) end

    assert {:ok, report} = Replay.replay(client, %{"wf" => workflow}, "replay-cancel")

    assert {:completed,
            {:error,
             %ChildRejectedError{
               child_id: "replay-cancel/0",
               state: "rejected_canceled",
               reason: reason
             }}, nil} = report.outcome

    assert reason == @reason

    assert [%{child_id: "replay-cancel/0", kind: :run, outcome: {:rejected, recorded}}] =
             report.calls

    assert recorded == @reason
  end

  test "a timer settled by the local clock still returns ok nil", %{
    local: local,
    client: client
  } do
    parent = self()

    functions = %{
      "sleeper" => fn ctx, _args ->
        result = Context.sleep(ctx, 5)
        send(parent, {:sleep_result, result})
        :done
      end
    }

    assert {:ok, _root} = Client.start_workflow(client, "sleep-wf", "sleeper")
    assert {:ok, :idle} = Local.run_until_idle(local, functions)
    assert {:ok, ["sleep-wf/0"]} = Local.advance(local, 5)
    assert {:ok, :idle} = Local.run_until_idle(local, functions)

    assert_receive {:sleep_result, {:ok, nil}}
  end

  test "handle result_value keeps timeout and cancellation tagged tuples" do
    for {state, id, value} <- [
          {"rejected_timedout", "expired", %{}},
          {"rejected_canceled", "canceled", @reason}
        ] do
      promise =
        Wire.normalize_promise(%{
          "id" => id,
          "state" => state,
          "param" => %{},
          "value" => Codec.encode(value),
          "tags" => %{},
          "timeoutAt" => 0,
          "createdAt" => 0
        })

      client = %Client{
        group: "test",
        origin: "test",
        transport: fn
          "promise.get", _data -> {:ok, %{data: %{promise: promise}}}
          kind, _data -> {:error, {404, kind, "not found"}}
        end
      }

      case state do
        "rejected_timedout" ->
          assert {:error, {:timed_out, ^id, ^value}} =
                   Handle.result_value(Handle.new(id, client), 100)

        "rejected_canceled" ->
          assert {:error, {:canceled, ^value}} =
                   Handle.result_value(Handle.new(id, client), 100)
      end
    end
  end

  defp offline_client do
    %Client{
      group: "test",
      origin: "test",
      transport: fn kind, _data -> {:error, {404, kind, "not found"}} end
    }
  end

  defp promise(id, state, tags, value) do
    %{
      "id" => id,
      "state" => state,
      "param" => %{},
      "value" => value,
      "tags" => tags,
      "timeoutAt" => 0,
      "createdAt" => 0
    }
  end

  defp call_tags(name), do: %{"workflow:fn" => name}
  defp timer_tags, do: %{"workflow:timer" => "true"}
end
