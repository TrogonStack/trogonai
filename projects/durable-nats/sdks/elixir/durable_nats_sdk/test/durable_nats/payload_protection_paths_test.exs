defmodule DurableNats.PayloadProtectionPathsTest.SurfaceError do
  @moduledoc false
  defexception [:message, :cause]
end

defmodule DurableNats.PayloadProtectionPathsTest do
  use ExUnit.Case, async: false

  import ExUnit.CaptureLog

  alias DurableNats.{
    Client,
    Codec,
    Context,
    Handle,
    Local,
    PayloadProtection,
    Replay,
    RetryPolicy,
    Signals
  }

  alias DurableNats.Protection.KeyEntry

  @origin "orders"
  @sentinel "PROTECTED-SENTINEL-7f3a9c"

  defp key(byte), do: :binary.copy(<<byte>>, 32)
  defp key_material(byte), do: {:binary, key(byte)}

  defp config(current \\ "k2", failure_stacks \\ false) do
    PayloadProtection.new(%{
      :failure_stacks => failure_stacks,
      @origin => %{
        "current" => current,
        "keys" => %{
          "k1" =>
            KeyEntry.new(%{
              encryptionKey: key_material(1),
              fingerprintKey: key_material(2),
              readOnly: true
            }),
          "k2" =>
            KeyEntry.new(%{
              encryptionKey: key_material(3),
              fingerprintKey: key_material(4),
              readOnly: false
            })
        }
      }
    })
  end

  defp start_local(protection \\ config()) do
    {:ok, local} = Local.start()
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local, group: @origin, payload_protection: protection)
    {local, client}
  end

  defp decode(client, id, field, value, outcome \\ nil) do
    Codec.decode(
      value,
      Codec.context_opts(client,
        promise_id: id,
        field: field,
        outcome: outcome
      )
    )
  end

  defp assert_hidden(value, sentinel \\ @sentinel) do
    rendered = inspect(value) <> safe_json(value)

    forms =
      [
        sentinel,
        Base.url_encode64(sentinel, padding: false),
        Base.url_encode64(sentinel, padding: true),
        Base.encode64(sentinel)
      ]

    for form <- forms do
      refute String.contains?(rendered, form)
    end
  end

  defp safe_json(value) do
    Jason.encode!(value)
  rescue
    _ -> ""
  end

  test "client promise param, settled value, and structured failure are protected" do
    {_local, client} = start_local()

    assert {:ok, _} =
             Client.create_promise(client, "p", param: %{"token" => @sentinel})

    {:ok, created} = Client.get_promise(client, "p")
    assert created.param.headers["durable-nats:key-alias"] == "k2"
    assert decode(client, "p", :param, created.param) == %{"token" => @sentinel}
    assert_hidden(created.param)

    assert {:ok, _} =
             Client.resolve_promise(client, "p", %{"secret" => [@sentinel]})

    {:ok, resolved} = Client.get_promise(client, "p")
    assert resolved.value.headers["durable-nats:key-alias"] == "k2"

    assert decode(client, "p", :value, resolved.value, "resolved") ==
             %{"secret" => [@sentinel]}

    assert_hidden(resolved.value)

    assert {:ok, _} = Client.create_promise(client, "failure")

    assert {:ok, _} =
             Client.reject_promise(client, "failure", RuntimeError.exception(@sentinel))

    {:ok, rejected} = Client.get_promise(client, "failure")
    assert rejected.value.headers["workflow:error"] == "application"

    assert %{"name" => "RuntimeError", "message" => @sentinel} =
             decode(client, "failure", :value, rejected.value, "rejected")

    assert_hidden(rejected.value)
  end

  test "worker task results, child results, recorded values, and replay are protected" do
    {local, client} = start_local()

    functions = %{
      "child" => fn _ctx, [value] -> %{"echo" => value} end,
      "workflow" => fn ctx, [value] ->
        {:ok, child} = Context.run(ctx, "child", [value])
        stamp = Context.now(ctx)
        %{"child" => child, "stamp" => stamp, "empty" => "", "nil" => nil}
      end
    }

    assert {:ok, _} =
             Client.start_workflow(client, "run", "workflow", param: [@sentinel])

    assert {:ok, :idle} =
             Local.run_until_idle(local, functions,
               group: @origin,
               payload_protection: config()
             )

    {:ok, root} = Client.get_promise(client, "run")
    {:ok, child} = Client.get_promise(client, "run/0")
    {:ok, recorded} = Client.get_promise(client, "run/1")

    assert root.param.headers["durable-nats:key-alias"] == "k2"
    assert root.value.headers["durable-nats:key-alias"] == "k2"
    assert child.param.headers["durable-nats:key-alias"] == "k2"
    assert child.value.headers["durable-nats:key-alias"] == "k2"
    assert recorded.param.headers["durable-nats:key-alias"] == "k2"
    assert recorded.value.headers["durable-nats:key-alias"] == "k2"

    assert String.starts_with?(child.tags["workflow:args"], "v1.k2.")

    fingerprint_opts = Codec.context_opts(client, [])

    assert Codec.verify_fingerprint(child.tags["workflow:args"], [@sentinel], fingerprint_opts)
    refute Codec.verify_fingerprint(child.tags["workflow:args"], ["other"], fingerprint_opts)

    assert decode(client, "run", :param, root.param) == [@sentinel]

    assert %{
             "child" => %{"echo" => @sentinel},
             "empty" => "",
             "nil" => nil
           } = decode(client, "run", :value, root.value, "resolved")

    assert decode(client, "run/0", :param, child.param) == [@sentinel]
    assert decode(client, "run/0", :value, child.value, "resolved") == %{"echo" => @sentinel}
    assert is_number(decode(client, "run/1", :param, recorded.param))
    assert is_number(decode(client, "run/1", :value, recorded.value, "resolved"))

    assert {:ok, decoded_result} = Handle.result_value(Handle.new("run", client), 1_000)
    assert decoded_result["child"] == %{"echo" => @sentinel}

    snapshot = Local.snapshot(local)
    assert_hidden(snapshot)

    redacted =
      Codec.redact(
        root.value,
        Codec.context_opts(client, promise_id: "run", field: :value)
      )

    assert redacted.redacted == true
    assert_hidden(redacted)

    assert {:ok, report} =
             Replay.replay(client, functions, "run",
               payload_protection: config(),
               origin: @origin
             )

    assert {:completed, replayed, true} = report.outcome
    assert replayed["child"] == %{"echo" => @sentinel}
  end

  test "external wait settlements use the protected value path" do
    {_local, client} = start_local()

    assert {:ok, _} =
             Client.resolve_external(client, "approval", %{"token" => @sentinel})

    {:ok, resolved} = Client.get_promise(client, "approval")
    assert resolved.value.headers["durable-nats:key-alias"] == "k2"

    assert decode(client, "approval", :value, resolved.value, "resolved") ==
             %{"token" => @sentinel}

    assert_hidden(resolved.value)

    assert {:ok, _} =
             Client.reject_external(client, "approval-2", RuntimeError.exception(@sentinel))

    {:ok, rejected} = Client.get_promise(client, "approval-2")
    assert rejected.value.headers["workflow:error"] == "application"

    assert %{"name" => "RuntimeError", "message" => @sentinel} =
             decode(client, "approval-2", :value, rejected.value, "rejected")

    assert_hidden(rejected.value)
  end

  test "worker failures are encrypted and do not leak through logs" do
    {local, client} = start_local()

    functions = %{
      "boom" => {fn _ctx, _args -> raise RuntimeError, @sentinel end, retry: RetryPolicy.never()}
    }

    assert {:ok, _} = Client.start_workflow(client, "failure", "boom")

    log =
      capture_log(fn ->
        assert {:ok, :idle} =
                 Local.run_until_idle(local, functions,
                   group: @origin,
                   payload_protection: config()
                 )
      end)

    refute log =~ @sentinel

    {:ok, root} = Client.get_promise(client, "failure")
    assert root.state == "rejected"
    assert root.value.headers["workflow:error"] == "application"

    assert %{"name" => "RuntimeError", "message" => @sentinel} =
             decode(client, "failure", :value, root.value, "rejected")

    assert_hidden(Local.snapshot(local))
  end

  test "protected failure messages, inspect output, and replay reports omit cause and stack" do
    {local, client} = start_local(config("k2", true))
    parent = self()

    cause = %{
      "name" => "CauseError",
      "message" => "cause-#{@sentinel}",
      "stack" => "stack-#{@sentinel}"
    }

    functions = %{
      "child" =>
        {fn _ctx, _args ->
           raise DurableNats.PayloadProtectionPathsTest.SurfaceError,
             message: "outer-failure",
             cause: cause
         end, retry: RetryPolicy.never()},
      "parent" => fn ctx, _args ->
        send(parent, {:child_error, Context.run(ctx, "child", [])})
        "handled"
      end
    }

    assert {:ok, _} = Client.start_workflow(client, "surface", "parent")

    log =
      capture_log(fn ->
        assert {:ok, :idle} =
                 Local.run_until_idle(local, functions,
                   group: @origin,
                   payload_protection: config("k2", true)
                 )
      end)

    refute log =~ "cause-#{@sentinel}"
    refute log =~ "stack-#{@sentinel}"

    assert_receive {:child_error, {:error, %DurableNats.ChildRejectedError{} = error}}
    assert error.reason["message"] == "outer-failure"
    assert error.reason["cause"]["stack"] == "stack-#{@sentinel}"

    message = Exception.message(error)
    assert message =~ "outer-failure"
    refute message =~ "cause-#{@sentinel}"
    refute message =~ "stack-#{@sentinel}"

    inspected = inspect(error)
    refute inspected =~ "cause-#{@sentinel}"
    refute inspected =~ "stack-#{@sentinel}"

    assert_hidden(Local.snapshot(local), "cause-#{@sentinel}")
    assert_hidden(Local.snapshot(local), "stack-#{@sentinel}")

    assert {:ok, report} =
             Replay.replay(client, functions, "surface",
               payload_protection: config("k2", true),
               origin: @origin
             )

    for rendered <- [inspect(report), to_string(report), Jason.encode!(report)] do
      refute rendered =~ @sentinel
      refute rendered =~ "stack-#{@sentinel}"
    end
  end

  test "handle rejection messages and inspect output omit cause and stack" do
    {_local, client} = start_local(config("k2", true))

    reason = %{
      "name" => "HandleError",
      "message" => "handle failure",
      "stack" => "stack-#{@sentinel}",
      "cause" => %{
        "name" => "CauseError",
        "message" => "cause-#{@sentinel}",
        "stack" => "cause-stack-#{@sentinel}"
      }
    }

    assert {:ok, _} = Client.create_promise(client, "handle-failure")
    assert {:ok, _} = Client.reject_promise(client, "handle-failure", reason)

    assert {:error, %DurableNats.ChildRejectedError{} = error} =
             Handle.result_value(Handle.new("handle-failure", client), 1_000)

    message = Exception.message(error)
    assert message =~ "HandleError"
    assert message =~ "handle failure"
    refute message =~ @sentinel
    refute message =~ "cause-stack-#{@sentinel}"

    inspected = inspect(error)
    refute inspected =~ @sentinel
    refute inspected =~ "cause-stack-#{@sentinel}"
  end

  test "a wrong key parks the run without invoking application code" do
    {local, client} = start_local()
    parent = self()

    functions = %{
      "workflow" => fn _ctx, _args ->
        send(parent, :application_invoked)
        :done
      end
    }

    assert {:ok, _} =
             Client.start_workflow(client, "wrong-key", "workflow", param: [@sentinel])

    wrong_keys =
      PayloadProtection.new(%{
        @origin => %{
          "current" => "k2",
          "keys" => %{
            "k2" => %{
              "encryptionKey" => key_material(9),
              "fingerprintKey" => key_material(8),
              "readOnly" => false
            }
          }
        }
      })

    log =
      capture_log(fn ->
        assert {:ok, :idle} =
                 Local.run_until_idle(local, functions,
                   group: @origin,
                   payload_protection: wrong_keys
                 )
      end)

    refute_receive :application_invoked, 100
    refute log =~ @sentinel

    {:ok, root} = Client.get_promise(client, "wrong-key")
    assert root.state == "pending"
  end

  test "signal sends use synthetic nonces and receives decode the binding" do
    {:ok, payloads} = Agent.start_link(fn -> %{} end)
    on_exit(fn -> if Process.alive?(payloads), do: Agent.stop(payloads) end)

    parent = self()
    protection = config()

    transport =
      fn
        "signal.send", data ->
          send(parent, {:signal_send, data["messageId"], data["payload"]})
          Agent.update(payloads, &Map.put(&1, data["messageId"], data["payload"]))

          {:ok,
           %{
             data: %{
               "receipt" => receipt(data, "accepted"),
               "duplicate" => false,
               "activeGeneration" => 1
             }
           }}

        "signal.receive", _data ->
          payload = Agent.get(payloads, &Map.get(&1, "m-1"))

          {:ok,
           %{
             data: %{
               "message" =>
                 receipt(
                   %{"inbox" => "inbox", "signal" => "approval", "messageId" => "m-1"},
                   "delivered"
                 )
                 |> Map.put("payload", payload),
               "waiting" => false,
               "replay" => false,
               "activeGeneration" => 1,
               "compacted" => false
             }
           }}
      end

    client = %Client{
      origin: @origin,
      payload_protection: protection,
      transport: transport
    }

    payload = %{"secret" => @sentinel}

    assert {:ok, _} =
             Signals.send(client,
               inbox: "inbox",
               signal: "approval",
               message_id: "m-1",
               payload: payload
             )

    assert {:ok, _} =
             Signals.send(client,
               inbox: "inbox",
               signal: "approval",
               message_id: "m-1",
               payload: payload
             )

    assert_receive {:signal_send, "m-1", first}
    assert_receive {:signal_send, "m-1", retry}
    assert first == retry
    assert_hidden(first)

    assert {:ok, _} =
             Signals.send(client,
               inbox: "inbox",
               signal: "approval",
               message_id: "m-2",
               payload: payload
             )

    assert_receive {:signal_send, "m-2", other}
    refute other == first

    assert {:ok, received} =
             Signals.receive(client, inbox: "inbox", signal: "approval")

    assert received.message.payload == payload
    assert_hidden(other)
  end

  test "old read-only keys open retained values without rewriting them" do
    old_protection =
      PayloadProtection.new(%{
        @origin => %{
          "current" => "k1",
          "keys" => %{
            "k1" => %{
              "encryptionKey" => key_material(1),
              "fingerprintKey" => key_material(2),
              "readOnly" => false
            }
          }
        }
      })

    {_local, old_client} = start_local(old_protection)

    assert {:ok, _} = Client.create_promise(old_client, "old")

    assert {:ok, _} =
             Client.resolve_promise(old_client, "old", %{"token" => @sentinel})

    {:ok, stored} = Client.get_promise(old_client, "old")
    stored_bytes = stored.value.data

    current = config()
    assert {:ok, _} = Client.resolve_promise(old_client, "old", %{"token" => @sentinel})
    {:ok, after_retry} = Client.get_promise(old_client, "old")
    assert after_retry.value.data == stored_bytes

    reader = %Client{origin: @origin, payload_protection: current}
    assert decode(reader, "old", :value, stored.value, "resolved") == %{"token" => @sentinel}

    old_fingerprint =
      Codec.fingerprint([@sentinel], Codec.context_opts(old_client, []))

    assert Codec.verify_fingerprint(
             old_fingerprint,
             [@sentinel],
             Codec.context_opts(reader, [])
           )
  end

  defp receipt(data, state) do
    %{
      "inbox" => data["inbox"],
      "signal" => data["signal"],
      "messageId" => data["messageId"],
      "sequence" => 1,
      "state" => state,
      "payloadHash" => "hash",
      "acceptedAt" => 123,
      "deliveryCount" => if(state == "delivered", do: 1, else: 0),
      "generation" => 1
    }
  end
end
