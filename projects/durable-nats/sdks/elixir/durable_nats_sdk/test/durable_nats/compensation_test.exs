defmodule DurableNats.CompensationTest do
  use ExUnit.Case, async: true

  alias DurableNats.Compensation

  defp client_with(transport) do
    %DurableNats.Client{
      origin: "test",
      transport: transport,
      request_timeout_ms: 100,
      capabilities: %{Compensation.capability() => true}
    }
  end

  defp success_response(overrides) do
    record =
      Map.merge(
        %{
          "version" => 1,
          "id" => "run-1",
          "phase" => "declared",
          "originalFailure" => %{"value" => %{}},
          "actions" => [],
          "interventions" => [],
          "intentDigest" => "digest",
          "createdAt" => 1,
          "updatedAt" => 1,
          "rootState" => "pending"
        },
        Map.get(overrides, "record", %{})
      )

    data =
      %{
        "compensation" => record,
        "promise" => %{
          "id" => "run-1",
          "state" => "pending",
          "param" => %{},
          "value" => %{},
          "tags" => %{},
          "timeoutAt" => 1,
          "createdAt" => 1
        }
      }
      |> Map.merge(Map.delete(overrides, "record"))

    %{data: data}
  end

  test "action and reserved child identities are stable and exclude attempt identity" do
    action_id = Compensation.action_id("run-1", "run-1/0", "release")

    assert action_id ==
             "compensation-action-v1:44850512962a88525867fd5d46ed554cbc79cc118f04cbeda2531b0370ea3b22"

    assert Compensation.action_id("run-1", "run-1/0", "release") == action_id
    refute Compensation.action_id("run-1", "run-1/0", "refund") == action_id
    refute Compensation.action_id("run-1", "run-1/1", "release") == action_id
    refute Compensation.action_id("run-2", "run-1/0", "release") == action_id

    assert Compensation.child_id("run-1", action_id) ==
             "run-1/compensation/156c76b841541a6e4ee05c645a46fcf60a15a711fbef34fc68ebf4eac39c5943"
  end

  test "action validation enforces ids, order, group, and plan bounds" do
    assert Compensation.validate_action_input(%{
             action_id: "release",
             target_child_id: "run/0",
             order: 0,
             group: "cleanup"
           }) == :ok

    assert_raise ArgumentError, fn ->
      Compensation.validate_action_input(%{action_id: "", target_child_id: "run/0"})
    end

    assert_raise ArgumentError, fn ->
      Compensation.validate_action_input(%{
        action_id: String.duplicate("a", 257),
        target_child_id: "run/0"
      })
    end

    assert_raise ArgumentError, fn ->
      Compensation.validate_action_input(%{
        action_id: "release",
        target_child_id: "run/0",
        order: -1
      })
    end

    actions =
      for index <- 1..257 do
        %{action_id: "a#{index}", target_child_id: "run/0"}
      end

    assert_raise ArgumentError, fn -> Compensation.validate_actions(actions) end

    for action_id <- ["a\x7Fb", "a\u0080b", "a\u009Fb"] do
      assert_raise ArgumentError, fn ->
        Compensation.validate_action_input(%{
          action_id: action_id,
          target_child_id: "run/0"
        })
      end
    end

    assert Compensation.validate_action_input(%{
             action_id: "a\u00A0b",
             target_child_id: "run/0"
           }) == :ok
  end

  test "plans keep declaration order, parallel groups, and derived action ids" do
    plan =
      Compensation.plan()
      |> Compensation.add(%{
        action_key: "refund",
        target_child_id: "run-1/0",
        run: "refund_payment"
      })
      |> Compensation.parallel("cleanup", [
        %{action_key: "release", target_child_id: "run-1/1", run: "release_seat"},
        %{action_key: "notify", target_child_id: "run-1/2", run: "notify_guest"}
      ])

    resolved = Compensation.resolve(plan, "run-1")

    assert Enum.map(resolved, & &1.action_key) == ["refund", "release", "notify"]
    assert Enum.map(resolved, & &1.group) == [nil, "cleanup", "cleanup"]
    assert Enum.all?(resolved, &String.starts_with?(&1.action_id, "compensation-action-v1:"))
    assert length(Enum.uniq(Enum.map(resolved, & &1.action_id))) == 3
  end

  test "client reads and operator resolutions use the compensation wire kinds" do
    parent = self()

    transport =
      fn kind, data ->
        send(parent, {:request, kind, data})

        {:ok,
         success_response(%{
           "record" => %{
             "intervention" => %{
               "actionId" => "release",
               "failure" => %{"value" => %{}},
               "allowedResolutions" => ["mark_completed"],
               "status" => "resolved",
               "openedAt" => 1,
               "resolution" => "mark_completed",
               "intentDigest" => "digest"
             }
           }
         })}
      end

    client = client_with(transport)

    assert {:ok, read} = Compensation.get(client, "run-1", transport: transport)
    assert read.compensation.id == "run-1"
    assert read.record == read.compensation
    assert read.promise.id == "run-1"
    assert_receive {:request, "compensation.get", %{"id" => "run-1"}}

    assert {:ok, resolved} =
             Compensation.resolve_compensation(client, "run-1",
               action_id: "release",
               resolution: "mark_completed",
               action_outcome: :completed,
               evidence: "provider confirms the seat is free",
               transport: transport
             )

    assert resolved.action_id == "release"
    assert resolved.action_outcome == "completed"
    assert resolved.intervention.action_id == "release"

    assert_receive {:request, "compensation.resolve", resolve_data}
    assert resolve_data["actionId"] == "release"
    assert resolve_data["actionOutcome"] == "completed"
    assert resolve_data["evidence"] == "provider confirms the seat is free"
  end

  test "resolution refuses an unknown action outcome before sending" do
    transport = fn _kind, _data -> flunk("transport must not be called") end
    client = client_with(transport)

    assert {:error, %ArgumentError{}} =
             Compensation.resolve_compensation(client, "run-1",
               action_id: "release",
               resolution: "mark_completed",
               action_outcome: "unknown",
               transport: transport
             )
  end

  test "begin and action reports validate and encode the wire request" do
    parent = self()

    transport =
      fn kind, data ->
        send(parent, {:request, kind, data})
        {:ok, success_response(%{"created" => true})}
      end

    client = client_with(transport)

    assert {:ok, begun} =
             Compensation.begin(client, "run-1",
               pid: "worker-a",
               version: 1,
               original_failure: %{child_id: "run-1/1", value: %{data: "YmlsbGluZw"}},
               actions: [%{action_id: "release", target_child_id: "run-1/0"}],
               transport: transport
             )

    assert begun.created == true
    assert_receive {:request, "compensation.begin", begin_data}
    assert begin_data["recordVersion"] == 1

    assert begin_data["originalFailure"] == %{
             "childId" => "run-1/1",
             "value" => %{data: "YmlsbGluZw"}
           }

    assert begin_data["actions"] == [%{"actionId" => "release", "targetChildId" => "run-1/0"}]

    assert {:ok, _} =
             Compensation.report_action(client, "run-1",
               pid: "worker-a",
               version: 1,
               action_id: "release",
               outcome: :unknown,
               evidence: "provider timed out",
               transport: transport
             )

    assert_receive {:request, "compensation.action_report", report_data}
    assert report_data["outcome"] == "unknown"
    assert report_data["evidence"] == "provider timed out"
  end

  test "begin refuses an empty action list before any request" do
    transport = fn _kind, _data -> flunk("transport must not be called") end
    client = client_with(transport)

    error =
      assert_raise ArgumentError, fn ->
        Compensation.begin(client, "run-1",
          pid: "worker-a",
          version: 1,
          original_failure: %{child_id: "run-1/1", value: %{data: "YmlsbGluZw"}},
          actions: [],
          transport: transport
        )
      end

    assert error.message ==
             "compensation.begin requires at least one action; with nothing to undo, raise the original failure instead"
  end

  test "documented compensation refusals map to typed errors with retained records" do
    cases = [
      {"not_found", 404, DurableNats.CompensationNotFoundError},
      {"compensation_action_not_found", 404, DurableNats.CompensationActionNotFoundError},
      {"unsupported_compensation_version", 400, DurableNats.UnsupportedCompensationVersionError},
      {"compensation_plan_conflict", 409, DurableNats.CompensationPlanConflictError},
      {"invalid_compensation_plan", 400, DurableNats.InvalidCompensationPlanError},
      {"compensation_action_outcome_conflict", 409,
       DurableNats.CompensationActionOutcomeConflictError},
      {"compensation_open", 409, DurableNats.CompensationOpenError},
      {"compensation_closed", 409, DurableNats.CompensationClosedError},
      {"intervention_conflict", 409, DurableNats.CompensationInterventionConflictError},
      {"resolution_conflict", 409, DurableNats.ResolutionConflictError},
      {"invalid_resolution", 400, DurableNats.InvalidResolutionError},
      {"run_not_pending", 409, DurableNats.CompensationRunNotPendingError},
      {"not_acquired", 409, DurableNats.CompensationNotAcquiredError},
      {"lease_holder_mismatch", 409, DurableNats.CompensationLeaseHolderMismatchError}
    ]

    for {code, status, module} <- cases do
      error =
        DurableNats.Compensation.Error.from_reason(
          {status, "compensation.begin", %{"code" => code}},
          %{},
          "compensation.begin"
        )

      assert %^module{code: ^code, status: ^status} = error
    end

    retained = %{
      "version" => 1,
      "id" => "run-1",
      "phase" => "declared",
      "originalFailure" => %{"value" => %{}},
      "actions" => [],
      "interventions" => [],
      "intentDigest" => "digest",
      "createdAt" => 1,
      "updatedAt" => 1,
      "rootState" => "pending"
    }

    error =
      DurableNats.Compensation.Error.from_reason(
        {409, "compensation.begin",
         %{"code" => "compensation_plan_conflict", "compensation" => retained}},
        %{},
        "compensation.begin"
      )

    assert %DurableNats.CompensationPlanConflictError{} = error
    assert error.record.id == "run-1"
    assert error.compensation.id == "run-1"

    connect =
      DurableNats.Compensation.Error.from_reason(
        {400, "compensation.begin",
         "compensation.begin failed: invalid_compensation_plan: duplicate action"},
        %{},
        "compensation.begin"
      )

    assert %DurableNats.InvalidCompensationPlanError{} = connect

    assert DurableNats.Compensation.Error.from_reason(
             {404, "promise.get", %{"code" => "not_found"}},
             %{},
             "promise.get"
           ) == nil
  end
end
