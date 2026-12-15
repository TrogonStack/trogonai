defmodule DurableNats.PayloadProtectionE2ETest do
  use DurableNats.LiveCase, engine_args: ["--debug"]

  alias DurableNats.{
    AuthenticationFailed,
    Client,
    Codec,
    Compensation,
    Context,
    Handle,
    NatsTransport,
    PayloadProtection,
    RetryPolicy,
    Signals,
    Worker
  }

  alias DurableNats.Protection.KeyEntry

  @sentinel "PROTECTED-SENTINEL-9e71c4"

  setup %{nats_url: nats_url, http_url: http_url} do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "payload-protection-#{suffix}"

    protection =
      PayloadProtection.new(%{
        group => %{
          "current" => "live",
          "keys" => %{
            "live" =>
              KeyEntry.new(%{
                encryptionKey: {:binary, :binary.copy(<<11>>, 32)},
                fingerprintKey: {:binary, :binary.copy(<<12>>, 32)},
                readOnly: false
              })
          }
        }
      })

    {:ok, client} =
      Client.connect(nats_url, http_url,
        group: group,
        payload_protection: protection
      )

    on_exit(fn ->
      try do
        Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    %{client: client, group: group}
  end

  test "protected promise round trip leaves no sentinel in a debug snapshot", %{
    client: client
  } do
    id = "protected-#{:erlang.unique_integer([:positive])}"

    assert {:ok, _} =
             Client.create_promise(client, id,
               param: %{"secret" => @sentinel, "nested" => [@sentinel]}
             )

    assert {:ok, _} =
             Client.resolve_promise(client, id, %{
               "secret" => @sentinel,
               "nested" => [@sentinel]
             })

    assert {:ok, stored} = Client.get_promise(client, id)
    assert stored.param.headers["durable-nats:key-alias"] == "live"
    assert stored.value.headers["durable-nats:key-alias"] == "live"

    opts = Codec.context_opts(client, promise_id: id, field: :param)
    assert Codec.decode(stored.param, opts) == %{"secret" => @sentinel, "nested" => [@sentinel]}

    opts = Codec.context_opts(client, promise_id: id, field: :value, outcome: "resolved")

    assert Codec.decode(stored.value, opts) == %{
             "secret" => @sentinel,
             "nested" => [@sentinel]
           }

    assert {:ok, snapshot} = NatsTransport.request(client, "debug.snap", %{}, 5_000)
    assert_hidden(snapshot.data)
  end

  test "protected signal retry dedupes and receive decodes", %{client: client} do
    inbox = "inbox-#{:erlang.unique_integer([:positive])}"
    payload = %{"secret" => @sentinel}

    assert {:ok, sent} =
             Signals.send(client,
               inbox: inbox,
               signal: "approval",
               message_id: "m-1",
               payload: payload
             )

    refute sent.duplicate

    assert {:ok, retry} =
             Signals.send(client,
               inbox: inbox,
               signal: "approval",
               message_id: "m-1",
               payload: payload
             )

    assert retry.duplicate

    assert {:ok, _bound} =
             Signals.bind(client, inbox: inbox, generation: 1, task_id: "task-live")

    assert {:ok, received} =
             Signals.receive(client,
               inbox: inbox,
               signal: "approval",
               generation: 1,
               cursor: 0
             )

    assert received.message.payload == payload

    assert {:ok, snapshot} = NatsTransport.request(client, "debug.snap", %{}, 5_000)
    assert_hidden(snapshot.data)
  end

  test "a protected signal retry across key rotation returns conflict", %{
    client: client,
    group: group,
    nats_url: nats_url,
    http_url: http_url
  } do
    inbox = "rotation-#{System.unique_integer([:positive])}"
    payload = %{"secret" => @sentinel}

    assert {:ok, _} =
             Signals.send(client,
               inbox: inbox,
               signal: "approval",
               message_id: "m-1",
               payload: payload
             )

    rotated =
      PayloadProtection.new(%{
        group => %{
          "current" => "rotated",
          "keys" => %{
            "live" =>
              KeyEntry.new(%{
                encryptionKey: {:binary, :binary.copy(<<11>>, 32)},
                fingerprintKey: {:binary, :binary.copy(<<12>>, 32)},
                readOnly: true
              }),
            "rotated" =>
              KeyEntry.new(%{
                encryptionKey: {:binary, :binary.copy(<<13>>, 32)},
                fingerprintKey: {:binary, :binary.copy(<<14>>, 32)},
                readOnly: false
              })
          }
        }
      })

    {:ok, rotated_client} =
      Client.connect(nats_url, http_url,
        group: group,
        payload_protection: rotated
      )

    on_exit(fn ->
      try do
        Client.stop(rotated_client)
      catch
        :exit, _ -> :ok
      end
    end)

    assert {:error, {409, "signal.send", %{"code" => "conflict"}}} =
             Signals.send(rotated_client,
               inbox: inbox,
               signal: "approval",
               message_id: "m-1",
               payload: payload
             )
  end

  test "a compensated protected root result reads the original failure", %{
    client: client,
    group: group
  } do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    run_id = "protected-compensation-#{suffix}"
    sentinel = "LIVE-COMP-RESULT-#{suffix}"

    functions = %{
      "workflow" => fn ctx, [%{"seat" => seat}] ->
        reserve_child = Context.next_child_id(ctx)
        {:ok, _} = Context.run(ctx, "reserve", [seat])
        charge_child = Context.next_child_id(ctx)

        case Context.run(ctx, "charge", [seat]) do
          {:ok, receipt} ->
            %{"status" => "booked", "receipt" => receipt}

          {:error, failure} ->
            plan =
              Compensation.plan()
              |> Compensation.add(%{
                action_key: "release",
                target_child_id: reserve_child,
                run: "release",
                args: [seat]
              })

            {:ok, compensation} =
              Context.compensate(ctx, plan,
                failure: failure,
                failure_child_id: charge_child
              )

            %{"status" => "cancelled", "compensation" => compensation.status}
        end
      end,
      "reserve" => {fn _ctx, [seat] -> seat end, retry: RetryPolicy.never()},
      "charge" => {fn _ctx, [_seat] -> raise sentinel end, retry: RetryPolicy.never()},
      "release" => {fn _ctx, [_seat] -> :ok end, retry: RetryPolicy.never()}
    }

    {:ok, worker} =
      Worker.start_link(client, functions,
        group: group,
        pid: "protected-compensation-worker-#{suffix}",
        ttl: 2_000,
        required_capabilities: [Compensation.capability()]
      )

    on_exit(fn ->
      if Process.alive?(worker) do
        try do
          Worker.stop(worker, 2_000)
        catch
          :exit, _ -> :ok
        end
      end
    end)

    assert {:ok, _promise} =
             Client.start_workflow(client, run_id, "workflow", param: [%{"seat" => "12A"}])

    assert {:error, %DurableNats.ChildRejectedError{} = error} =
             Handle.result_value(Handle.new(run_id, client), 30_000)

    assert error.reason["message"] == sentinel

    assert {:ok, result} = Compensation.get(client, run_id)
    original = result.record.original_failure
    assert original.child_id == "#{run_id}/1"

    root_opts =
      Codec.context_opts(client,
        promise_id: run_id,
        field: :value,
        outcome: "rejected"
      )

    assert Codec.decode(original.value, root_opts)["message"] == sentinel

    assert_raise AuthenticationFailed, fn ->
      Codec.decode(
        original.value,
        Codec.context_opts(client,
          promise_id: original.child_id,
          field: :value,
          outcome: "rejected"
        )
      )
    end
  end

  defp assert_hidden(value) do
    rendered = inspect(value)

    forms =
      [
        @sentinel,
        Base.url_encode64(@sentinel, padding: false),
        Base.url_encode64(@sentinel, padding: true),
        Base.encode64(@sentinel)
      ]

    for form <- forms do
      refute String.contains?(rendered, form)
    end
  end
end
