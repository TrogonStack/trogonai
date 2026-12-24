defmodule DurableNats.Cancellation.Reason do
  @moduledoc "The versioned reason attached to a cancellation record."

  defstruct version: 1,
            code: "",
            detail: "",
            requester: nil,
            requester_authenticated: false,
            requested_at: 0

  @type t :: %__MODULE__{
          version: integer(),
          code: String.t(),
          detail: String.t(),
          requester: String.t() | nil,
          requester_authenticated: boolean(),
          requested_at: integer()
        }
end

defmodule DurableNats.Cancellation.Lease do
  @moduledoc "The lease holder recorded when cancellation won."

  defstruct pid: "", version: 0

  @type t :: %__MODULE__{pid: String.t(), version: integer()}
end

defmodule DurableNats.Cancellation.Effect do
  @moduledoc "The best known external-effect outcome."

  defstruct certainty: "unknown", evidence: nil

  @type certainty :: String.t()
  @type t :: %__MODULE__{certainty: certainty(), evidence: String.t() | nil}
end

defmodule DurableNats.Cancellation.Cleanup do
  @moduledoc "The worker cleanup outcome reported with an acknowledgement."

  defstruct outcome: "skipped"

  @type t :: %__MODULE__{outcome: String.t()}
end

defmodule DurableNats.Cancellation.WorkerAck do
  @moduledoc "The worker acknowledgement retained on a cancellation record."

  defstruct pid: "",
            version: 0,
            effect: %DurableNats.Cancellation.Effect{},
            cleanup: %DurableNats.Cancellation.Cleanup{},
            acknowledged_at: 0

  @type t :: %__MODULE__{
          pid: String.t(),
          version: integer(),
          effect: DurableNats.Cancellation.Effect.t(),
          cleanup: DurableNats.Cancellation.Cleanup.t(),
          acknowledged_at: integer()
        }
end

defmodule DurableNats.Cancellation.ChildSummary do
  @moduledoc "A bounded normal-child entry in a cancellation record."

  defstruct id: "", state: "", canceled: false, cancel_id: nil, stage: nil

  @type t :: %__MODULE__{
          id: String.t(),
          state: String.t(),
          canceled: boolean(),
          cancel_id: String.t() | nil,
          stage: String.t() | nil
        }
end

defmodule DurableNats.Cancellation.DetachedSummary do
  @moduledoc "A bounded detached-child entry in a cancellation record."

  defstruct id: "", state: ""

  @type t :: %__MODULE__{id: String.t(), state: String.t()}
end

defmodule DurableNats.Cancellation.Reconciliation do
  @moduledoc "The caller's external-effect reconciliation."

  defstruct outcome: "no_effect", evidence: "", reconciled_at: 0

  @type t :: %__MODULE__{
          outcome: String.t(),
          evidence: String.t(),
          reconciled_at: integer()
        }
end

defmodule DurableNats.Cancellation.Record do
  @moduledoc "One durable cancellation record for one run."

  defstruct id: "",
            cancel_id: "",
            root_id: "",
            root_cancel_id: "",
            stage: "accepted",
            winner: "canceled",
            reason: %DurableNats.Cancellation.Reason{},
            lease: nil,
            worker: nil,
            effect: %DurableNats.Cancellation.Effect{},
            children: [],
            detached: [],
            children_truncated: false,
            detached_truncated: false,
            accepted_at: 0,
            worker_observed_at: nil,
            acknowledged_at: nil,
            reconciled_at: nil,
            reconciliation: nil,
            root_state: "",
            settled_at: nil,
            intent_digest: "",
            ack_digest: nil,
            reconcile_digest: nil

  @type t :: %__MODULE__{
          id: String.t(),
          cancel_id: String.t(),
          root_id: String.t(),
          root_cancel_id: String.t(),
          stage: String.t(),
          winner: String.t(),
          reason: DurableNats.Cancellation.Reason.t(),
          lease: DurableNats.Cancellation.Lease.t() | nil,
          worker: DurableNats.Cancellation.WorkerAck.t() | nil,
          effect: DurableNats.Cancellation.Effect.t(),
          children: [DurableNats.Cancellation.ChildSummary.t()],
          detached: [DurableNats.Cancellation.DetachedSummary.t()],
          children_truncated: boolean(),
          detached_truncated: boolean(),
          accepted_at: integer(),
          worker_observed_at: integer() | nil,
          acknowledged_at: integer() | nil,
          reconciled_at: integer() | nil,
          reconciliation: DurableNats.Cancellation.Reconciliation.t() | nil,
          root_state: String.t(),
          settled_at: integer() | nil,
          intent_digest: String.t(),
          ack_digest: String.t() | nil,
          reconcile_digest: String.t() | nil
        }
