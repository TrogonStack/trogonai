defmodule DurableNats.Compensation.Model do
  @moduledoc false

  alias DurableNats.Compensation

  alias DurableNats.Compensation.{
    Action,
    ActionReport,
    Failure,
    Intervention,
    Record
  }

  @default_resolutions ["mark_completed", "mark_failed", "retry"]

  def apply(state, "compensation.begin", data), do: begin(state, data)
  def apply(state, "compensation.action_report", data), do: report(state, data)
  def apply(state, "compensation.intervention_open", data), do: open(state, data)
  def apply(state, "compensation.resolve", data), do: resolve(state, data)
  def apply(state, "compensation.get", data), do: get(state, data)

  def apply(state, kind, _data),
    do: {:error, {400, kind, %{"code" => "unknown_operation"}}, state}

  def open_record(state, id) do
    case Map.get(state.compensations, id) do
      %Record{outcome: nil, phase: phase} = record when phase != "interrupted" -> record
      _ -> nil
    end
  end

  def interrupt(state, id, now) do
    case Map.get(state.compensations, id) do
      %Record{outcome: nil} = record ->
        record = interrupt_record(record, now)
        {record, put_in(state.compensations[id], record)}

      _ ->
        {nil, state}
    end
  end

  def inspect(state, id) do
    case Map.get(state.promises, id) do
      nil ->
        {:error, {404, "run.inspect", %{"code" => "not_found"}}}

      root ->
        record = Map.get(state.compensations, id)
        {:ok, inspect_reply(record, root, state.now)}
    end
  end

  def cancel(state, data, now) do
    id = string(value(data, "id"))

    case Map.get(state.promises, id) do
      nil ->
        {:error, {404, "cancel.request", %{"code" => "not_found"}}, state}

      root ->
        record = Map.get(state.compensations, id)

        winner =
          if root.state != "pending" or (record && record.outcome != nil) do
            "completed_before_cancel"
          else
            "canceled"
          end

        {record, state} =
          if winner == "canceled" do
            interrupt(state, id, now)
          else
            {record, state}
          end

        {root, state} =
          if winner == "canceled" do
            settled = Map.merge(root, %{state: "rejected_canceled", settledAt: now})
            state = put_in(state.promises[id], settled)
            state = fulfill_task(state, id)

            state =
              case record do
                %Record{} ->
                  record = %{record | root_state: "rejected_canceled", settled_at: now}
                  put_in(state.compensations[id], record)

                _ ->
                  state
              end

            {settled, state}
          else
            {root, state}
          end

        cancel_id = string(value(data, "cancelId"))
        cancel_id = if cancel_id == "", do: "local-cancel", else: cancel_id

        cancellation = %{
          "id" => id,
          "cancelId" => cancel_id,
          "rootId" => id,
          "rootCancelId" => cancel_id,
          "stage" => "accepted",
          "winner" => winner,
          "reason" =>
            value(data, "reason") ||
              %{"version" => 1, "code" => "stop", "detail" => ""},
          "effect" => %{"certainty" => "unknown"},
          "rootState" => root.state
        }

        {:ok, %{"cancellation" => cancellation, "promise" => root}, state}
    end
  end

  defp begin(state, data) do
    kind = "compensation.begin"
    id = value(data, "id")
    record_version = value(data, "recordVersion")
    raw_actions = value(data, "actions")

    cond do
      not is_binary(id) or id == "" ->
        error(state, 400, kind, "invalid_argument", nil)

      record_version != 1 ->
        error(state, 400, kind, "unsupported_compensation_version", nil)

      is_nil(value(data, "originalFailure")) ->
        error(state, 400, kind, "invalid_argument", nil)

      not Map.has_key?(state.promises, id) ->
        error(state, 404, kind, "not_found", nil)

      not is_list(raw_actions) ->
        error(state, 400, kind, "invalid_argument", nil)

      raw_actions == [] ->
        error(state, 400, kind, "invalid_compensation_plan", nil)

      true ->
        original_failure = failure(value(data, "originalFailure"))

        case build_actions(id, raw_actions) do
          {:error, code} ->
            error(state, 400, kind, code, nil)

          {:ok, actions} ->
            intent = digest({record_version, original_failure, actions})
            existing = Map.get(state.compensations, id)

            cond do
              existing && existing.version != 1 ->
                error(state, 400, kind, "unsupported_compensation_version", existing)

              existing && existing.intent_digest != intent ->
                error(state, 409, kind, "compensation_plan_conflict", existing)

              existing ->
                {:ok, reply(existing, state.promises[id], false), state}

              state.promises[id].state != "pending" ->
                error(state, 409, kind, "run_not_pending", nil)

              true ->
                case require_lease(state, kind, id, data) do
                  {:error, code} ->
                    error(state, 409, kind, code, nil)

                  :ok ->
                    record = %Record{
                      version: 1,
                      id: id,
                      phase: "declared",
                      original_failure: original_failure,
                      actions: actions,
                      intent_digest: intent,
                      created_at: state.now,
                      updated_at: state.now,
                      root_state: state.promises[id].state
                    }

                    state = put_in(state.compensations[id], record)
                    {:ok, reply(record, state.promises[id], true), state}
                end
            end
        end
    end
  end

  defp build_actions(id, raw_actions) do
    raw_actions
    |> Enum.with_index()
    |> Enum.reduce_while({:ok, [], MapSet.new()}, fn {raw, index}, {:ok, actions, seen} ->
      action_id = value(raw, "actionId")
      target = value(raw, "targetChildId")
      order = value(raw, "order")
      group = value(raw, "group")

      cond do
        not is_binary(action_id) or not is_binary(target) ->
          {:halt, {:error, "invalid_argument"}}

        MapSet.member?(seen, action_id) ->
          {:halt, {:error, "invalid_compensation_plan"}}

        not is_nil(order) and
            (not is_integer(order) or order < 0 or order > 9_007_199_254_740_991) ->
          {:halt, {:error, "invalid_argument"}}

        true ->
          action = %Action{
            action_id: action_id,
            target_child_id: target,
            compensation_child_id: Compensation.child_id(id, action_id),
            declaration_index: index,
            order: order || length(raw_actions) - index - 1,
            group: if(is_binary(group) and group != "", do: group),
            state: "not_started",
            started: false,
            reports: []
          }

          try do
            :ok =
              Compensation.validate_action_input(%{
                action_id: action.action_id,
                target_child_id: action.target_child_id,
                order: action.order,
                group: action.group
              })

            {:cont, {:ok, actions ++ [action], MapSet.put(seen, action_id)}}
          rescue
            _exception -> {:halt, {:error, "invalid_argument"}}
          end
      end
    end)
    |> case do
      {:ok, actions, _seen} -> {:ok, actions}
      {:error, _code} = error -> error
    end
  end

  defp report(state, data) do
    kind = "compensation.action_report"
    id = value(data, "id")
    action_id = value(data, "actionId")

    cond do
      not is_binary(id) or not is_binary(action_id) ->
        error(state, 400, kind, "invalid_argument", nil)

      true ->
        case Map.get(state.compensations, id) do
          nil ->
            error(state, 404, kind, "not_found", nil)

          %Record{version: version} when version != 1 ->
            error(state, 400, kind, "unsupported_compensation_version", state.compensations[id])

          record ->
            report_existing(state, kind, record, action_id, data)
        end
    end
  end

  defp report_existing(state, kind, record, action_id, data) do
    case Enum.find_index(record.actions, &(&1.action_id == action_id)) do
      nil ->
        error(state, 404, kind, "compensation_action_not_found", record)

      index ->
        incoming = optional_string(value(data, "outcome"))

        cond do
          not is_nil(incoming) and incoming not in ~w(completed failed unknown) ->
            error(state, 400, kind, "invalid_argument", record)

          true ->
            action = Enum.at(record.actions, index)
            existing = action.outcome

            authorized_unknown =
              record.intervention != nil and record.intervention.status == "resolved" and
                record.intervention.action_id == action_id and is_nil(record.outcome)

            comparison =
              cond do
                is_nil(existing) ->
                  :new

                existing == incoming and incoming == "unknown" and authorized_unknown ->
                  :reopen

                existing == incoming ->
                  :replay

                existing == "unknown" and authorized_unknown and
                    incoming in ["completed", "failed"] ->
                  :authorized

                true ->
                  :conflict
              end

            cond do
              comparison == :replay ->
                {:ok, reply(record, state.promises[record.id], nil), state}

              comparison == :conflict or
                  (record.outcome != nil or record.phase == "interrupted") ->
                closed = record.outcome != nil or record.phase == "interrupted"

                code =
                  if closed,
                    do: "compensation_closed",
                    else: "compensation_action_outcome_conflict"

                error(state, 409, kind, code, record)

              true ->
                case require_lease(state, kind, record.id, data) do
                  {:error, code} ->
                    error(state, 409, kind, code, record)

                  :ok ->
                    apply_report(
                      state,
                      kind,
                      record,
                      index,
                      incoming,
                      data,
                      comparison == :reopen
                    )
                end
            end
        end
    end
  end

  defp apply_report(state, _kind, record, index, nil, data, _reopen) do
    action = Enum.at(record.actions, index)
    wait_id = optional_string(value(data, "externalWaitId"))
    wait_reason = optional_string(value(data, "waitReason"))

    action = %{
      action
      | state: "in_progress",
        started: true,
        reported_at: state.now,
        external_wait_id: wait_id,
        wait_reason: wait_reason
    }

    record = %{
      record
      | actions: List.replace_at(record.actions, index, action),
        blocking_action_id: action.action_id,
        external_wait_id: wait_id,
        wait_reason: wait_reason,
        phase: if(wait_id, do: "waiting", else: "running"),
        updated_at: state.now
    }

    state = put_in(state.compensations[record.id], record)
    {:ok, reply(record, state.promises[record.id], nil), state}
  end

  defp apply_report(state, _kind, record, index, outcome, data, reopen) do
    action = Enum.at(record.actions, index)
    failure = failure(value(data, "failure"))
    evidence = optional_string(value(data, "evidence"))
    allowed = string_list(value(data, "allowedResolutions"))

    report = %ActionReport{
      outcome: outcome,
      failure: failure,
      evidence: evidence,
      pid: string(value(data, "pid")),
      version: integer(value(data, "version")),
      reported_at: state.now
    }

    action = %{
      action
      | state: outcome,
        outcome: outcome,
        failure: failure,
        evidence: evidence,
        started: true,
        reported_at: state.now,
        reports: action.reports ++ [report],
        allowed_resolutions: if(allowed == [], do: action.allowed_resolutions, else: allowed)
    }

    record = %{
      record
      | actions: List.replace_at(record.actions, index, action),
        blocking_action_id: action.action_id,
        external_wait_id: nil,
        wait_reason: nil
    }

    {record, state} = recompute(record, allowed, state, state.now)

    record =
      if reopen do
        record =
          open_intervention(record, action.action_id, failure, evidence, allowed, nil, state.now)

        %{
          record
          | phase: "needs_intervention",
            outcome: nil,
            terminal_at: nil,
            blocking_action_id: action.action_id
        }
      else
        record
      end

    state = put_in(state.compensations[record.id], record)
    {:ok, reply(record, state.promises[record.id], nil), state}
  end

  defp open(state, data) do
    kind = "compensation.intervention_open"
    id = value(data, "id")
    action_id = value(data, "actionId")

    cond do
      not is_binary(id) or not is_binary(action_id) ->
        error(state, 400, kind, "invalid_argument", nil)

      true ->
        case Map.get(state.compensations, id) do
          nil ->
            error(state, 404, kind, "not_found", nil)

          %Record{version: version} = record when version != 1 ->
            error(state, 400, kind, "unsupported_compensation_version", record)

          record ->
            case Enum.find(record.actions, &(&1.action_id == action_id)) do
              nil ->
                error(state, 404, kind, "compensation_action_not_found", record)

              _action ->
                failure = failure(value(data, "failure"))
                evidence = optional_string(value(data, "evidence"))
                wait_id = optional_string(value(data, "externalWaitId"))
                allowed = string_list(value(data, "allowedResolutions"))
                resolutions = if(allowed == [], do: @default_resolutions, else: allowed)
                digest = intervention_digest(action_id, failure, evidence, resolutions, wait_id)

                cond do
                  record.intervention && record.intervention.intent_digest == digest ->
                    {:ok, reply(record, state.promises[id], nil), state}

                  record.intervention ->
                    error(state, 409, kind, "intervention_conflict", record)

                  record.outcome != nil or record.phase == "interrupted" ->
                    error(state, 409, kind, "compensation_closed", record)

                  true ->
                    case require_lease(state, kind, id, data) do
                      {:error, code} ->
                        error(state, 409, kind, code, record)

                      :ok ->
                        record =
                          update_action(record, action_id, fn action ->
                            if action.state == "not_started" do
                              %{action | state: "in_progress", started: true}
                            else
                              action
                            end
                          end)

                        record = %{
                          record
                          | phase: "needs_intervention",
                            blocking_action_id: action_id,
                            external_wait_id: wait_id || record.external_wait_id,
                            updated_at: state.now
                        }

                        record =
                          open_intervention(
                            record,
                            action_id,
                            failure,
                            evidence,
                            allowed,
                            wait_id,
                            state.now
                          )

                        state = put_in(state.compensations[id], record)
                        {:ok, reply(record, state.promises[id], nil), state}
                    end
                end
            end
        end
    end
  end

  defp resolve(state, data) do
    kind = "compensation.resolve"
    id = value(data, "id")
    action_id = value(data, "actionId")
    resolution = value(data, "resolution")

    cond do
      not is_binary(id) or not is_binary(action_id) or not is_binary(resolution) ->
        error(state, 400, kind, "invalid_argument", nil)

      true ->
        case Map.get(state.compensations, id) do
          nil ->
            error(state, 404, kind, "not_found", nil)

          %Record{version: version} = record when version != 1 ->
            error(state, 400, kind, "unsupported_compensation_version", record)

          record ->
            resolve_existing(state, kind, record, action_id, resolution, data)
        end
    end
  end

  defp resolve_existing(state, kind, record, action_id, resolution, data) do
    raw_outcome = value(data, "actionOutcome")
    evidence = optional_string(value(data, "evidence"))

    cond do
      not is_nil(raw_outcome) and raw_outcome not in ["completed", "failed"] ->
        error(state, 400, kind, "invalid_resolution", record)

      true ->
        action_outcome = raw_outcome
        digest = resolution_digest(action_id, resolution, evidence, action_outcome)

        retained =
          record.interventions ++
            if(record.intervention, do: [record.intervention], else: [])

        replayed =
          Enum.any?(retained, &(&1.status == "resolved" and &1.resolution_digest == digest))

        terminal_failed =
          record.outcome == "compensation_failed" and record.phase != "interrupted"

        cond do
          replayed ->
            {:ok, reply(record, state.promises[record.id], nil), state}

          (record.outcome != nil and not terminal_failed) or record.phase == "interrupted" or
              (terminal_failed and resolution == "retry") ->
            error(state, 409, kind, "compensation_closed", record)

          is_nil(record.intervention) ->
            error(state, 409, kind, "intervention_conflict", record)

          record.intervention.action_id != action_id ->
            error(state, 409, kind, "intervention_conflict", record)

          record.intervention.status == "resolved" ->
            error(state, 409, kind, "resolution_conflict", record)

          true ->
            resolve_open(
              state,
              kind,
              record,
              action_id,
              resolution,
              action_outcome,
              evidence,
              digest
            )
        end
    end
  end

  defp resolve_open(state, kind, record, action_id, resolution, action_outcome, evidence, digest) do
    intervention = record.intervention

    label_outcome =
      case resolution do
        "mark_completed" -> "completed"
        "mark_failed" -> "failed"
        _ -> nil
      end

    terminal_failed = record.outcome == "compensation_failed"

    cond do
      resolution not in intervention.allowed_resolutions and
          not (terminal_failed and not is_nil(label_outcome)) ->
        error(state, 400, kind, "invalid_resolution", record)

      true ->
        case Enum.find_index(record.actions, &(&1.action_id == action_id)) do
          nil ->
            error(state, 404, kind, "compensation_action_not_found", record)

          index ->
            action = Enum.at(record.actions, index)
            settled = action.state in ["completed", "failed"]

            outcome_check =
              if terminal_failed do
                effective = if(settled, do: action.state, else: action_outcome)

                cond do
                  is_nil(effective) ->
                    {:error, "compensation_closed"}

                  not is_nil(label_outcome) and label_outcome != effective ->
                    {:error, "resolution_conflict"}

                  not is_nil(action_outcome) and action_outcome != effective ->
                    {:error, "resolution_conflict"}

                  true ->
                    :ok
                end
              else
                if not is_nil(action_outcome) and
                     action.state not in ["unknown", "in_progress"] and
                     action.outcome != action_outcome do
                  {:error, "resolution_conflict"}
                else
                  :ok
                end
              end

            case outcome_check do
              {:error, code} ->
                status = if code == "invalid_resolution", do: 400, else: 409
                error(state, status, kind, code, record)

              :ok ->
                next_intervention = %{
                  intervention
                  | status: "resolved",
                    resolution: resolution,
                    resolution_evidence: evidence,
                    resolved_at: state.now,
                    resolution_digest: digest
                }

                record = %{record | intervention: next_intervention}
                record = sync_intervention_history(record, next_intervention)

                action =
                  if not is_nil(action_outcome) and not settled do
                    report = %ActionReport{
                      outcome: action_outcome,
                      failure: action.failure,
                      evidence: evidence,
                      pid: "",
                      version: 0,
                      reported_at: state.now
                    }

                    %{
                      action
                      | state: action_outcome,
                        outcome: action_outcome,
                        started: true,
                        reported_at: state.now,
                        reports: action.reports ++ [report]
                    }
                  else
                    action
                  end

                record = %{record | actions: List.replace_at(record.actions, index, action)}

                {record, state} =
                  if terminal_failed do
                    failed = Enum.find(record.actions, &(&1.state == "failed"))

                    record = %{
                      record
                      | blocking_action_id:
                          (failed && failed.action_id) || record.blocking_action_id,
                        updated_at: state.now
                    }

                    settle_root(record, state, state.now)
                  else
                    recompute(record, [], state, state.now)
                  end

                state = put_in(state.compensations[record.id], record)
                {:ok, reply(record, state.promises[record.id], nil), state}
            end
        end
    end
  end

  defp get(state, data) do
    id = value(data, "id")

    case Map.get(state.compensations, id) do
      nil ->
        error(state, 404, "compensation.get", "not_found", nil)

      %Record{version: version} = record when version != 1 ->
        error(state, 400, "compensation.get", "unsupported_compensation_version", record)

      record ->
        {:ok, reply(record, state.promises[id], nil), state}
    end
  end

  defp recompute(record, allowed, state, now) do
    if record.phase == "interrupted" do
      {record, state}
    else
      failed = Enum.find(record.actions, &(&1.state == "failed"))

      authorized_unknown =
        record.interventions
        |> Enum.filter(&(&1.status == "resolved"))
        |> Enum.map(& &1.action_id)
        |> MapSet.new()

      unknown =
        Enum.find(record.actions, fn action ->
          action.state == "unknown" and
            not MapSet.member?(authorized_unknown, action.action_id)
        end)

      in_progress = Enum.find(record.actions, &(&1.state == "in_progress"))
      any_report = Enum.any?(record.actions, &(&1.state != "not_started"))

      all_completed =
        record.actions != [] and Enum.all?(record.actions, &(&1.state == "completed"))

      record =
        cond do
          failed ->
            failure = failed.failure || %Failure{child_id: failed.target_child_id, value: %{}}

            record =
              open_intervention(
                record,
                failed.action_id,
                failure,
                failed.evidence,
                failed.allowed_resolutions || allowed,
                nil,
                now
              )

            %{
              record
              | phase: "compensation_failed",
                outcome: "compensation_failed",
                terminal_at: record.terminal_at || now,
                blocking_action_id:
                  if(record.intervention.status == "open",
                    do: record.intervention.action_id,
                    else: failed.action_id
                  ),
                external_wait_id: nil,
                wait_reason: nil
            }

          unknown ->
            failure =
              unknown.failure || %Failure{child_id: unknown.target_child_id, value: %{}}

            record =
              open_intervention(
                record,
                unknown.action_id,
                failure,
                unknown.evidence,
                unknown.allowed_resolutions || allowed,
                nil,
                now
              )

            %{
              record
              | phase: "needs_intervention",
                outcome: nil,
                terminal_at: nil,
                blocking_action_id: unknown.action_id
            }

          all_completed ->
            %{
              record
              | phase: "completed",
                outcome: "completed",
                terminal_at: record.terminal_at || now,
                blocking_action_id: nil,
                external_wait_id: nil,
                wait_reason: nil
            }

          in_progress ->
            in_progress_actions = Enum.filter(record.actions, &(&1.state == "in_progress"))

            waiting =
              in_progress_actions != [] and
                Enum.all?(in_progress_actions, &(not is_nil(&1.external_wait_id)))

            waiting_action = Enum.find(in_progress_actions, &(not is_nil(&1.external_wait_id)))

            %{
              record
              | outcome: nil,
                terminal_at: nil,
                phase: if(waiting, do: "waiting", else: "running"),
                external_wait_id: waiting_action && waiting_action.external_wait_id,
                wait_reason: waiting_action && waiting_action.wait_reason,
                blocking_action_id: record.blocking_action_id || in_progress.action_id
            }

          MapSet.size(authorized_unknown) > 0 ->
            %{
              record
              | outcome: nil,
                terminal_at: nil,
                phase: "running",
                external_wait_id: nil,
                wait_reason: nil
            }

          true ->
            %{
              record
              | outcome: nil,
                terminal_at: nil,
                phase: if(any_report, do: "running", else: "declared")
            }
        end

      record = %{record | updated_at: now}
      settle_root(record, state, now)
    end
  end

  defp open_intervention(record, action_id, failure, evidence, allowed, wait_id, now) do
    if record.intervention && record.intervention.status == "open" do
      record
    else
      resolutions = if(allowed in [nil, []], do: @default_resolutions, else: allowed)

      intervention = %Intervention{
        action_id: action_id,
        failure: failure,
        evidence: evidence,
        allowed_resolutions: resolutions,
        external_wait_id: wait_id,
        status: "open",
        opened_at: now,
        intent_digest: intervention_digest(action_id, failure, evidence, resolutions, wait_id)
      }

      %{
        record
        | intervention: intervention,
          interventions: record.interventions ++ [intervention],
          blocking_action_id: action_id
      }
    end
  end

  defp sync_intervention_history(record, current) do
    index =
      record.interventions
      |> Enum.with_index()
      |> Enum.reverse()
      |> Enum.find_value(fn {entry, index} ->
        if entry.action_id == current.action_id and entry.opened_at == current.opened_at and
             entry.intent_digest == current.intent_digest do
          index
        end
      end)

    interventions =
      if index do
        List.replace_at(record.interventions, index, current)
      else
        record.interventions ++ [current]
      end

    %{record | interventions: interventions}
  end

  defp settle_root(record, state, now) do
    terminal = record.outcome in ["completed", "compensation_failed"]

    state =
      if terminal do
        case Map.get(state.promises, record.id) do
          %{state: "pending"} = root ->
            settled =
              Map.merge(root, %{
                state: "rejected",
                value: record.original_failure.value,
                settledAt: now
              })

            state
            |> put_in([:promises, record.id], settled)
            |> fulfill_task(record.id)

          _ ->
            state
        end
      else
        state
      end

    root = Map.get(state.promises, record.id)

    record =
      if root do
        %{
          record
          | root_state: root.state,
            settled_at: Map.get(root, :settledAt)
        }
      else
        record
      end

    {record, state}
  end

  defp interrupt_record(record, now) do
    actions =
      Enum.map(record.actions, fn action ->
        if action.state == "in_progress" do
          %{action | state: "unknown", outcome: "unknown", started: true}
        else
          action
        end
      end)

    blocking = Enum.find(actions, &(&1.state in ["unknown", "not_started"]))

    %{
      record
      | actions: actions,
        phase: "interrupted",
        outcome: "interrupted",
        terminal_at: now,
        updated_at: now,
        blocking_action_id: blocking && blocking.action_id
    }
  end

  defp require_lease(state, _kind, id, data) do
    case Map.get(state.tasks, id) do
      %{state: "acquired", pid: pid, version: version} ->
        if pid == value(data, "pid") and version == integer(value(data, "version")) do
          :ok
        else
          {:error, "lease_holder_mismatch"}
        end

      _ ->
        {:error, "not_acquired"}
    end
  end

  defp fulfill_task(state, id) do
    case Map.get(state.tasks, id) do
      %{state: task_state} = task when task_state != "fulfilled" ->
        put_in(state.tasks[id], %{
          task
          | state: "fulfilled",
            ttl: nil,
            pid: nil,
            lease_expires_at: nil
        })

      _ ->
        state
    end
  end

  defp update_action(record, action_id, fun) do
    actions =
      Enum.map(record.actions, fn action ->
        if action.action_id == action_id, do: fun.(action), else: action
      end)

    %{record | actions: actions}
  end

  defp inspect_reply(nil, root, now) do
    %{
      root: root,
      observedAt: now,
      reason: %{"kind" => "unknown", "action" => "inspect_run", "authority" => "unknown"},
      observations: empty_observations(),
      missingEvidence: [],
      truncated: false
    }
  end

  defp inspect_reply(record, root, now) do
    reason =
      cond do
        record.phase == "interrupted" ->
          %{
            "kind" => "interrupted",
            "action" => "reconcile_effect",
            "authority" => "unknown",
            "state" => record.phase,
            "outcome" => record.outcome
          }

        record.outcome != nil ->
          if (record.phase == "compensation_failed" and record.intervention) &&
               record.intervention.status == "open" do
            %{
              "kind" => "needs_intervention",
              "action" => "resolve_intervention",
              "authority" => "authoritative",
              "state" => record.phase,
              "outcome" => record.outcome
            }
          else
            %{"kind" => "terminal", "state" => record.phase, "outcome" => record.outcome}
          end

        record.phase == "waiting" ->
          %{
            "kind" => "approval",
            "action" => "settle_approval",
            "authority" => "observed",
            "state" => record.phase,
            "waitId" => record.external_wait_id
          }

        record.phase == "needs_intervention" ->
          %{
            "kind" => "needs_intervention",
            "action" => "resolve_intervention",
            "authority" => "authoritative",
            "state" => record.phase
          }

        true ->
          %{
            "kind" => "unknown",
            "action" => "inspect_run",
            "authority" => "observed",
            "state" => record.phase
          }
      end

    reason = add_blocking_fields(reason, record)

    %{
      root: root,
      observedAt: now,
      reason: reason,
      observations: empty_observations(),
      compensation: record,
      missingEvidence: [],
      truncated: false
    }
  end

  defp add_blocking_fields(reason, record) do
    case Enum.find(record.actions, &(&1.action_id == record.blocking_action_id)) do
      nil ->
        reason

      action ->
        reason
        |> Map.put("childId", action.target_child_id)
        |> Map.put("function", action.compensation_child_id)
    end
  end

  defp empty_observations do
    %{children: [], timers: [], waits: [], inflight: []}
  end

  defp reply(record, promise, created) do
    %{"compensation" => record, "promise" => promise}
    |> put_present("created", created)
  end

  defp error(state, status, kind, code, record) do
    data =
      %{"code" => code}
      |> put_present("compensation", record)

    {:error, {status, kind, data}, state}
  end

  defp failure(nil), do: %Failure{}
  defp failure(%Failure{} = failure), do: failure

  defp failure(value) when is_map(value) do
    %Failure{
      child_id: optional_string(value(value, "childId")),
      value: value |> value("value") |> normalize_value()
    }
  end

  defp failure(_value), do: %Failure{}

  defp normalize_value(nil), do: %{}
  defp normalize_value(value) when is_map(value), do: DurableNats.Wire.normalize_value(value)
  defp normalize_value(_value), do: %{}

  defp intervention_digest(action_id, failure, evidence, resolutions, wait_id) do
    digest({action_id, failure, evidence || "", resolutions, wait_id || ""})
  end

  defp resolution_digest(action_id, resolution, evidence, action_outcome) do
    digest({action_id, resolution, evidence || "", action_outcome || ""})
  end

  defp digest(term) do
    :sha256
    |> :crypto.hash(:erlang.term_to_binary(term))
    |> Base.encode16(case: :lower)
  end

  defp put_present(map, _key, nil), do: map
  defp put_present(map, key, value), do: Map.put(map, key, value)

  defp string_list(nil), do: []
  defp string_list(list) when is_list(list), do: Enum.filter(list, &is_binary/1)
  defp string_list(_value), do: []

  defp value(map, key) when is_map(map) do
    Map.get(map, key) || Map.get(map, String.to_atom(key))
  end

  defp value(_map, _key), do: nil

  defp string(nil), do: ""
  defp string(value) when is_binary(value), do: value
  defp string(value), do: to_string(value)

  defp optional_string(nil), do: nil
  defp optional_string(""), do: nil
  defp optional_string(value), do: string(value)

  defp integer(value) when is_integer(value), do: value
  defp integer(value) when is_binary(value), do: DurableNats.Wire.coerce_int64(value)
  defp integer(_value), do: 0
end
