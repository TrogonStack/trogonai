defmodule DurableNats.CompensationWireVectorsTest do
  use ExUnit.Case, async: true

  alias DurableNats.Local

  @vectors Path.expand("../../../../../conformance/wire_vectors.json", __DIR__)
           |> File.read!()
           |> Jason.decode!()

  defp call(local, kind, data) do
    case Local.request(local, kind, data) do
      {:ok, %{head: %{status: status}, data: response}} -> {status, response}
      {:ok, %{data: response}} -> {200, response}
      {:error, {status, _kind, response}} when is_integer(status) -> {status, response}
      {:error, %Local.UnsupportedOperationError{}} -> {501, %{"code" => "unimplemented"}}
      {:error, reason} -> {500, %{"error" => inspect(reason)}}
    end
  end

  defp value(map, key, atom_key) when is_map(map) do
    cond do
      Map.has_key?(map, key) -> Map.get(map, key)
      Map.has_key?(map, atom_key) -> Map.get(map, atom_key)
      true -> nil
    end
  end

  defp value(_map, _key, _atom_key), do: nil

  defp action(record, index), do: record |> value("actions", :actions) |> Enum.at(index)
  defp field(record, key, atom_key), do: value(record, key, atom_key)

  for vector <- @vectors["compensationVectors"] do
    test "compensation vector #{vector["id"]}" do
      {:ok, local} = Local.start(now_ms: 1_700_000_000_000)
      on_exit(fn -> Local.stop(local) end)

      for %{"kind" => kind, "data" => data, "expect" => expected} <-
            unquote(Macro.escape(vector["steps"])) do
        {status, response} = call(local, kind, data)
        assert status == expected["status"], "#{kind}: #{inspect(response)}"

        record = value(response, "compensation", :compensation)
        promise = value(response, "promise", :promise)

        if expected["code"] do
          assert value(response, "code", :code) == expected["code"]
        end

        if Map.has_key?(expected, "created") do
          assert value(response, "created", :created) == expected["created"]
        end

        if expected["phase"] do
          assert field(record, "phase", :phase) == expected["phase"]
        end

        if expected["actionCount"] do
          assert length(value(record, "actions", :actions)) == expected["actionCount"]
        end

        if expected["actionState"] do
          assert field(action(record, 0), "state", :state) == expected["actionState"]
        end

        if expected["secondActionState"] do
          assert field(action(record, 1), "state", :state) == expected["secondActionState"]
        end

        if expected["actionOutcome"] do
          assert field(action(record, 0), "outcome", :outcome) == expected["actionOutcome"]
        end

        if expected["actionGroup"] do
          assert field(action(record, 0), "group", :group) == expected["actionGroup"]
        end

        if expected["reservedPrefix"] do
          assert String.starts_with?(
                   field(action(record, 0), "compensationChildId", :compensation_child_id),
                   expected["reservedPrefix"]
                 )
        end

        if expected["outcome"] do
          assert field(record, "outcome", :outcome) == expected["outcome"]
        end

        if expected["outcomeAbsent"] == true do
          assert field(record, "outcome", :outcome) == nil
        end

        if expected["rootState"] do
          assert field(record, "rootState", :root_state) == expected["rootState"]
        end

        if expected["rootPromiseState"] do
          assert field(promise, "state", :state) == expected["rootPromiseState"]
        end

        if expected["reportCount"] do
          assert length(value(action(record, 0), "reports", :reports)) == expected["reportCount"]
        end

        if expected["interventionStatus"] do
          assert field(field(record, "intervention", :intervention), "status", :status) ==
                   expected["interventionStatus"]
        end

        if expected["interventionCount"] do
          assert length(value(record, "interventions", :interventions)) ==
                   expected["interventionCount"]
        end

        if expected["interventionAction"] do
          assert field(field(record, "intervention", :intervention), "actionId", :action_id) ==
                   expected["interventionAction"]
        end

        if expected["allowedResolutions"] do
          assert field(
                   field(record, "intervention", :intervention),
                   "allowedResolutions",
                   :allowed_resolutions
                 ) ==
                   expected["allowedResolutions"]
        end

        if expected["resolution"] do
          assert field(field(record, "intervention", :intervention), "resolution", :resolution) ==
                   expected["resolution"]
        end

        if expected["blockingActionId"] do
          assert field(record, "blockingActionId", :blocking_action_id) ==
                   expected["blockingActionId"]
        end

        if expected["externalWaitId"] do
          assert field(record, "externalWaitId", :external_wait_id) == expected["externalWaitId"]
        end

        if expected["actionExternalWaitId"] do
          assert field(action(record, 0), "externalWaitId", :external_wait_id) ==
                   expected["actionExternalWaitId"]
        end

        if expected["reasonKind"] do
          assert field(value(response, "reason", :reason), "kind", :kind) ==
                   expected["reasonKind"]
        end

        if expected["reasonWaitId"] do
          assert field(value(response, "reason", :reason), "waitId", :waitId) ==
                   expected["reasonWaitId"]
        end

        if expected["winner"] do
          assert field(value(response, "cancellation", :cancellation), "winner", :winner) ==
                   expected["winner"]
        end
      end
    end
  end
end