end

defmodule DurableNats.Cancellation.Notice do
  @moduledoc "A cancellation observation carried by a heartbeat response."

  defstruct id: "",
            cancel_id: "",
            stage: "accepted",
            reason: %DurableNats.Cancellation.Reason{},
            lease: nil,
            effect: %DurableNats.Cancellation.Effect{},
            accepted_at: 0,
            worker_observed_at: nil

  @type t :: %__MODULE__{
          id: String.t(),
          cancel_id: String.t(),
          stage: String.t(),
          reason: DurableNats.Cancellation.Reason.t(),
          lease: DurableNats.Cancellation.Lease.t() | nil,
          effect: DurableNats.Cancellation.Effect.t(),
          accepted_at: integer(),
          worker_observed_at: integer() | nil
        }
end

defmodule DurableNats.Cancellation.Result do
  @moduledoc "A cancellation record and the root promise returned with it."

  defstruct cancellation: %DurableNats.Cancellation.Record{},
            promise: nil,
            created: nil,
            record: nil,
            root_promise: nil

  @type t :: %__MODULE__{
          cancellation: DurableNats.Cancellation.Record.t(),
          promise: DurableNats.Wire.durable_promise() | nil,
          created: boolean() | nil,
          record: DurableNats.Cancellation.Record.t() | nil,
          root_promise: DurableNats.Wire.durable_promise() | nil
        }

  @doc "Alias for the cancellation record."
  @spec record(t()) :: DurableNats.Cancellation.Record.t()
  def record(%__MODULE__{cancellation: record}), do: record
end

