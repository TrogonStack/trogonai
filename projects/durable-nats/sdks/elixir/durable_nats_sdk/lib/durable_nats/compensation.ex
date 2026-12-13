defmodule DurableNats.Compensation.Failure do
  @moduledoc "An opaque failure value and the child that produced it."
  defstruct child_id: nil, value: %{}
  @type t :: %__MODULE__{child_id: String.t() | nil, value: map()}
end

defmodule DurableNats.Compensation.ActionReport do
  @moduledoc "One immutable action outcome report."

  defstruct outcome: "completed",
            failure: nil,
            evidence: nil,
            pid: "",
            version: 0,
            reported_at: 0

  @type t :: %__MODULE__{
          outcome: String.t(),
          failure: DurableNats.Compensation.Failure.t() | nil,
          evidence: String.t() | nil,
          pid: String.t(),
          version: integer(),
          reported_at: integer()
        }
end

defmodule DurableNats.Compensation.Action do
  @moduledoc "A declared compensation action and its retained outcomes."

  defstruct action_id: "",
            target_child_id: "",
            compensation_child_id: "",
            declaration_index: 0,
            order: 0,
            group: nil,
            state: "not_started",
            outcome: nil,
            failure: nil,
            evidence: nil,
            started: false,
            reports: [],
            reported_at: nil,
            external_wait_id: nil,
            wait_reason: nil,
            allowed_resolutions: nil

  @type t :: %__MODULE__{
          action_id: String.t(),
          target_child_id: String.t(),
          compensation_child_id: String.t(),
          declaration_index: non_neg_integer(),
          order: non_neg_integer(),
          group: String.t() | nil,
          state: String.t(),
          outcome: String.t() | nil,
          failure: DurableNats.Compensation.Failure.t() | nil,
          evidence: String.t() | nil,
          started: boolean(),
          reports: [DurableNats.Compensation.ActionReport.t()],
          reported_at: integer() | nil,
          external_wait_id: String.t() | nil,
          wait_reason: String.t() | nil,
          allowed_resolutions: [String.t()] | nil
        }
end

defmodule DurableNats.Compensation.Intervention do
  @moduledoc "A structured request for operator resolution."

  defstruct action_id: "",
            failure: %DurableNats.Compensation.Failure{},
            evidence: nil,
            allowed_resolutions: [],
            external_wait_id: nil,
            status: "open",
            opened_at: 0,
            resolution: nil,
            resolution_evidence: nil,
            resolved_at: nil,
            intent_digest: "",
            resolution_digest: nil

  @type t :: %__MODULE__{
          action_id: String.t(),
          failure: DurableNats.Compensation.Failure.t(),
          evidence: String.t() | nil,
          allowed_resolutions: [String.t()],
          external_wait_id: String.t() | nil,
          status: String.t(),
          opened_at: integer(),
          resolution: String.t() | nil,
          resolution_evidence: String.t() | nil,
          resolved_at: integer() | nil,
          intent_digest: String.t(),
          resolution_digest: String.t() | nil
        }
end

defmodule DurableNats.Compensation.Record do
  @moduledoc "One durable compensation record for a run."

  defstruct version: 1,
            id: "",
            phase: "declared",
            outcome: nil,
            original_failure: %DurableNats.Compensation.Failure{},
            actions: [],
            intervention: nil,
            interventions: [],
            blocking_action_id: nil,
            external_wait_id: nil,
            wait_reason: nil,
            intent_digest: "",
            created_at: 0,
            updated_at: 0,
            terminal_at: nil,
            root_state: "pending",
            settled_at: nil

  @type t :: %__MODULE__{
          version: integer(),
          id: String.t(),
          phase: String.t(),
          outcome: String.t() | nil,
          original_failure: DurableNats.Compensation.Failure.t(),
          actions: [DurableNats.Compensation.Action.t()],
          intervention: DurableNats.Compensation.Intervention.t() | nil,
          interventions: [DurableNats.Compensation.Intervention.t()],
          blocking_action_id: String.t() | nil,
          external_wait_id: String.t() | nil,
          wait_reason: String.t() | nil,
          intent_digest: String.t(),
          created_at: integer(),
          updated_at: integer(),
          terminal_at: integer() | nil,
          root_state: String.t(),
          settled_at: integer() | nil
        }
end

defmodule DurableNats.Compensation.Result do
  @moduledoc "A compensation record and its root promise."

  defstruct compensation: nil, promise: nil, created: nil, record: nil, root_promise: nil

  @type t :: %__MODULE__{
          compensation: DurableNats.Compensation.Record.t(),
          promise: Wire.durable_promise() | nil,
          created: boolean() | nil,
          record: DurableNats.Compensation.Record.t() | nil,
          root_promise: Wire.durable_promise() | nil
        }
end

defmodule DurableNats.Compensation.ResolutionResult do
  @moduledoc "A compensation resolution and the retained record."

  defstruct compensation: nil,
            promise: nil,
            record: nil,
            root_promise: nil,
            action_id: "",
            resolution: "",
            action_outcome: nil,
            intervention: nil

  @type t :: %__MODULE__{
          compensation: DurableNats.Compensation.Record.t(),
          promise: Wire.durable_promise() | nil,
          record: DurableNats.Compensation.Record.t() | nil,
          root_promise: Wire.durable_promise() | nil,
          action_id: String.t(),
          resolution: String.t(),
          action_outcome: String.t() | nil,
          intervention: DurableNats.Compensation.Intervention.t() | nil
        }
