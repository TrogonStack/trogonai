defmodule DurableNats.CompensationContextTest do
  use ExUnit.Case, async: false

  alias DurableNats.{
    Client,
    Codec,
    Compensation,
    Context,
    Local,
    PayloadProtection,
    RetryPolicy
  }

  alias DurableNats.Protection.KeyEntry

  @origin "compensation-test"

  defp key(byte), do: :binary.copy(<<byte>>, 32)
  defp key_material(byte), do: {:binary, key(byte)}

  defp protection do
    PayloadProtection.new(%{
      @origin => %{
        "current" => "k1",
        "keys" => %{
          "k1" =>
            KeyEntry.new(%{
              encryptionKey: key_material(1),
              fingerprintKey: key_material(2),
              readOnly: false
            })
        }
      }
    })
  end

  defp start_local(opts \\ []) do
    {:ok, local} = Local.start()
    on_exit(fn -> Local.stop(local) end)
    {local, Local.client(local, Keyword.merge([group: @origin], opts))}
  end

  defp start_protected_local do
    {:ok, local} = Local.start()
    on_exit(fn -> Local.stop(local) end)
    {local, Local.client(local, group: @origin, payload_protection: protection())}
  end

  defp start_booking(client, id, opts \\ []) do
    Client.start_workflow(
      client,
      id,
      "booking",
      Keyword.merge([param: Codec.encode(["12A"])], opts)
    )
  end

  defp run_all(local, functions, opts \\ []) do
    Local.run_until_idle(local, functions, Keyword.merge([max_runs: 100], opts))
  end

  defp booking_functions(parent, action_calls, action_opts \\ []) do
    %{
      "booking" => fn ctx, [seat] ->
        _reserve_child = Context.next_child_id(ctx)
        {:ok, _} = Context.run(ctx, "reserve", [seat])
        charge_child = Context.next_child_id(ctx)

        case Context.run(ctx, "charge", [seat]) do
          {:ok, receipt} ->
            %{"status" => "booked", "receipt" => receipt}

          {:error, failure} ->
            action =
              Map.merge(
                %{
                  action_key: "release",
                  target_child_id: charge_child,
                  run: "release",
                  args: [seat],
                  evidence: "reservation released"
                },
                Map.new(action_opts)
              )

            plan =
              Compensation.plan()
              |> Compensation.add(action)

            {:ok, compensation} =
              Context.compensate(ctx, plan,
                failure: failure,
                failure_child_id: charge_child
              )

            %{"status" => "cancelled", "compensation" => compensation.status}
        end
      end,
      "reserve" => fn _ctx, [seat] -> seat end,
      "charge" => fn _ctx, [_seat] -> raise "billing failed" end,
      "release" => fn _ctx, [seat] ->
        send(parent, {:action_called, "release", seat})
        Agent.update(action_calls, &["release" | &1])
        :ok
      end
    }
  end

  defp fast_booking_functions(parent, action_calls, action_opts \\ []) do
    booking_functions(parent, action_calls, action_opts)
    |> Map.put("charge", {
      fn _ctx, [_seat] -> raise "billing failed" end,
      retry: RetryPolicy.never()
    })
  end

  defp foreign_protection do
    PayloadProtection.new(%{
      @origin => %{
        "current" => "k2",
        "keys" => %{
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

  defp protected_failure_for(protection, child_id, outcome, failure) do
    Codec.encode_failure(
      failure,
      Codec.context_opts(%{origin: @origin, payload_protection: protection},
        promise_id: child_id,
        field: :value,
        outcome: outcome,
        error_kind: "application"
      )
    )
  end

  defp protected_value_for(protection, child_id, outcome, value) do
    Codec.encode(
      value,
      Codec.context_opts(%{origin: @origin, payload_protection: protection},
        promise_id: child_id,
        field: :value,
        outcome: outcome
      )
    )
  end

  defp seed_compensation_child(client, run_id, target_child_id, action_key, state, value) do
    action_id = Compensation.action_id(run_id, target_child_id, action_key)
    child_id = Compensation.child_id(run_id, action_id)

    param =
      Codec.encode(
        [],
        Codec.context_opts(client, promise_id: child_id, field: :param)
      )

    tags = %{
      "workflow:fn" => "release",
      "workflow:parent" => run_id,
      "workflow:compensation" => "true",
      "workflow:compensation-action" => action_id
    }

    assert {:ok, _promise} =
             Client.raw_request(client, "promise.create", %{
               "id" => child_id,
               "timeoutAt" => System.system_time(:millisecond) + 60_000,
               "param" => param,
               "tags" => tags
             })

    assert {:ok, _promise} =
             Client.raw_request(client, "promise.settle", %{
               "id" => child_id,
               "state" => state,
               "value" => value
             })

    child_id
  end

  defp tamper_ciphertext(value) do
    data = Map.get(value, :data) || Map.get(value, "data")
    raw = Base.url_decode64!(data, padding: false)
    [_, ciphertext] = Regex.run(~r/"ciphertext":"([A-Za-z0-9_-]*)"/, raw)

    replacement =
      if String.starts_with?(ciphertext, "A") do
        "B" <> String.slice(ciphertext, 1, String.length(ciphertext) - 1)
      else
        "A" <> String.slice(ciphertext, 1, String.length(ciphertext) - 1)
      end

    tampered =
      String.replace(
        raw,
        ~s("ciphertext":") <> ciphertext <> ~s("),
        ~s("ciphertext":") <> replacement <> ~s(")
      )

    Map.put(value, :data, Base.url_encode64(tampered, padding: false))
  end

  test "a workflow runs compensation actions and returns the engine result" do
    {local, client} = start_local()
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)
    id = "booking-success"

    assert {:ok, _} = start_booking(client, id)
    assert {:ok, :idle} = run_all(local, booking_functions(parent, action_calls))

    assert_receive {:action_called, "release", "12A"}
    assert Agent.get(action_calls, &Enum.reverse/1) == ["release"]

    assert {:ok, result} = Compensation.get(client, id)
    assert result.record.outcome == "completed"
    assert result.record.original_failure.child_id == "#{id}/1"
    assert Enum.map(result.record.actions, & &1.outcome) == ["completed"]

    assert {:ok, root} = Client.get_promise(client, id)
    assert root.state == "rejected"
  end

  test "the capability gate refuses compensation before any request" do
    client = %Client{origin: "test", capabilities: %{}}

    {:ok, ctx} =
      Context.start_link("run", 1, [], client, "nats://workers.test", capabilities: %{})

    plan =
      Compensation.plan()
      |> Compensation.add(%{
        action_key: "release",
        target_child_id: "run/0",
        run: "release"
      })

    assert {:error, %DurableNats.EngineIncompatibleError{} = error} =
             Context.compensate(ctx, plan, failure: %{})

    assert MapSet.member?(error.missing_capabilities, Compensation.capability())
  end

  test "an empty compensation plan is refused before any request" do
    client = %Client{
      origin: "test",
      transport: fn _kind, _data -> flunk("transport must not be called") end
    }

    {:ok, ctx} =
      Context.start_link("run", 1, [], client, "nats://workers.test", capabilities: %{})

    for plan <- [Compensation.plan(), []] do
      error =
        assert_raise ArgumentError, fn ->
          Context.compensate(ctx, plan, failure: %{})
        end

      assert error.message ==
               "ctx.compensate() requires at least one action; with nothing to undo, raise the original failure instead"
    end
  end

  test "actions run in reverse declaration order" do
    {local, client} = start_local()
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)

    functions =
      Map.merge(booking_functions(parent, action_calls), %{
        "booking" => fn ctx, [seat] ->
          {:ok, _} = Context.run(ctx, "reserve", [seat])
          charge_child = Context.next_child_id(ctx)

          case Context.run(ctx, "charge", [seat]) do
            {:ok, receipt} ->
              %{"status" => "booked", "receipt" => receipt}

            {:error, failure} ->
              plan =
                Compensation.plan()
                |> Compensation.add(%{
                  action_key: "first",
                  target_child_id: charge_child,
                  run: "first_action",
                  args: []
                })
                |> Compensation.add(%{
                  action_key: "second",
                  target_child_id: charge_child,
                  run: "second_action",
                  args: []
                })

              {:ok, compensation} =
                Context.compensate(ctx, plan,
                  failure: failure,
                  failure_child_id: charge_child
                )

              %{"status" => "cancelled", "compensation" => compensation.status}
          end
        end,
        "first_action" => fn _ctx, [] ->
          send(parent, {:action_called, "first"})
          Agent.update(action_calls, &["first" | &1])
          :ok
        end,
        "second_action" => fn _ctx, [] ->
          send(parent, {:action_called, "second"})
          Agent.update(action_calls, &["second" | &1])
          :ok
        end
      })

    id = "booking-order"
    assert {:ok, _} = start_booking(client, id)
    assert {:ok, :idle} = run_all(local, functions)

    assert_receive {:action_called, "second"}
    assert_receive {:action_called, "first"}
    assert Agent.get(action_calls, &Enum.reverse/1) == ["second", "first"]

    assert {:ok, result} = Compensation.get(client, id)
    assert Enum.map(result.record.actions, & &1.order) == [1, 0]
  end

  test "an unknown action outcome waits for operator resolution" do
    {local, client} = start_local()
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)

    functions =
      Map.merge(booking_functions(parent, action_calls), %{
        "release" => fn _ctx, [_seat] ->
          raise %DurableNats.CompensationActionUnknownError{
            message: "provider timed out",
            evidence: "provider outcome could not be read"
          }
        end
      })

    id = "booking-unknown"
    assert {:ok, _} = start_booking(client, id)
    assert {:ok, :idle} = run_all(local, functions)

    assert {:ok, result} = Compensation.get(client, id)
    assert result.record.outcome == nil
    assert result.record.phase == "needs_intervention"
    assert hd(result.record.actions).outcome == "unknown"
    assert result.record.intervention.status == "open"

    assert {:ok, resolved} =
             Compensation.resolve_compensation(client, id,
               action_id: hd(result.record.actions).action_id,
               resolution: "mark_completed",
               action_outcome: :completed,
               evidence: "provider confirms the seat is free"
             )

    assert resolved.record.outcome == "completed"
    assert resolved.action_outcome == "completed"

    assert {:ok, root} = Client.get_promise(client, id)
    assert root.state == "rejected"
  end

  test "an action can override retry and idempotency for its recorded child" do
    {local, client} = start_local()
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)
    {:ok, attempts} = Agent.start_link(fn -> 0 end)

    functions =
      Map.merge(booking_functions(parent, action_calls), %{
        "booking" => fn ctx, [seat] ->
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
                  target_child_id: charge_child,
                  run: "release",
                  args: [seat],
                  retry: RetryPolicy.exponential(max_attempts: 3, base_delay_ms: 0),
                  idempotent: false
                })

              {:ok, compensation} =
                Context.compensate(ctx, plan,
                  failure: failure,
                  failure_child_id: charge_child
                )

              %{"status" => "cancelled", "compensation" => compensation.status}
          end
        end,
        "release" =>
          {fn _ctx, [seat] ->
             attempt = Agent.get_and_update(attempts, &{&1 + 1, &1 + 1})

             if attempt == 1 do
               raise "transient release failure"
             end

             send(parent, {:released_after_retry, seat})
             :ok
           end, retry: RetryPolicy.never()}
      })

    id = "booking-action-policy"
    assert {:ok, _} = start_booking(client, id)
    assert {:ok, :idle} = run_all(local, functions)
    assert_receive {:released_after_retry, "12A"}
    assert Agent.get(attempts, & &1) == 2

    assert {:ok, result} = Compensation.get(client, id)
    assert result.record.outcome == "completed"
    action = hd(result.record.actions)

    assert {:ok, child} = Client.get_promise(client, action.compensation_child_id)
    assert child.tags["workflow:compensation-idempotent"] == "false"
    assert child.tags["workflow:compensation-retry"] =~ "maxAttempts"

    assert Local.snapshot(local).promises
           |> Map.keys()
           |> Enum.any?(&String.starts_with?(&1, "#{action.compensation_child_id}/inflight/"))
  end

  test "protected origins keep compensation failures on the codec path" do
    {:ok, local} = Local.start()
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local, group: @origin, payload_protection: protection())
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)
    id = "booking-protected"

    assert {:ok, _} =
             start_booking(client, id,
               param:
                 Codec.encode(["12A"], Codec.context_opts(client, promise_id: id, field: :param))
             )

    assert {:ok, :idle} =
             run_all(local, booking_functions(parent, action_calls),
               group: @origin,
               payload_protection: protection()
             )

    assert {:ok, result} = Compensation.get(client, id)
    failure_value = result.record.original_failure.value

    assert is_map(failure_value)
    assert Map.has_key?(failure_value, :headers) or Map.has_key?(failure_value, "headers")

    refute inspect(failure_value) =~ "billing failed"

    decoded =
      Codec.decode(
        failure_value,
        Codec.context_opts(client,
          promise_id: id,
          field: :value,
          outcome: "rejected"
        )
      )

    assert decoded["message"] == "billing failed"

    assert_raise DurableNats.AuthenticationFailed, fn ->
      Codec.decode(
        failure_value,
        Codec.context_opts(client,
          promise_id: "#{id}/1",
          field: :value,
          outcome: "rejected"
        )
      )
    end
  end

  test "protected unknown action evidence stays inside the encrypted failure value" do
    {:ok, local} = Local.start()
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local, group: @origin, payload_protection: protection())
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)
    id = "booking-protected-unknown"
    sentinel = "PROTECTED-EVIDENCE-9f27"

    functions =
      Map.merge(booking_functions(parent, action_calls), %{
        "release" => fn _ctx, [_seat] ->
          raise %DurableNats.CompensationActionUnknownError{
            message: "provider timed out",
            evidence: sentinel
          }
        end
      })

    assert {:ok, _} =
             start_booking(client, id,
               param:
                 Codec.encode(
                   ["12A"],
                   Codec.context_opts(client, promise_id: id, field: :param)
                 )
             )

    assert {:ok, :idle} =
             run_all(local, functions,
               group: @origin,
               payload_protection: protection()
             )

    assert {:ok, result} = Compensation.get(client, id)
    action = hd(result.record.actions)
    assert action.outcome == "unknown"
    refute inspect(action.failure.value) =~ sentinel

    headers =
      Map.get(action.failure.value, :headers) ||
        Map.get(action.failure.value, "headers")

    assert headers["workflow:error"] == "application"
    refute Map.has_key?(headers, "workflow:compensation-outcome")
    refute Map.has_key?(headers, "workflow:compensation-evidence")

    decoded =
      Codec.decode(
        action.failure.value,
        Codec.context_opts(client,
          promise_id: action.compensation_child_id,
          field: :value,
          outcome: "rejected"
        )
      )

    assert decoded["name"] == "CompensationActionUnknownError"
    assert decoded["message"] == "provider timed out"

    assert decoded["detail"] == %{
             "compensationOutcome" => "unknown",
             "evidence" => sentinel
           }
  end

  test "an unreadable rejected action child follows the missing-key path" do
    {local, client} = start_protected_local()
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)
    id = "booking-protected-missing-action-key"

    child_id = Compensation.child_id(id, Compensation.action_id(id, "#{id}/1", "release"))

    foreign =
      protected_failure_for(foreign_protection(), child_id, "rejected", %{
        "name" => "ProviderError",
        "message" => "provider timed out"
      })

    seed_compensation_child(client, id, "#{id}/1", "release", "rejected", foreign)

    assert {:ok, _} =
             start_booking(client, id,
               param:
                 Codec.encode(
                   ["12A"],
                   Codec.context_opts(client, promise_id: id, field: :param)
                 )
             )

    assert {:ok, :idle} =
             run_all(local, fast_booking_functions(parent, action_calls),
               group: @origin,
               payload_protection: protection()
             )

    refute_receive {:action_called, "release", "12A"}, 100

    assert {:ok, root} = Client.get_promise(client, id)
    assert root.state == "pending"

    assert {:ok, result} = Compensation.get(client, id)
    assert Enum.all?(result.record.actions, &is_nil(&1.outcome))
  end

  test "an unauthentic rejected action child follows the authentication path" do
    {local, client} = start_protected_local()
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)
    id = "booking-protected-tampered-action"

    child_id = Compensation.child_id(id, Compensation.action_id(id, "#{id}/1", "release"))

    tampered =
      protection()
      |> protected_failure_for(child_id, "rejected", %{
        "name" => "ProviderError",
        "message" => "provider timed out"
      })
      |> tamper_ciphertext()

    seed_compensation_child(client, id, "#{id}/1", "release", "rejected", tampered)

    assert {:ok, _} =
             start_booking(client, id,
               param:
                 Codec.encode(
                   ["12A"],
                   Codec.context_opts(client, promise_id: id, field: :param)
                 )
             )

    assert {:ok, :idle} =
             run_all(local, fast_booking_functions(parent, action_calls),
               group: @origin,
               payload_protection: protection()
             )

    refute_receive {:action_called, "release", "12A"}, 100

    assert {:ok, root} = Client.get_promise(client, id)
    assert root.state == "pending"

    assert {:ok, result} = Compensation.get(client, id)
    assert Enum.all?(result.record.actions, &is_nil(&1.outcome))
  end

  test "a lifecycle settlement is not decoded for an unknown marker" do
    {local, client} = start_protected_local()
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)
    id = "booking-protected-canceled-action"

    child_id = Compensation.child_id(id, Compensation.action_id(id, "#{id}/1", "release"))

    canceled =
      protected_failure_for(protection(), child_id, "rejected", %{
        "name" => "CompensationActionUnknownError",
        "message" => "must not be read",
        "detail" => %{"compensationOutcome" => "unknown"}
      })

    seed_compensation_child(client, id, "#{id}/1", "release", "rejected_canceled", canceled)

    evidence =
      fn observation ->
        send(parent, {:lifecycle_observation, observation})
        "observed"
      end

    assert {:ok, _} =
             start_booking(client, id,
               param:
                 Codec.encode(
                   ["12A"],
                   Codec.context_opts(client, promise_id: id, field: :param)
                 )
             )

    assert {:ok, :idle} =
             run_all(
               local,
               fast_booking_functions(parent, action_calls, evidence: evidence),
               group: @origin,
               payload_protection: protection()
             )

    refute_receive {:action_called, "release", "12A"}, 100
    assert_receive {:lifecycle_observation, %{outcome: "failed", value: nil}}, 1_000

    assert {:ok, result} = Compensation.get(client, id)
    assert Enum.map(result.record.actions, & &1.outcome) == ["failed"]
  end

  test "an empty rejected action Value is failed without a protected read" do
    {local, client} = start_protected_local()
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)
    id = "booking-protected-empty-action"

    seed_compensation_child(client, id, "#{id}/1", "release", "rejected", %{})

    assert {:ok, _} =
             start_booking(client, id,
               param:
                 Codec.encode(
                   ["12A"],
                   Codec.context_opts(client, promise_id: id, field: :param)
                 )
             )

    assert {:ok, :idle} =
             run_all(local, fast_booking_functions(parent, action_calls),
               group: @origin,
               payload_protection: protection()
             )

    refute_receive {:action_called, "release", "12A"}, 100

    assert {:ok, result} = Compensation.get(client, id)
    assert Enum.map(result.record.actions, & &1.outcome) == ["failed"]
  end

  test "a resolved action child is completed without reading its marker" do
    {local, client} = start_protected_local()
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)
    id = "booking-protected-resolved-missing-key"

    child_id = Compensation.child_id(id, Compensation.action_id(id, "#{id}/1", "release"))

    resolved =
      protected_value_for(foreign_protection(), child_id, "resolved", %{
        "status" => "released"
      })

    seed_compensation_child(client, id, "#{id}/1", "release", "resolved", resolved)

    assert {:ok, _} =
             start_booking(client, id,
               param:
                 Codec.encode(
                   ["12A"],
                   Codec.context_opts(client, promise_id: id, field: :param)
                 )
             )

    assert {:ok, :idle} =
             run_all(local, fast_booking_functions(parent, action_calls),
               group: @origin,
               payload_protection: protection()
             )

    refute_receive {:action_called, "release", "12A"}, 100

    assert {:ok, result} = Compensation.get(client, id)
    assert Enum.map(result.record.actions, & &1.outcome) == ["completed"]
  end

  test "an evidence callback cannot hide a protected read failure" do
    {local, client} = start_protected_local()
    parent = self()
    {:ok, action_calls} = Agent.start_link(fn -> [] end)
    id = "booking-protected-resolved-evidence-read"

    child_id = Compensation.child_id(id, Compensation.action_id(id, "#{id}/1", "release"))

    resolved =
      protected_value_for(foreign_protection(), child_id, "resolved", %{
        "status" => "released"
      })

    seed_compensation_child(client, id, "#{id}/1", "release", "resolved", resolved)

    evidence =
      fn observation ->
        send(parent, {:evidence_observation, observation})
        "observed"
      end

    assert {:ok, _} =
             start_booking(client, id,
               param:
                 Codec.encode(
                   ["12A"],
                   Codec.context_opts(client, promise_id: id, field: :param)
                 )
             )

    assert {:ok, :idle} =
             run_all(
               local,
               fast_booking_functions(parent, action_calls, evidence: evidence),
               group: @origin,
               payload_protection: protection()
             )

    refute_receive {:action_called, "release", "12A"}, 100
    refute_receive {:evidence_observation, _observation}, 100

    assert {:ok, root} = Client.get_promise(client, id)
    assert root.state == "pending"

    assert {:ok, result} = Compensation.get(client, id)
    assert Enum.all?(result.record.actions, &is_nil(&1.outcome))
  end
end