defmodule DurableNats.Cancellation do
  @moduledoc """
  Durable run cancellation operations.

  The operations use the Connect transport by default. Pass
  `transport: :nats` to use the NATS request transport, or a two-arity
  transport function for an existing request path.
  """

  alias DurableNats.{
    CancellationNotFoundError,
    Client,
    NatsTransport,
    Wire
  }

  @reason_version 1
  @send_attempts 3
  @outcomes ~w(no_effect effect_kept effect_reverted)

  @type transport :: :connect | :nats | (String.t(), map() -> term())

  @doc "Return the reason envelope version written by the engine."
  @spec reason_version() :: pos_integer()
  def reason_version, do: @reason_version

  @doc """
  Cancel a run.

  `code` is required. Options are `:detail`, `:requester`, `:cancel_id`,
  `:transport`, and `:retry`. When `:cancel_id` is absent, one identity is
  generated for this call and reused for every transport retry.
  """
  @spec request(Client.t(), String.t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def request(%Client{} = client, run_id, code, opts \\ [])
      when is_binary(run_id) and is_binary(code) do
    detail = Keyword.get(opts, :detail, "")
    requester = Keyword.get(opts, :requester)
    cancel_id = Keyword.get(opts, :cancel_id) || new_cancel_id()

    data =
      %{
        "id" => run_id,
        "cancelId" => cancel_id,
        "reason" => %{
          "version" => @reason_version,
          "code" => code,
          "detail" => detail
        }
      }
      |> put_optional("requester", requester)

    case send(client, "cancel.request", data, opts) do
      {:ok, response} -> result(response, "cancel.request", true)
      {:error, reason} -> {:error, map_error(reason, data, client, run_id, opts)}
    end
  end

  @doc "Alias for `request/4`."
  @spec cancel(Client.t(), String.t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def cancel(client, run_id, code, opts \\ []), do: request(client, run_id, code, opts)

  @doc "Read a run's cancellation record and root promise."
  @spec get(Client.t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def get(%Client{} = client, run_id, opts \\ []) when is_binary(run_id) do
    data = %{"id" => run_id}

    case send(client, "cancel.get", data, opts) do
      {:ok, response} -> result(response, "cancel.get", false)
      {:error, reason} -> {:error, map_error(reason, data, client, run_id, opts)}
    end
  end

  @doc "Alias for `get/3`."
  @spec read(Client.t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def read(client, run_id, opts \\ []), do: get(client, run_id, opts)

  @doc """
  Reconcile the external effect of a canceled run.

  `outcome` is `no_effect`, `effect_kept`, or `effect_reverted`.
  """
  @spec reconcile(Client.t(), String.t(), String.t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def reconcile(%Client{} = client, run_id, outcome, evidence \\ "", opts \\ [])
      when is_binary(run_id) and is_binary(outcome) and is_binary(evidence) do
    if outcome in @outcomes do
      data = %{"id" => run_id, "outcome" => outcome, "evidence" => evidence}

      case send(client, "cancel.reconcile", data, opts) do
        {:ok, response} -> result(response, "cancel.reconcile", false)
        {:error, reason} -> {:error, map_error(reason, data, client, run_id, opts)}
      end
    else
      {:error, {:invalid_reconcile_outcome, outcome}}
    end
  end

  @doc false
  @spec ack(
          Client.t(),
          String.t(),
          String.t(),
          integer(),
          Cancellation.Effect.t() | map(),
          Cancellation.Cleanup.t() | map(),
          keyword()
        ) :: {:ok, Cancellation.Result.t()} | {:error, term()}
  def ack(%Client{} = client, run_id, pid, version, effect, cleanup, opts \\ [])
      when is_binary(run_id) and is_binary(pid) and is_integer(version) do
    data = %{
      "id" => run_id,
      "pid" => pid,
      "version" => version,
      "effect" => effect_map(effect),
      "cleanup" => cleanup_map(cleanup)
    }

    case send(client, "cancel.ack", data, opts) do
      {:ok, response} -> result(response, "cancel.ack", false)
      {:error, reason} -> {:error, map_error(reason, data, client, run_id, opts)}
    end
  end

  @doc false
  @spec notices(term()) :: [Cancellation.Notice.t()]
  def notices(data) do
    data
    |> value("cancellations", :cancellations)
    |> case do
      list when is_list(list) -> Enum.map(list, &normalize_notice/1)
      _ -> []
    end
  end

  @doc false
  @spec normalize_notice(map()) :: Cancellation.Notice.t()
  def normalize_notice(notice) when is_map(notice) do
    %DurableNats.Cancellation.Notice{
      id: string(value(notice, "id", :id)),
      cancel_id: string(value(notice, "cancelId", :cancelId)),
      stage: string(value(notice, "stage", :stage)),
      reason: normalize_reason(value(notice, "reason", :reason)),
      lease: normalize_lease(value(notice, "lease", :lease)),
      effect: normalize_effect(value(notice, "effect", :effect)),
      accepted_at: integer(value(notice, "acceptedAt", :acceptedAt)),
      worker_observed_at: optional_integer(value(notice, "workerObservedAt", :workerObservedAt))
    }
  end

  @doc false
  @spec normalize_record(map()) :: Cancellation.Record.t()
  def normalize_record(record) when is_map(record) do
    %DurableNats.Cancellation.Record{
      id: string(value(record, "id", :id)),
      cancel_id: string(value(record, "cancelId", :cancelId)),
      root_id: string(value(record, "rootId", :rootId)),
      root_cancel_id: string(value(record, "rootCancelId", :rootCancelId)),
      stage: string(value(record, "stage", :stage)),
      winner: string(value(record, "winner", :winner)),
      reason: normalize_reason(value(record, "reason", :reason)),
      lease: normalize_lease(value(record, "lease", :lease)),
      worker: normalize_worker(value(record, "worker", :worker)),
      effect: normalize_effect(value(record, "effect", :effect)),
      children:
        record
        |> value("children", :children)
        |> list()
        |> Enum.map(&normalize_child/1),
      detached:
        record
        |> value("detached", :detached)
        |> list()
        |> Enum.map(&normalize_detached/1),
      children_truncated: boolean(value(record, "childrenTruncated", :childrenTruncated)),
      detached_truncated: boolean(value(record, "detachedTruncated", :detachedTruncated)),
      accepted_at: integer(value(record, "acceptedAt", :acceptedAt)),
      worker_observed_at: optional_integer(value(record, "workerObservedAt", :workerObservedAt)),
      acknowledged_at: optional_integer(value(record, "acknowledgedAt", :acknowledgedAt)),
      reconciled_at: optional_integer(value(record, "reconciledAt", :reconciledAt)),
      reconciliation: normalize_reconciliation(value(record, "reconciliation", :reconciliation)),
      root_state: string(value(record, "rootState", :rootState)),
      settled_at: optional_integer(value(record, "settledAt", :settledAt)),
      intent_digest: string(value(record, "intentDigest", :intentDigest)),
      ack_digest: optional_string(value(record, "ackDigest", :ackDigest)),
      reconcile_digest: optional_string(value(record, "reconcileDigest", :reconcileDigest))
    }
  end

  @doc false
  @spec normalize_effect(term()) :: Cancellation.Effect.t()
  def normalize_effect(nil), do: %DurableNats.Cancellation.Effect{}

  def normalize_effect(%DurableNats.Cancellation.Effect{} = effect), do: effect

  def normalize_effect(effect) when is_map(effect) do
    %DurableNats.Cancellation.Effect{
      certainty: string(value(effect, "certainty", :certainty)),
      evidence: optional_string(value(effect, "evidence", :evidence))
    }
  end

  def normalize_effect(_effect), do: %DurableNats.Cancellation.Effect{}

  @doc false
  @spec effect_map(Cancellation.Effect.t() | map() | {atom() | String.t(), String.t()}) ::
          map()
  def effect_map({certainty, evidence}) do
    %{"certainty" => to_string(certainty), "evidence" => evidence}
  end

  def effect_map(%DurableNats.Cancellation.Effect{} = effect) do
    %{"certainty" => effect.certainty, "evidence" => effect.evidence}
    |> reject_nil_values()
  end

  def effect_map(effect) when is_map(effect) do
    %{
      "certainty" => to_string(value(effect, "certainty", :certainty)),
      "evidence" => value(effect, "evidence", :evidence)
    }
    |> reject_nil_values()
  end

  @doc false
  @spec cleanup_map(Cancellation.Cleanup.t() | map() | String.t() | atom()) :: map()
  def cleanup_map(%DurableNats.Cancellation.Cleanup{outcome: outcome}),
    do: %{"outcome" => outcome}

  def cleanup_map(outcome) when is_binary(outcome), do: %{"outcome" => outcome}
  def cleanup_map(outcome) when is_atom(outcome), do: %{"outcome" => Atom.to_string(outcome)}

  def cleanup_map(cleanup) when is_map(cleanup) do
    %{"outcome" => to_string(value(cleanup, "outcome", :outcome))}
  end

  @doc false
  @spec request_transport(Client.t(), transport(), String.t(), map(), keyword()) ::
          {:ok, term()} | {:error, term()}
  def request_transport(%Client{} = client, transport, kind, data, opts \\ []) do
    request_fun =
      case transport do
        :connect ->
          fn request_kind, request_data ->
            Client.raw_request(client, request_kind, request_data)
          end

        :nats ->
          fn request_kind, request_data ->
            NatsTransport.request(
              client,
              request_kind,
              request_data,
              client.request_timeout_ms,
              opts
            )
          end

        fun when is_function(fun, 2) ->
          fun

        other ->
          fn _request_kind, _request_data ->
            {:error, {:invalid_cancellation_transport, other}}
          end
      end

    send_with_retry(request_fun, kind, data, Keyword.get(opts, :retry, true))
  end

  defp send(client, kind, data, opts) do
    transport = Keyword.get(opts, :transport, :connect)
    request_transport(client, transport, kind, data, opts)
  end

  defp send_with_retry(request_fun, kind, data, retry?) do
    attempts = if retry?, do: @send_attempts, else: 1
    do_send_with_retry(request_fun, kind, data, attempts, 10)
  end

  defp do_send_with_retry(request_fun, kind, data, attempts, delay) do
    case request_fun.(kind, data) do
      {:ok, _response} = ok ->
        ok

      {:error, reason} = error ->
        if attempts > 1 and Client.infrastructure_error?(reason) do
          :timer.sleep(delay)
          do_send_with_retry(request_fun, kind, data, attempts - 1, min(delay * 2, 100))
        else
          error
        end

      other ->
        other
    end
  end

  defp result(response, kind, include_created?) do
    data = Map.get(response, :data) || Map.get(response, "data")
    raw_record = value(data, "cancellation", :cancellation)

    if is_map(raw_record) do
      record = normalize_record(raw_record)
      promise = data |> value("promise", :promise) |> Wire.normalize_promise()

      created =
        if include_created? do
          case value(data, "created", :created) do
            nil -> false
            created -> boolean(created)
          end
        end

      {:ok,
       %DurableNats.Cancellation.Result{
         cancellation: record,
         promise: promise,
         created: created,
         record: record,
         root_promise: promise
       }}
    else
      {:error, {:malformed_cancellation_reply, kind, data}}
    end
  end

  defp map_error(reason, request_data, client, run_id, opts) do
    case DurableNats.Cancellation.Error.from_reason(reason, request_data) do
      nil ->
        reason

      %{record: nil, code: code} = error
      when code in ["cancel_id_conflict", "ack_conflict", "reconcile_conflict"] ->
        case fetch_retained_record(client, run_id, opts) do
          nil -> error
          record -> %{error | record: record, cancellation: record}
        end

      error ->
        error
    end
  end

  defp fetch_retained_record(client, run_id, opts) do
    case send(client, "cancel.get", %{"id" => run_id}, Keyword.put(opts, :retry, false)) do
      {:ok, response} ->
        case result(response, "cancel.get", false) do
          {:ok, %DurableNats.Cancellation.Result{cancellation: record}} -> record
          _ -> nil
        end

      {:error, _reason} ->
        nil
    end
  end

  defp normalize_reason(nil), do: %DurableNats.Cancellation.Reason{}

  defp normalize_reason(reason) when is_map(reason) do
    %DurableNats.Cancellation.Reason{
      version: integer(value(reason, "version", :version)),
      code: string(value(reason, "code", :code)),
      detail: string(value(reason, "detail", :detail)),
      requester: optional_string(value(reason, "requester", :requester)),
      requester_authenticated:
        boolean(value(reason, "requesterAuthenticated", :requesterAuthenticated)),
      requested_at: integer(value(reason, "requestedAt", :requestedAt))
    }
  end

  defp normalize_lease(nil), do: nil

  defp normalize_lease(lease) when is_map(lease) do
    %DurableNats.Cancellation.Lease{
      pid: string(value(lease, "pid", :pid)),
      version: integer(value(lease, "version", :version))
    }
  end

  defp normalize_lease(_lease), do: nil

  defp normalize_worker(nil), do: nil

  defp normalize_worker(worker) when is_map(worker) do
    %DurableNats.Cancellation.WorkerAck{
      pid: string(value(worker, "pid", :pid)),
      version: integer(value(worker, "version", :version)),
      effect: normalize_effect(value(worker, "effect", :effect)),
      cleanup: normalize_cleanup(value(worker, "cleanup", :cleanup)),
      acknowledged_at: integer(value(worker, "acknowledgedAt", :acknowledgedAt))
    }
  end

  defp normalize_worker(_worker), do: nil

  defp normalize_cleanup(nil), do: %DurableNats.Cancellation.Cleanup{}

  defp normalize_cleanup(cleanup) when is_map(cleanup) do
    %DurableNats.Cancellation.Cleanup{outcome: string(value(cleanup, "outcome", :outcome))}
  end

  defp normalize_cleanup(_cleanup), do: %DurableNats.Cancellation.Cleanup{}

  defp normalize_child(child) when is_map(child) do
    %DurableNats.Cancellation.ChildSummary{
      id: string(value(child, "id", :id)),
      state: string(value(child, "state", :state)),
      canceled: boolean(value(child, "canceled", :canceled)),
      cancel_id: optional_string(value(child, "cancelId", :cancelId)),
      stage: optional_string(value(child, "stage", :stage))
    }
  end

  defp normalize_child(_child), do: %DurableNats.Cancellation.ChildSummary{}

  defp normalize_detached(child) when is_map(child) do
    %DurableNats.Cancellation.DetachedSummary{
      id: string(value(child, "id", :id)),
      state: string(value(child, "state", :state))
    }
  end

  defp normalize_detached(_child), do: %DurableNats.Cancellation.DetachedSummary{}

  defp normalize_reconciliation(nil), do: nil

  defp normalize_reconciliation(reconciliation) when is_map(reconciliation) do
    %DurableNats.Cancellation.Reconciliation{
      outcome: string(value(reconciliation, "outcome", :outcome)),
      evidence: string(value(reconciliation, "evidence", :evidence)),
      reconciled_at: integer(value(reconciliation, "reconciledAt", :reconciledAt))
    }
  end

  defp normalize_reconciliation(_reconciliation), do: nil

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
  defp optional_string(value), do: string(value)

  defp integer(value) when is_integer(value), do: value
  defp integer(value) when is_binary(value), do: Wire.coerce_int64(value)
  defp integer(_value), do: 0

  defp optional_integer(nil), do: nil
  defp optional_integer(value), do: integer(value)

  defp boolean(value) when is_boolean(value), do: value
  defp boolean(_value), do: false

  defp put_optional(map, _key, nil), do: map
  defp put_optional(map, key, value), do: Map.put(map, key, value)

  defp reject_nil_values(map) do
    Map.reject(map, fn {_key, value} -> is_nil(value) end)
  end

  defp new_cancel_id do
    :crypto.strong_rand_bytes(16) |> Base.encode16(case: :lower)
  end

  @doc false
  @spec not_found_error?(term()) :: boolean()
  def not_found_error?(%CancellationNotFoundError{}), do: true
  def not_found_error?(_error), do: false
end