end

defmodule DurableNats.Compensation.RunResult do
  @moduledoc "The workflow-visible result of running a compensation plan."

  defstruct compensation: nil,
            promise: nil,
            record: nil,
            root_promise: nil,
            status: :open,
            phase: "declared",
            needs_intervention: nil,
            resolution: nil

  @type t :: %__MODULE__{
          compensation: DurableNats.Compensation.Record.t(),
          promise: Wire.durable_promise() | nil,
          record: DurableNats.Compensation.Record.t() | nil,
          root_promise: Wire.durable_promise() | nil,
          status: :completed | :failed | :needs_intervention | :waiting | :interrupted | :open,
          phase: String.t(),
          needs_intervention: DurableNats.Compensation.Intervention.t() | nil,
          resolution: map() | nil
        }
end

defmodule DurableNats.Compensation.Plan do
  @moduledoc "An immutable compensation plan."

  defstruct actions: []

  @type t :: %__MODULE__{actions: [map()]}
end

defmodule DurableNats.Compensation do
  @moduledoc "Durable run compensation records, plans, and client operations."

  alias DurableNats.{Cancellation, Client, Codec, Wire}
  alias DurableNats.Protection.Envelope

  @capability "run.compensation.v1"
  @record_version 1
  @max_actions 256
  @action_id_max_bytes 256
  @target_child_id_max_bytes 512
  @group_max_bytes 128
  @external_wait_id_max_bytes 512
  @wait_reason_max_bytes 1024
  @evidence_max_bytes 2048
  @max_allowed_resolutions 16
  @resolution_max_bytes 64
  @empty_actions_message "compensation.begin requires at least one action; with nothing to undo, raise the original failure instead"

  def capability, do: @capability
  def record_version, do: @record_version
  def max_actions, do: @max_actions
  def action_id_max_bytes, do: @action_id_max_bytes
  def target_child_id_max_bytes, do: @target_child_id_max_bytes
  def group_max_bytes, do: @group_max_bytes
  def external_wait_id_max_bytes, do: @external_wait_id_max_bytes
  def wait_reason_max_bytes, do: @wait_reason_max_bytes
  def evidence_max_bytes, do: @evidence_max_bytes
  def max_allowed_resolutions, do: @max_allowed_resolutions
  def resolution_max_bytes, do: @resolution_max_bytes

  @doc "Derive the stable action id for a run, compensated child, and action key."
  @spec action_id(String.t(), String.t(), String.t()) :: String.t()
  def action_id(run_id, target_child_id, action_key)
      when is_binary(run_id) and is_binary(target_child_id) and is_binary(action_key) do
    digest =
      "compensation-action-v1\0"
      |> identity_hash([run_id, target_child_id, action_key])
      |> Base.encode16(case: :lower)

    "compensation-action-v1:" <> digest
  end

  @doc "Derive the reserved recorded-child id for one run and action."
  @spec child_id(String.t(), String.t()) :: String.t()
  def child_id(run_id, action_id) when is_binary(run_id) and is_binary(action_id) do
    digest =
      "compensation-child-v1\0"
      |> identity_hash([run_id, action_id])
      |> Base.encode16(case: :lower)

    run_id <> "/compensation/" <> digest
  end

  @doc "Validate one action input map."
  @spec validate_action_input(map()) :: :ok
  def validate_action_input(action) when is_map(action) do
    action_id = fetch(action, :action_id, "actionId")
    target_child_id = fetch(action, :target_child_id, "targetChildId")

    validate_action_id!(action_id)
    validate_text!("target_child_id", target_child_id, @target_child_id_max_bytes, false)

    case fetch(action, :order, "order") do
      nil ->
        :ok

      order when is_integer(order) and order >= 0 and order <= 9_007_199_254_740_991 ->
        :ok

      _ ->
        raise ArgumentError, "order must be a non-negative safe integer"
    end

    case fetch(action, :group, "group") do
      nil -> :ok
      group -> validate_text!("group", group, @group_max_bytes, true)
    end

    :ok
  end

  def validate_action_input(_action), do: raise(ArgumentError, "action must be a map")

  defp validate_action_id!(action_id) do
    validate_text!("action_id", action_id, @action_id_max_bytes, false)

    unless String.valid?(action_id) do
      raise ArgumentError, "action_id must be valid UTF-8"
    end

    if String.match?(action_id, ~r/[\x00-\x1F\x7F-\x9F]/u) do
      raise ArgumentError, "action_id must not contain control characters"
    end

    :ok
  end

  @doc "Validate a compensation plan's actions."
  @spec validate_actions([map()]) :: :ok
  def validate_actions(actions) when is_list(actions) do
    if length(actions) > @max_actions do
      raise ArgumentError,
            "compensation plan must contain at most #{@max_actions} actions"
    end

    Enum.each(actions, &validate_action_input/1)
  end

  def validate_actions(_actions), do: raise(ArgumentError, "actions must be a list")

  @doc "Build an empty compensation plan."
  @spec plan() :: DurableNats.Compensation.Plan.t()
  def plan, do: %DurableNats.Compensation.Plan{}

  @doc "Build a plan from action definitions."
  @spec plan([map()]) :: DurableNats.Compensation.Plan.t()
  def plan(actions) when is_list(actions) do
    Enum.reduce(actions, plan(), &add(&2, &1))
  end

  @doc "Append an action to a plan."
  @spec add(DurableNats.Compensation.Plan.t(), map()) :: DurableNats.Compensation.Plan.t()
  def add(%DurableNats.Compensation.Plan{} = plan, action) when is_map(action) do
    %{plan | actions: plan.actions ++ [normalize_definition(action)]}
  end

  @doc "Append an action to a plan from its key, target child, and function name."
  @spec add(DurableNats.Compensation.Plan.t(), String.t(), String.t(), String.t(), keyword()) ::
          DurableNats.Compensation.Plan.t()
  def add(%DurableNats.Compensation.Plan{} = plan, action_key, target_child_id, run, opts \\ []) do
    add(
      plan,
      Map.merge(
        %{action_key: action_key, target_child_id: target_child_id, run: run},
        Map.new(opts)
      )
    )
  end

  @doc "Append independent actions under one group label."
  @spec parallel(DurableNats.Compensation.Plan.t(), String.t(), [map()]) ::
          DurableNats.Compensation.Plan.t()
  def parallel(%DurableNats.Compensation.Plan{} = plan, group, actions)
      when is_binary(group) and is_list(actions) do
    validate_text!("group", group, @group_max_bytes, true)

    Enum.reduce(actions, plan, fn action, acc ->
      add(acc, Map.put(normalize_definition(action), :group, group))
    end)
  end

  @doc "Alias for `parallel/3`."
  @spec group(DurableNats.Compensation.Plan.t(), String.t(), [map()]) ::
          DurableNats.Compensation.Plan.t()
  def group(plan, group_name, actions), do: parallel(plan, group_name, actions)

  @doc "Resolve a plan into stable engine action inputs."
  @spec resolve(DurableNats.Compensation.Plan.t(), String.t()) :: [map()]
  def resolve(%DurableNats.Compensation.Plan{} = plan, run_id) when is_binary(run_id) do
    if length(plan.actions) > @max_actions do
      raise ArgumentError,
            "compensation plan must contain at most #{@max_actions} actions"
    end

    resolved =
      Enum.map(plan.actions, fn action ->
        action_key = action.action_key
        target_child_id = action.target_child_id
        run = action.run

        unless is_binary(action_key) and action_key != "" do
          raise ArgumentError, "action_key must not be empty"
        end

        unless is_binary(target_child_id) and target_child_id != "" do
          raise ArgumentError, "target_child_id must not be empty"
        end

        unless is_binary(run) and run != "" do
          raise ArgumentError, "compensation action run must be a registered function name"
        end

        validate_optional_evidence(action.evidence)
        validate_allowed_resolutions(action.allowed_resolutions)

        action_id = action_id(run_id, target_child_id, action_key)
        Map.put(action, :action_id, action_id)
      end)

    validate_actions(
      Enum.map(resolved, fn action ->
        %{
          action_id: action.action_id,
          target_child_id: action.target_child_id,
          order: action.order,
          group: action.group
        }
      end)
    )

    resolved
  end

  @doc "Resolve an open intervention as the operator."
  @spec resolve(Client.t(), String.t(), keyword() | map()) ::
          {:ok, DurableNats.Compensation.ResolutionResult.t()} | {:error, term()}
  def resolve(%Client{} = client, run_id, opts) when is_binary(run_id) do
    resolve_compensation(client, run_id, opts)
  end

  @doc "Begin or read back a compensation plan."
  @spec begin(Client.t(), String.t(), keyword() | map()) ::
          {:ok, DurableNats.Compensation.Result.t()} | {:error, term()}
  def begin(%Client{} = client, run_id, opts) when is_binary(run_id) do
    opts = options(opts)
    ensure_actions_present!(opts)

    with {:ok, data} <- begin_data(client, run_id, opts) do
      case send(client, "compensation.begin", data, opts) do
        {:ok, response} ->
          normalize_result(response, true)

        {:error, reason} ->
          {:error, map_error(reason, "compensation.begin", data, client, run_id, opts)}
      end
    end
  end

  defp ensure_actions_present!(opts) do
    actions = option(opts, :actions, "actions")

    if is_nil(actions) or actions == [] do
      raise ArgumentError, @empty_actions_message
    else
      :ok
    end
  end

  @doc "Report an action start, wait, or terminal outcome."
  @spec report_action(Client.t(), String.t(), keyword() | map()) ::
          {:ok, DurableNats.Compensation.Result.t()} | {:error, term()}
  def report_action(%Client{} = client, run_id, opts) when is_binary(run_id) do
    opts = options(opts)

    with {:ok, data} <- report_data(run_id, opts) do
      case send(client, "compensation.action_report", data, opts) do
        {:ok, response} ->
          normalize_result(response)

        {:error, reason} ->
          {:error, map_error(reason, "compensation.action_report", data, client, run_id, opts)}
      end
    end
  end

  @doc "Alias for `report_action/3`."
  @spec report(Client.t(), String.t(), keyword() | map()) ::
          {:ok, DurableNats.Compensation.Result.t()} | {:error, term()}
  def report(client, run_id, opts), do: report_action(client, run_id, opts)

  @doc "Open a structured intervention for an action."
  @spec open_intervention(Client.t(), String.t(), keyword() | map()) ::
          {:ok, DurableNats.Compensation.Result.t()} | {:error, term()}
  def open_intervention(%Client{} = client, run_id, opts) when is_binary(run_id) do
    opts = options(opts)

    with {:ok, data} <- intervention_data(run_id, opts) do
      case send(client, "compensation.intervention_open", data, opts) do
        {:ok, response} ->
          normalize_result(response)

        {:error, reason} ->
          {:error,
           map_error(reason, "compensation.intervention_open", data, client, run_id, opts)}
      end
    end
  end

  @doc "Resolve an open intervention as the operator."
  @spec resolve_compensation(Client.t(), String.t(), keyword() | map()) ::
          {:ok, DurableNats.Compensation.ResolutionResult.t()} | {:error, term()}
  def resolve_compensation(%Client{} = client, run_id, opts) when is_binary(run_id) do
    opts = options(opts)

    with {:ok, data} <- resolution_data(run_id, opts) do
      case send(client, "compensation.resolve", data, opts) do
        {:ok, response} ->
          with {:ok, result} <- normalize_result(response) do
            intervention = result.record.intervention

            if intervention do
              {:ok,
               %DurableNats.Compensation.ResolutionResult{
                 compensation: result.compensation,
                 promise: result.promise,
                 record: result.record,
                 root_promise: result.promise,
                 action_id: data["actionId"],
                 resolution: data["resolution"],
                 action_outcome: data["actionOutcome"],
                 intervention: intervention
               }}
            else
              {:error, {:malformed_compensation_reply, "compensation.resolve", response}}
            end
          end

        {:error, reason} ->
          {:error, map_error(reason, "compensation.resolve", data, client, run_id, opts)}
      end
    end
  end

  @doc "Read a run's compensation record and root promise."
  @spec get(Client.t(), String.t(), keyword()) ::
          {:ok, DurableNats.Compensation.Result.t()} | {:error, term()}
  def get(%Client{} = client, run_id, opts \\ []) when is_binary(run_id) do
    opts = options(opts)
    data = %{"id" => run_id}

    case send(client, "compensation.get", data, opts) do
      {:ok, response} ->
        normalize_result(response)

      {:error, reason} ->
        {:error, map_error(reason, "compensation.get", data, client, run_id, opts)}
    end
  end

  @doc false
  def normalize_record(nil), do: nil

  def normalize_record(%DurableNats.Compensation.Record{} = record), do: record

  def normalize_record(record) when is_map(record) do
    intervention = normalize_intervention(value(record, "intervention", :intervention))

    interventions =
      case value(record, "interventions", :interventions) do
        list when is_list(list) -> Enum.map(list, &normalize_intervention/1)
        _ when not is_nil(intervention) -> [intervention]
        _ -> []
      end

    %DurableNats.Compensation.Record{
      version: integer(value(record, "version", :version)),
      id: string(value(record, "id", :id)),
      phase: string(value(record, "phase", :phase)),
      outcome: optional_string(value(record, "outcome", :outcome)),
      original_failure: normalize_failure(value(record, "originalFailure", :originalFailure)),
      actions:
        record
        |> value("actions", :actions)
        |> list()
        |> Enum.map(&normalize_action/1),
      intervention: intervention,
      interventions: interventions,
      blocking_action_id: optional_string(value(record, "blockingActionId", :blockingActionId)),
      external_wait_id: optional_string(value(record, "externalWaitId", :externalWaitId)),
      wait_reason: optional_string(value(record, "waitReason", :waitReason)),
      intent_digest: string(value(record, "intentDigest", :intentDigest)),
      created_at: integer(value(record, "createdAt", :createdAt)),
      updated_at: integer(value(record, "updatedAt", :updatedAt)),
      terminal_at: optional_integer(value(record, "terminalAt", :terminalAt)),
      root_state: string(value(record, "rootState", :rootState)),
      settled_at: optional_integer(value(record, "settledAt", :settledAt))
    }
  end

  def normalize_record(_record), do: nil

  @doc false
  def normalize_action(action) when is_map(action) do
    %DurableNats.Compensation.Action{
      action_id: string(value(action, "actionId", :actionId)),
      target_child_id: string(value(action, "targetChildId", :targetChildId)),
      compensation_child_id: string(value(action, "compensationChildId", :compensationChildId)),
      declaration_index: integer(value(action, "declarationIndex", :declarationIndex)),
      order: integer(value(action, "order", :order)),
      group: optional_string(value(action, "group", :group)),
      state: action_state(value(action, "state", :state)),
      outcome: optional_outcome(value(action, "outcome", :outcome)),
      failure: normalize_optional_failure(value(action, "failure", :failure)),
      evidence: optional_string(value(action, "evidence", :evidence)),
      started: boolean(value(action, "started", :started)),
      reports:
        action
        |> value("reports", :reports)
        |> list()
        |> Enum.map(&normalize_action_report/1),
      reported_at: optional_integer(value(action, "reportedAt", :reportedAt)),
      external_wait_id: optional_string(value(action, "externalWaitId", :externalWaitId)),
      wait_reason: optional_string(value(action, "waitReason", :waitReason)),
      allowed_resolutions:
        case value(action, "allowedResolutions", :allowedResolutions) do
          list when is_list(list) -> Enum.filter(list, &is_binary/1)
          _ -> nil
        end
    }
  end

  def normalize_action(_action), do: %DurableNats.Compensation.Action{}

  @doc false
  def normalize_failure(nil), do: %DurableNats.Compensation.Failure{}

  def normalize_failure(failure) when is_map(failure) do
    %DurableNats.Compensation.Failure{
      child_id: optional_string(value(failure, "childId", :childId)),
      value: failure |> value("value", :value) |> Wire.normalize_value()
    }
  end

  def normalize_failure(_failure), do: %DurableNats.Compensation.Failure{}

  @doc false
  def normalize_intervention(nil), do: nil

  def normalize_intervention(intervention) when is_map(intervention) do
    %DurableNats.Compensation.Intervention{
      action_id: string(value(intervention, "actionId", :actionId)),
      failure: normalize_failure(value(intervention, "failure", :failure)),
      evidence: optional_string(value(intervention, "evidence", :evidence)),
      allowed_resolutions:
        intervention
        |> value("allowedResolutions", :allowedResolutions)
        |> list()
        |> Enum.filter(&is_binary/1),
      external_wait_id: optional_string(value(intervention, "externalWaitId", :externalWaitId)),
      status: string(value(intervention, "status", :status)),
      opened_at: integer(value(intervention, "openedAt", :openedAt)),
      resolution: optional_string(value(intervention, "resolution", :resolution)),
      resolution_evidence:
        optional_string(value(intervention, "resolutionEvidence", :resolutionEvidence)),
      resolved_at: optional_integer(value(intervention, "resolvedAt", :resolvedAt)),
      intent_digest: string(value(intervention, "intentDigest", :intentDigest)),
      resolution_digest:
        optional_string(value(intervention, "resolutionDigest", :resolutionDigest))
    }
  end

  def normalize_intervention(_intervention), do: nil

  @doc false
  def normalize_result(response, include_created \\ false) do
    data = Map.get(response, :data) || Map.get(response, "data")
    raw_record = value(data, "compensation", :compensation)

    case normalize_record(raw_record) do
      nil ->
        {:error, {:malformed_compensation_reply, data}}

      record ->
        promise = data |> value("promise", :promise) |> Wire.normalize_promise()

        created =
          if include_created do
            case value(data, "created", :created) do
              nil -> false
              created -> boolean(created)
            end
          end

        {:ok,
         %DurableNats.Compensation.Result{
           compensation: record,
           promise: promise,
           created: created,
           record: record,
           root_promise: promise
         }}
    end
  end

  @doc false
  def run_result(%DurableNats.Compensation.Result{} = result) do
    record = result.record
    intervention = record.intervention

    open_intervention =
      if intervention && intervention.status == "open", do: intervention, else: nil

    status =
      cond do
        record.outcome == "completed" -> :completed
        record.outcome == "compensation_failed" -> :failed
        record.outcome == "interrupted" -> :interrupted
        open_intervention != nil -> :needs_intervention
        record.phase == "waiting" -> :waiting
        true -> :open
      end

    resolved =
      if intervention && intervention.status == "resolved" &&
           is_binary(intervention.resolution) do
        %{
          action_id: intervention.action_id,
          resolution: intervention.resolution,
          evidence: intervention.resolution_evidence,
          resolved_at: intervention.resolved_at
        }
      end

    %DurableNats.Compensation.RunResult{
      compensation: record,
      promise: result.promise,
      record: record,
      root_promise: result.promise,
      status: status,
      phase: record.phase,
      needs_intervention: open_intervention,
      resolution: resolved
    }
  end

  @doc "Return whether a child value marks an unknown compensation outcome."
  @spec unknown_value?(map(), keyword() | map()) :: boolean()
  def unknown_value?(value, opts \\ [])

  def unknown_value?(value, opts) when is_map(value) do
    opts = Map.new(opts)

    if protected?(opts) do
      value
      |> decode_protected(opts)
      |> unknown_marker?()
    else
      clear_unknown_value?(value)
    end
  end

  def unknown_value?(_value, _opts), do: false

  @doc "Return evidence carried by an unknown compensation outcome value."
  @spec unknown_evidence(map(), keyword() | map()) :: String.t() | nil
  def unknown_evidence(value, opts \\ [])

  def unknown_evidence(value, opts) when is_map(value) do
    opts = Map.new(opts)

    if protected?(opts) do
      case decode_protected(value, opts) do
        %{"detail" => %{"compensationOutcome" => "unknown"} = detail} ->
          valid_unknown_evidence(Map.get(detail, "evidence"))

        _ ->
          nil
      end
    else
      clear_unknown_evidence(value)
    end
  end

  def unknown_evidence(_value, _opts), do: nil

  @doc false
  @spec validate_unknown_evidence!(term()) :: :ok
  def validate_unknown_evidence!(nil), do: :ok

  def validate_unknown_evidence!(evidence) when is_binary(evidence) do
    unless String.valid?(evidence) do
      raise ArgumentError, "evidence must be valid UTF-8"
    end

    validate_text!("evidence", evidence, @evidence_max_bytes, true)
  end

  def validate_unknown_evidence!(_evidence) do
    raise ArgumentError, "evidence must be a string"
  end

  defp protected?(opts), do: not is_nil(Map.get(opts, :payload_protection))

  defp decode_protected(value, opts), do: Codec.decode(value, opts)

  defp unknown_marker?(decoded) when is_map(decoded) do
    case Map.get(decoded, "detail") do
      detail when is_map(detail) -> Map.get(detail, "compensationOutcome") == "unknown"
      _ -> false
    end
  end

  defp unknown_marker?(_decoded), do: false

  defp valid_unknown_evidence(evidence) when is_binary(evidence) do
    if String.valid?(evidence) and byte_size(evidence) <= @evidence_max_bytes and
         :binary.match(evidence, <<0>>) == :nomatch do
      evidence
    end
  end

  defp valid_unknown_evidence(_evidence), do: nil

  defp clear_unknown_value?(value) do
    headers = value(value, "headers", :headers)

    is_map(headers) and
      (Map.get(headers, "workflow:compensation-outcome") == "unknown" or
         Map.get(headers, :"workflow:compensation-outcome") == "unknown")
  end

  defp clear_unknown_evidence(value) do
    headers = value(value, "headers", :headers)

    if is_map(headers) do
      Map.get(headers, "workflow:compensation-evidence") ||
        Map.get(headers, :"workflow:compensation-evidence")
    end
  end

  @doc false
  def validate_text!(name, value, maximum, allow_empty)

  def validate_text!(name, value, _maximum, _allow_empty) when not is_binary(value) do
    raise ArgumentError, "#{name} must be a string"
  end

  def validate_text!(name, value, _maximum, false) when byte_size(value) == 0 do
    raise ArgumentError, "#{name} must not be empty"
  end

  def validate_text!(name, value, maximum, _allow_empty) do
    cond do
      :binary.match(value, <<0>>) != :nomatch ->
        raise ArgumentError, "#{name} must not contain null bytes"

      byte_size(value) > maximum ->
        raise ArgumentError, "#{name} must be at most #{maximum} bytes"

      true ->
        :ok
    end
  end

  defp identity_hash(prefix, parts) do
    iodata =
      Enum.map(parts, fn part ->
        [<<byte_size(part)::unsigned-little-64>>, part]
      end)

    :crypto.hash(:sha256, [prefix | iodata])
  end

  defp fetch(map, atom_key, string_key) do
    cond do
      Map.has_key?(map, atom_key) -> Map.get(map, atom_key)
      Map.has_key?(map, string_key) -> Map.get(map, string_key)
      true -> nil
    end
  end

  defp normalize_definition(action) do
    %{
      action_key: fetch(action, :action_key, "actionKey"),
      target_child_id: fetch(action, :target_child_id, "targetChildId"),
      run: fetch(action, :run, "run"),
      args: fetch(action, :args, "args") || [],
      order: fetch(action, :order, "order"),
      group: fetch(action, :group, "group"),
      allowed_resolutions: fetch(action, :allowed_resolutions, "allowedResolutions"),
      evidence: fetch(action, :evidence, "evidence"),
      retry: fetch(action, :retry, "retry"),
      idempotent: fetch(action, :idempotent, "idempotent"),
      fn_name: fetch(action, :fn_name, "fnName")
    }
  end

  defp validate_optional_evidence(nil), do: :ok

  defp validate_optional_evidence(evidence) when is_binary(evidence) do
    validate_text!("evidence", evidence, @evidence_max_bytes, true)
  end

  defp validate_optional_evidence(evidence) when is_function(evidence, 1), do: :ok

  defp validate_optional_evidence(_evidence) do
    raise ArgumentError, "evidence must be a string or a one-arity function"
  end

  defp validate_allowed_resolutions(nil), do: :ok

  defp validate_allowed_resolutions(values) when is_list(values) do
    if length(values) > @max_allowed_resolutions do
      raise ArgumentError,
            "allowed_resolutions must contain at most #{@max_allowed_resolutions} entries"
    end

    Enum.each(values, fn value ->
      validate_text!("allowed_resolutions entry", value, @resolution_max_bytes, false)
    end)
  end

  defp validate_allowed_resolutions(_values) do
    raise ArgumentError, "allowed_resolutions must be a list"
  end

  defp begin_data(%Client{} = client, run_id, opts) do
    original_failure_input = option(opts, :original_failure, "originalFailure")

    with :ok <- validate_text!("id", run_id, 4096, false),
         :ok <- validate_record_version(option(opts, :record_version, "recordVersion", 1)),
         :ok <- validate_text!("pid", option(opts, :pid, "pid"), 256, false),
         :ok <- validate_lease_version(option(opts, :version, "version")),
         {:ok, original_failure} <-
           failure_input(original_failure_input, "original_failure", true),
         :ok <-
           validate_original_failure(
             client,
             run_id,
             original_failure_input,
             original_failure
           ),
         {:ok, actions} <- action_inputs(option(opts, :actions, "actions")) do
      {:ok,
       %{
         "id" => run_id,
         "pid" => option(opts, :pid, "pid"),
         "version" => option(opts, :version, "version"),
         "recordVersion" => option(opts, :record_version, "recordVersion", 1),
         "originalFailure" => original_failure,
         "actions" => actions
       }}
    end
  end

  defp validate_original_failure(%Client{payload_protection: nil}, _run_id, _input, _failure),
    do: :ok

  defp validate_original_failure(%Client{}, _run_id, nil, _failure), do: :ok

  defp validate_original_failure(%Client{} = client, run_id, _input, failure) do
    Envelope.validate_value!(Map.fetch!(failure, "value"),
      origin: client.origin,
      promise_id: run_id,
      field: :value,
      outcome: "rejected"
    )
  end

  defp report_data(run_id, opts) do
    action_id = option(opts, :action_id, "actionId")
    outcome = option(opts, :outcome, "outcome")
    evidence = option(opts, :evidence, "evidence")
    external_wait_id = option(opts, :external_wait_id, "externalWaitId")
    wait_reason = option(opts, :wait_reason, "waitReason")
    allowed = option(opts, :allowed_resolutions, "allowedResolutions")
    failure = option(opts, :failure, "failure")

    with :ok <- validate_text!("action_id", action_id, @action_id_max_bytes, false),
         :ok <- validate_text!("pid", option(opts, :pid, "pid"), 256, false),
         :ok <- validate_lease_version(option(opts, :version, "version")),
         :ok <- validate_outcome(outcome),
         :ok <- validate_optional_text("evidence", evidence, @evidence_max_bytes, true),
         :ok <-
           validate_optional_text(
             "external_wait_id",
             external_wait_id,
             @external_wait_id_max_bytes,
             false
           ),
         :ok <- validate_optional_text("wait_reason", wait_reason, @wait_reason_max_bytes, true),
         :ok <- validate_allowed_resolutions(allowed),
         {:ok, failure} <- failure_input(failure, "failure", false) do
      data =
        %{
          "id" => run_id,
          "pid" => option(opts, :pid, "pid"),
          "version" => option(opts, :version, "version"),
          "actionId" => action_id
        }
        |> put_present("outcome", outcome_string(outcome))
        |> put_present("evidence", evidence)
        |> put_present("externalWaitId", external_wait_id)
        |> put_present("waitReason", wait_reason)
        |> put_present("allowedResolutions", allowed)

      {:ok, if(failure, do: Map.put(data, "failure", failure), else: data)}
    end
  end

  defp intervention_data(run_id, opts) do
    action_id = option(opts, :action_id, "actionId")
    evidence = option(opts, :evidence, "evidence")
    external_wait_id = option(opts, :external_wait_id, "externalWaitId")
    allowed = option(opts, :allowed_resolutions, "allowedResolutions")

    with :ok <- validate_text!("action_id", action_id, @action_id_max_bytes, false),
         :ok <- validate_text!("pid", option(opts, :pid, "pid"), 256, false),
         :ok <- validate_lease_version(option(opts, :version, "version")),
         {:ok, failure} <- failure_input(option(opts, :failure, "failure"), "failure", true),
         :ok <- validate_optional_text("evidence", evidence, @evidence_max_bytes, true),
         :ok <-
           validate_optional_text(
             "external_wait_id",
             external_wait_id,
             @external_wait_id_max_bytes,
             false
           ),
         :ok <- validate_allowed_resolutions(allowed) do
      {:ok,
       %{
         "id" => run_id,
         "pid" => option(opts, :pid, "pid"),
         "version" => option(opts, :version, "version"),
         "actionId" => action_id,
         "failure" => failure
       }
       |> put_present("evidence", evidence)
       |> put_present("externalWaitId", external_wait_id)
       |> put_present("allowedResolutions", allowed)}
    end
  end

  defp resolution_data(run_id, opts) do
    action_id = option(opts, :action_id, "actionId")
    resolution = option(opts, :resolution, "resolution")
    evidence = option(opts, :evidence, "evidence")
    raw_outcome = option(opts, :action_outcome, "actionOutcome")

    with :ok <- validate_text!("action_id", action_id, @action_id_max_bytes, false),
         :ok <- validate_text!("resolution", resolution, @resolution_max_bytes, false),
         :ok <- validate_optional_text("evidence", evidence, @evidence_max_bytes, true),
         {:ok, action_outcome} <- resolution_outcome(raw_outcome) do
      {:ok,
       %{
         "id" => run_id,
         "actionId" => action_id,
         "resolution" => resolution
       }
       |> put_present("evidence", evidence)
       |> put_present("actionOutcome", action_outcome)}
    end
  end

  defp resolution_outcome(nil), do: {:ok, nil}
  defp resolution_outcome(:completed), do: {:ok, "completed"}
  defp resolution_outcome(:failed), do: {:ok, "failed"}
  defp resolution_outcome("completed"), do: {:ok, "completed"}
  defp resolution_outcome("failed"), do: {:ok, "failed"}

  defp resolution_outcome(other) do
    {:error,
     ArgumentError.exception(
       "resolution action_outcome must be completed or failed: #{inspect(other)}"
     )}
  end

  defp validate_outcome(nil), do: :ok
  defp validate_outcome(:completed), do: :ok
  defp validate_outcome(:failed), do: :ok
  defp validate_outcome(:unknown), do: :ok
  defp validate_outcome("completed"), do: :ok
  defp validate_outcome("failed"), do: :ok
  defp validate_outcome("unknown"), do: :ok

  defp validate_outcome(other) do
    {:error, ArgumentError.exception("unknown compensation action outcome: #{inspect(other)}")}
  end

  defp outcome_string(nil), do: nil
  defp outcome_string(outcome) when is_atom(outcome), do: Atom.to_string(outcome)
  defp outcome_string(outcome), do: outcome

  defp validate_optional_text(_name, nil, _maximum, _allow_empty), do: :ok

  defp validate_optional_text(name, value, maximum, allow_empty) do
    validate_text!(name, value, maximum, allow_empty)
  end

  defp validate_record_version(version) when is_integer(version) and version >= 1, do: :ok

  defp validate_record_version(_version) do
    {:error, ArgumentError.exception("record_version must be a positive safe integer")}
  end

  defp validate_lease_version(version) when is_integer(version) and version >= 0, do: :ok

  defp validate_lease_version(_version) do
    {:error, ArgumentError.exception("version must be a non-negative safe integer")}
  end

  defp action_inputs(nil), do: {:ok, []}

  defp action_inputs(actions) when is_list(actions) do
    if length(actions) > @max_actions do
      {:error,
       ArgumentError.exception("compensation plan must contain at most #{@max_actions} actions")}
    else
      Enum.reduce_while(actions, {:ok, []}, fn action, {:ok, acc} ->
        case action_input(action) do
          {:ok, normalized} -> {:cont, {:ok, [normalized | acc]}}
          {:error, _reason} = error -> {:halt, error}
        end
      end)
      |> case do
        {:ok, normalized} -> {:ok, Enum.reverse(normalized)}
        {:error, _reason} = error -> error
      end
    end
  end

  defp action_inputs(_actions), do: {:error, ArgumentError.exception("actions must be a list")}

  defp action_input(action) when is_map(action) do
    normalized = %{
      action_id: fetch(action, :action_id, "actionId"),
      target_child_id: fetch(action, :target_child_id, "targetChildId"),
      order: fetch(action, :order, "order"),
      group: fetch(action, :group, "group")
    }

    try do
      :ok = validate_action_input(normalized)

      {:ok,
       %{"actionId" => normalized.action_id, "targetChildId" => normalized.target_child_id}
       |> put_present("order", normalized.order)
       |> put_present("group", normalized.group)}
    rescue
      exception -> {:error, exception}
    end
  end

  defp action_input(_action), do: {:error, ArgumentError.exception("action must be a map")}

  defp failure_input(nil, _field, true), do: {:ok, %{"value" => %{}}}
  defp failure_input(nil, _field, false), do: {:ok, nil}

  defp failure_input(failure, field, _required) when is_map(failure) do
    child_id = fetch(failure, :child_id, "childId")
    value = fetch(failure, :value, "value")

    with :ok <-
           validate_optional_text(
             "#{field}.child_id",
             child_id,
             @target_child_id_max_bytes,
             false
           ),
         true <-
           is_map(value) ||
             {:error, ArgumentError.exception("#{field}.value must be an opaque Value")} do
      {:ok,
       %{}
       |> put_present("childId", child_id)
       |> Map.put("value", Wire.normalize_value(value))}
    end
  end

  defp failure_input(_failure, field, _required) do
    {:error, ArgumentError.exception("#{field} must be a map")}
  end

  defp send(client, kind, data, opts) do
    transport = option(opts, :transport, "transport", :connect)
    Cancellation.request_transport(client, transport, kind, data, Map.to_list(opts))
  end

  defp map_error(reason, kind, request_data, client, run_id, opts) do
    case DurableNats.Compensation.Error.from_reason(reason, request_data, kind) do
      nil ->
        reason

      %{record: nil, code: code} = error
      when code in [
             "compensation_plan_conflict",
             "compensation_action_outcome_conflict",
             "compensation_closed",
             "intervention_conflict",
             "resolution_conflict",
             "compensation_open"
           ] and kind != "compensation.get" ->
        case fetch_retained_record(client, run_id, opts) do
          nil -> error
          record -> %{error | record: record, compensation: record}
        end

      error ->
        error
    end
  end

  defp fetch_retained_record(client, run_id, opts) do
    opts = Map.put(opts, :retry, false)

    case get(client, run_id, opts) do
      {:ok, %DurableNats.Compensation.Result{record: record}} -> record
      _ -> nil
    end
  end

  defp normalize_action_report(report) when is_map(report) do
    %DurableNats.Compensation.ActionReport{
      outcome: string(value(report, "outcome", :outcome)),
      failure: normalize_optional_failure(value(report, "failure", :failure)),
      evidence: optional_string(value(report, "evidence", :evidence)),
      pid: string(value(report, "pid", :pid)),
      version: integer(value(report, "version", :version)),
      reported_at: integer(value(report, "reportedAt", :reportedAt))
    }
  end

  defp normalize_action_report(_report), do: %DurableNats.Compensation.ActionReport{}

  defp normalize_optional_failure(nil), do: nil
  defp normalize_optional_failure(failure), do: normalize_failure(failure)

  defp action_state(state) when state in ~w(not_started in_progress completed failed unknown),
    do: state

  defp action_state(_state), do: "not_started"

  defp optional_outcome(outcome) when outcome in ["completed", "failed", "unknown"], do: outcome
  defp optional_outcome(_outcome), do: nil

  defp options(opts) when is_list(opts), do: Map.new(opts)
  defp options(opts) when is_map(opts), do: opts
  defp options(_opts), do: %{}

  defp option(map, atom_key, string_key, default \\ nil) do
    cond do
      Map.has_key?(map, atom_key) -> Map.get(map, atom_key)
      Map.has_key?(map, string_key) -> Map.get(map, string_key)
      true -> default
    end
  end

  defp put_present(map, _key, nil), do: map
  defp put_present(map, key, value), do: Map.put(map, key, value)

  defp value(map, string_key, atom_key) when is_map(map) do
    cond do
      Map.has_key?(map, string_key) -> Map.get(map, string_key)
      Map.has_key?(map, atom_key) -> Map.get(map, atom_key)
      true -> nil
    end
  end

  defp value(_map, _string_key, _atom_key), do: nil

  defp list(value) when is_list(value), do: value
  defp list(_value), do: []

  defp string(nil), do: ""
  defp string(value) when is_binary(value), do: value
  defp string(value), do: to_string(value)

  defp optional_string(nil), do: nil
  defp optional_string(""), do: nil
  defp optional_string(value), do: string(value)

  defp integer(value) when is_integer(value), do: value
  defp integer(value) when is_binary(value), do: Wire.coerce_int64(value)
  defp integer(_value), do: 0

  defp optional_integer(nil), do: nil
  defp optional_integer(value), do: integer(value)

  defp boolean(value) when is_boolean(value), do: value
  defp boolean(_value), do: false
end
