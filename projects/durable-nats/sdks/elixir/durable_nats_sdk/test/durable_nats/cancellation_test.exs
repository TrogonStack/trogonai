defmodule DurableNats.CancellationTest do
  use ExUnit.Case, async: true

  alias DurableNats.{
    AckConflictError,
    CancelIdConflictError,
    Cancellation,
    CancellationNotFoundError,
    CancelNotAcquiredError,
    Client,
    LeaseHolderMismatchError,
    ParentCanceledError,
    ReconcileConflictError,
    UnsupportedReasonVersionError
  }

  @vectors Path.expand("../../../../../conformance/wire_vectors.json", __DIR__)
           |> File.read!()
           |> Jason.decode!()

  defp success_response do
    %{
      data: %{
        "cancellation" => %{
          "id" => "run",
          "cancelId" => "cancel-1",
          "rootId" => "run",
          "rootCancelId" => "cancel-1",
          "stage" => "accepted",
          "winner" => "canceled",
          "reason" => %{"version" => 1, "code" => "stop", "detail" => ""},
          "effect" => %{"certainty" => "none"},
          "rootState" => "rejected_canceled"
        },
        "promise" => %{
          "id" => "run",
          "state" => "rejected_canceled",
          "param" => %{},
          "value" => %{},
          "tags" => %{},
          "timeoutAt" => 0,
          "createdAt" => 0
        },
        "created" => true
      }
    }
  end

  defp client_with(transport) do
    %Client{origin: "test", transport: transport, request_timeout_ms: 100}
  end

  defp request_transport(parent, response_fun) when is_function(response_fun, 0) do
    fn kind, data ->
      send(parent, {:cancellation_request, kind, data})
      response_fun.()
    end
  end

  test "cancel request is encoded with reason version 1 and a generated cancel id" do
    parent = self()
    response = fn -> {:ok, success_response()} end

    assert {:ok, result} =
             Cancellation.request(
               client_with(request_transport(parent, response)),
               "run",
               "stop",
               detail: "because",
               requester: "alice"
             )

    assert result.cancellation.cancel_id == "cancel-1"
    assert result.promise.state == "rejected_canceled"
    assert result.created == true

    assert_receive {:cancellation_request, "cancel.request", data}
    assert data["id"] == "run"
    assert data["reason"] == %{"version" => 1, "code" => "stop", "detail" => "because"}
    assert data["requester"] == "alice"
    assert is_binary(data["cancelId"])
    assert byte_size(data["cancelId"]) == 32
  end

  test "a generated cancel id is reused across transport retries of one call" do
    parent = self()
    {:ok, calls} = Agent.start_link(fn -> [] end)

    transport =
      fn kind, data ->
        send(parent, {:cancellation_request, kind, data})
        Agent.update(calls, &[data | &1])
        count = Agent.get(calls, &length/1)

        if count < 3 do
          {:error, :timeout}
        else
          {:ok, success_response()}
        end
      end

    assert {:ok, _result} = Cancellation.request(client_with(transport), "run", "stop")
    assert_receive {:cancellation_request, "cancel.request", first}
    assert_receive {:cancellation_request, "cancel.request", second}
    assert_receive {:cancellation_request, "cancel.request", third}

    assert first["cancelId"] == second["cancelId"]
    assert second["cancelId"] == third["cancelId"]
    assert first["reason"] == second["reason"]
    assert second["reason"] == third["reason"]
  end

  test "read and reconcile use their own request kinds and response shapes" do
    parent = self()
    response = fn -> {:ok, success_response()} end
    client = client_with(request_transport(parent, response))

    assert {:ok, read} = Cancellation.get(client, "run")
    assert read.created == nil
    assert_receive {:cancellation_request, "cancel.get", %{"id" => "run"}}

    assert {:ok, reconciled} =
             Cancellation.reconcile(client, "run", "effect_reverted", "provider refunded")

    assert reconciled.created == nil

    assert_receive {:cancellation_request, "cancel.reconcile", reconcile_data}

    assert reconcile_data == %{
             "id" => "run",
             "outcome" => "effect_reverted",
             "evidence" => "provider refunded"
           }

    assert {:error, {:invalid_reconcile_outcome, "other"}} =
             Cancellation.reconcile(client, "run", "other", "")
  end

  test "cancel client operations use the same implementation" do
    parent = self()
    response = fn -> {:ok, success_response()} end
    client = client_with(request_transport(parent, response))

    assert {:ok, _} = Client.cancel_run(client, "run", "stop")
    assert_receive {:cancellation_request, "cancel.request", _}

    assert {:ok, _} = Client.get_cancellation(client, "run")
    assert_receive {:cancellation_request, "cancel.get", _}

    assert {:ok, _} = Client.reconcile_cancellation(client, "run", "no_effect", "none")
    assert_receive {:cancellation_request, "cancel.reconcile", _}
  end

  test "every documented refusal maps to a typed cancellation error" do
    cases = [
      {"not_found", 404, CancellationNotFoundError},
      {"unsupported_reason_version", 400, UnsupportedReasonVersionError},
      {"cancel_id_conflict", 409, CancelIdConflictError},
      {"not_acquired", 409, CancelNotAcquiredError},
      {"lease_holder_mismatch", 409, LeaseHolderMismatchError},
      {"ack_conflict", 409, AckConflictError},
      {"reconcile_conflict", 409, ReconcileConflictError}
    ]

    for {code, status, module} <- cases do
      error =
        DurableNats.Cancellation.Error.from_reason(
          {status, "cancel.request", %{"code" => code}},
          %{}
        )

      assert %^module{code: ^code} = error
    end

    assert DurableNats.Cancellation.Error.from_reason(
             {404, "promise.get", %{"code" => "not_found"}},
             %{}
           ) == nil
  end

  test "a conflict error carries the retained record" do
    retained = %{
      "id" => "run",
      "cancelId" => "first",
      "rootId" => "run",
      "rootCancelId" => "first",
      "stage" => "accepted",
      "winner" => "canceled",
      "reason" => %{"version" => 1, "code" => "first", "detail" => ""},
      "effect" => %{"certainty" => "none"}
    }

    error =
      DurableNats.Cancellation.Error.from_reason(
        {409, "cancel.request", %{"code" => "cancel_id_conflict", "cancellation" => retained}},
        %{}
      )

    assert %CancelIdConflictError{} = error
    assert error.record.cancel_id == "first"
    assert error.cancellation.cancel_id == "first"
  end

  test "parent_canceled is typed and names the parent from tags or a marker id" do
    tagged =
      DurableNats.Cancellation.Error.parent_canceled(
        {409, "promise.create", "promise.create failed: parent_canceled: parent run is canceled"},
        %{"id" => "run.0", "tags" => %{"workflow:parent" => "run"}}
      )

    assert %ParentCanceledError{parent_id: "run"} = tagged

    marker =
      DurableNats.Cancellation.Error.parent_canceled(
        {409, "promise.create", %{"code" => "parent_canceled"}},
        %{"id" => "run/inflight/0", "tags" => %{}}
      )

    assert %ParentCanceledError{parent_id: "run"} = marker

    fenced =
      DurableNats.Cancellation.Error.parent_canceled(
        {409, "promise.create", "promise.create failed: conflict"},
        %{"id" => "run.0", "tags" => %{"workflow:parent" => "run"}}
      )

    assert %ParentCanceledError{parent_id: "run"} = fenced
  end

  test "cancel wire vectors are encoded exactly" do
    for vector <- @vectors["cancelVectors"],
        %{"kind" => kind, "data" => expected} <- vector["steps"],
        String.starts_with?(kind, "cancel.") do
      if kind == "cancel.request" and expected["reason"]["version"] != 1 do
        assert Cancellation.reason_version() == 1
      else
        {:ok, captured} = Agent.start_link(fn -> nil end)

        transport =
          fn ^kind, data ->
            Agent.update(captured, fn _ -> data end)
            {:ok, success_response()}
          end

        opts = [transport: transport]

        result =
          case kind do
            "cancel.request" ->
              request_opts =
                opts
                |> Keyword.put(:cancel_id, expected["cancelId"])
                |> Keyword.put(:detail, expected["reason"]["detail"])

              request_opts =
                case expected["requester"] do
                  nil -> request_opts
                  requester -> Keyword.put(request_opts, :requester, requester)
                end

              Cancellation.request(
                client_with(transport),
                expected["id"],
                expected["reason"]["code"],
                request_opts
              )

            "cancel.get" ->
              Cancellation.get(client_with(transport), expected["id"], opts)

            "cancel.ack" ->
              Cancellation.ack(
                client_with(transport),
                expected["id"],
                expected["pid"],
                expected["version"],
                expected["effect"],
                expected["cleanup"],
                opts
              )

            "cancel.reconcile" ->
              Cancellation.reconcile(
                client_with(transport),
                expected["id"],
                expected["outcome"],
                expected["evidence"],
                opts
              )
          end

        assert {:ok, _} = result

        assert Agent.get(captured, & &1) == expected
        Agent.stop(captured)
      end
    end
  end

  test "heartbeat cancellations are normalized for worker observation" do
    [notice] =
      Cancellation.notices(%{
        "cancellations" => [
          %{
            "id" => "run",
            "cancelId" => "cancel-1",
            "stage" => "worker_observed",
            "reason" => %{"version" => 1, "code" => "stop", "detail" => ""},
            "lease" => %{"pid" => "worker", "version" => 1},
            "effect" => %{"certainty" => "unknown"},
            "acceptedAt" => 1
          }
        ]
      })

    assert notice.id == "run"
    assert notice.cancel_id == "cancel-1"
    assert notice.lease.pid == "worker"
    assert notice.lease.version == 1
    assert notice.reason.code == "stop"
  end
end
