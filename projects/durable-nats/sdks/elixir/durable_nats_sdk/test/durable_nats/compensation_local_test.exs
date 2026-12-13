defmodule DurableNats.CompensationLocalTest do
  use ExUnit.Case, async: true

  alias DurableNats.Local

  @now 1_700_000_000_000

  defp call(local, kind, data) do
    case Local.request(local, kind, data) do
      {:ok, %{data: response}} -> {200, response}
      {:error, {status, _kind, response}} -> {status, response}
      {:error, reason} -> {500, %{"error" => inspect(reason)}}
    end
  end

  defp start_run(local, action_ids, timeout_at \\ @now + 60_000) do
    id = "local-resolve"

    {200, _} =
      call(local, "promise.create", %{
        "id" => id,
        "timeoutAt" => timeout_at,
        "param" => %{},
        "tags" => %{"workflow:fn" => "workflow", "workflow:target" => "workers.test"}
      })

    {200, acquired} =
      call(local, "task.acquire", %{
        "id" => id,
        "version" => 0,
        "pid" => "worker-a",
        "ttl" => 60_000
      })

    version = acquired.task.version

    {200, _} =
      call(local, "compensation.begin", %{
        "id" => id,
        "pid" => "worker-a",
        "version" => version,
        "recordVersion" => 1,
        "originalFailure" => %{"value" => %{"data" => "YmlsbGluZw"}},
        "actions" => Enum.map(action_ids, &%{"actionId" => &1, "targetChildId" => "#{id}/#{&1}"})
      })

    {id, version}
  end

  defp report(local, run, action_id, outcome, extra \\ %{})

  defp report(local, {id, version}, action_id, outcome, extra) do
    data =
      %{
        "id" => id,
        "pid" => "worker-a",
        "version" => version,
        "actionId" => action_id
      }
      |> then(fn data -> if outcome, do: Map.put(data, "outcome", outcome), else: data end)
      |> Map.merge(extra)

    call(local, "compensation.action_report", data)
  end

  defp resolve(local, {id, _version}, action_id, resolution, action_outcome \\ nil) do
    data =
      %{
        "id" => id,
        "actionId" => action_id,
        "resolution" => resolution,
        "evidence" => "operator verified provider state"
      }
      |> then(fn data ->
        if action_outcome, do: Map.put(data, "actionOutcome", action_outcome), else: data
      end)

    call(local, "compensation.resolve", data)
  end

  defp open_step(local, {id, version}, action_id, allowed) do
    call(local, "compensation.intervention_open", %{
      "id" => id,
      "pid" => "worker-a",
      "version" => version,
      "actionId" => action_id,
      "allowedResolutions" => allowed,
      "failure" => %{"value" => %{"data" => "b3BlcmF0b3I="}}
    })
  end

  setup do
    {:ok, local} = Local.start(now_ms: @now)
    on_exit(fn -> Local.stop(local) end)
    %{local: local}
  end

  test "failed action accepts any allowed label except retry", %{local: local} do
    run = start_run(local, ["release"])

    {200, failed} =
      report(local, run, "release", "failed", %{
        "failure" => %{"value" => %{"data" => "cmVsZWFzZQ=="}},
        "allowedResolutions" => ["retry", "escalated_to_finance", "mark_completed"]
      })

    assert failed["compensation"].outcome == "compensation_failed"

    assert {409, %{"code" => "compensation_closed"}} = resolve(local, run, "release", "retry")

    assert {409, %{"code" => "resolution_conflict"}} =
             resolve(local, run, "release", "mark_completed")

    assert {409, %{"code" => "resolution_conflict"}} =
             resolve(local, run, "release", "escalated_to_finance", "completed")

    assert {200, acknowledged} =
             resolve(local, run, "release", "escalated_to_finance")

    record = acknowledged["compensation"]
    assert record.outcome == "compensation_failed"
    assert record.intervention.status == "resolved"
    assert record.intervention.resolution == "escalated_to_finance"
    assert length(record.interventions) == 1
    assert hd(record.actions).state == "failed"
    assert length(hd(record.actions).reports) == 1

    assert {200, replay} = resolve(local, run, "release", "escalated_to_finance")
    assert replay["compensation"] == record

    assert {409, %{"code" => "resolution_conflict"}} =
             resolve(local, run, "release", "mark_completed")

    assert {409, %{"code" => "compensation_closed"}} =
             resolve(local, run, "release", "retry")

    assert {200, inspected} = call(local, "run.inspect", %{"id" => elem(run, 0)})
    assert inspected.reason["kind"] == "terminal"
  end

  test "an in-progress action needs a definite outcome", %{local: local} do
    run = start_run(local, ["refund", "release"])

    assert {200, _} =
             open_step(local, run, "refund", [
               "mark_failed",
               "mark_completed",
               "confirmed_by_bank"
             ])

    assert {200, failed} =
             report(local, run, "release", "failed", %{
               "failure" => %{"value" => %{"data" => "cmVsZWFzZQ=="}}
             })

    assert failed["compensation"].outcome == "compensation_failed"
    assert failed["compensation"].intervention.action_id == "refund"
    assert hd(failed["compensation"].actions).state == "in_progress"

    assert {409, %{"code" => "compensation_closed"}} =
             resolve(local, run, "refund", "confirmed_by_bank")

    assert {400, %{"code" => "invalid_resolution"}} =
             resolve(local, run, "refund", "confirmed_by_bank", "unknown")

    assert {409, %{"code" => "resolution_conflict"}} =
             resolve(local, run, "refund", "mark_failed", "completed")

    assert {200, resolved} = resolve(local, run, "refund", "confirmed_by_bank", "completed")
    record = resolved["compensation"]
    assert record.outcome == "compensation_failed"
    assert record.intervention.status == "resolved"
    assert hd(record.actions).state == "completed"
    assert hd(record.actions).outcome == "completed"
    assert length(hd(record.actions).reports) == 1
    assert resolved["promise"].state == "rejected"
  end

  test "a completed action is acknowledged without rewriting its outcome", %{local: local} do
    run = start_run(local, ["refund", "release"])
    assert {200, _} = open_step(local, run, "refund", ["mark_failed", "mark_completed"])
    assert {200, _} = report(local, run, "refund", "completed")

    assert {200, _} =
             report(local, run, "release", "failed", %{
               "failure" => %{"value" => %{"data" => "cmVsZWFzZQ=="}}
             })

    assert {409, %{"code" => "resolution_conflict"}} =
             resolve(local, run, "refund", "mark_failed")

    assert {200, acknowledged} = resolve(local, run, "refund", "mark_completed")
    assert hd(acknowledged["compensation"].actions).state == "completed"
    assert length(hd(acknowledged["compensation"].actions).reports) == 1
  end

  test "resolution replay is idempotent and settled records refuse new resolutions", %{
    local: local
  } do
    run = start_run(local, ["release"])

    assert {200, _} =
             report(local, run, "release", "unknown", %{
               "allowedResolutions" => ["mark_failed", "mark_completed"]
             })

    assert {200, resolved} = resolve(local, run, "release", "mark_completed", "completed")
    assert resolved["compensation"].outcome == "completed"

    assert {200, replay} = resolve(local, run, "release", "mark_completed", "completed")
    assert replay["compensation"] == resolved["compensation"]

    assert {409, %{"code" => "compensation_closed"}} =
             resolve(local, run, "release", "mark_failed", "failed")

    {:ok, other_local} = Local.start(now_ms: @now)
    on_exit(fn -> Local.stop(other_local) end)
    other = start_run(other_local, ["release"])
    assert {200, _} = report(other_local, other, "release", "completed")

    assert {409, %{"code" => "compensation_closed"}} =
             resolve(other_local, other, "release", "mark_completed", "completed")
  end

  test "an earlier resolution replay does not resolve a later intervention", %{local: local} do
    run = start_run(local, ["release"])

    assert {200, _} =
             report(local, run, "release", "unknown", %{
               "allowedResolutions" => ["retry", "mark_failed"]
             })

    assert {200, _} = resolve(local, run, "release", "retry")

    assert {200, reopened} =
             report(local, run, "release", "unknown", %{
               "allowedResolutions" => ["retry", "mark_failed"]
             })

    assert reopened["compensation"].intervention.status == "open"
    assert length(reopened["compensation"].interventions) == 2

    assert {200, replay} = resolve(local, run, "release", "retry")
    assert replay["compensation"].phase == "needs_intervention"
    assert replay["compensation"].intervention.status == "open"

    assert {200, second} =
             call(local, "compensation.resolve", %{
               "id" => elem(run, 0),
               "actionId" => "release",
               "resolution" => "retry",
               "evidence" => "second provider check"
             })

    assert second["compensation"].intervention.status == "resolved"

    assert Enum.map(second["compensation"].interventions, & &1.status) == [
             "resolved",
             "resolved"
           ]
  end

  test "a terminal record names the open intervention action until acknowledged", %{
    local: local
  } do
    run = start_run(local, ["refund", "release"])

    assert {200, _} =
             report(local, run, "refund", "unknown", %{
               "allowedResolutions" => ["mark_failed", "mark_completed"]
             })

    assert {200, failed} =
             report(local, run, "release", "failed", %{
               "failure" => %{"value" => %{"data" => "cmVsZWFzZQ=="}}
             })

    assert failed["compensation"].outcome == "compensation_failed"
    assert failed["compensation"].intervention.action_id == "refund"
    assert failed["compensation"].blocking_action_id == "refund"

    assert {200, acknowledged} = resolve(local, run, "refund", "mark_completed", "completed")
    assert acknowledged["compensation"].blocking_action_id == "release"
  end

  test "a late differing report after interruption is refused", %{local: local} do
    run = start_run(local, ["release"], @now + 61_000)
    assert {200, _} = report(local, run, "release", nil)
    {:ok, _} = Local.advance(local, 61_000)

    assert {200, inspected} = call(local, "compensation.get", %{"id" => elem(run, 0)})
    assert inspected["compensation"].phase == "interrupted"

    assert {409, %{"code" => "compensation_closed"}} =
             report(local, run, "release", "completed")

    assert {200, _} = report(local, run, "release", "unknown")
  end

  test "a fenced root settlement is refused inside the action reply", %{local: local} do
    {id, version} = run = start_run(local, ["release"])

    assert {200, response} =
             call(local, "task.fence", %{
               "id" => id,
               "version" => version,
               "action" => %{
                 "kind" => "promise.settle",
                 "data" => %{"id" => id, "state" => "resolved", "value" => %{}}
               }
             })

    assert response.action.head.status == 409
    assert response.action.data["code"] == "compensation_open"
    assert response.action.data["compensation"].id == id
    assert elem(run, 1) == version
  end
end
