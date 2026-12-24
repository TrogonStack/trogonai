defmodule DurableNats.Wire do
  @moduledoc false

  alias DurableNats.RetryAccounting

  @version "2026-04-01"
  @retry_policy_id_max_bytes 256
  @max_u64 18_446_744_073_709_551_615
  @min_i64 -9_223_372_036_854_775_808
  @max_i64 9_223_372_036_854_775_807
  @retry_after_max_ms RetryAccounting.retry_after_max_ms()
  @retry_failure_classes RetryAccounting.failure_classes()
  @task_parked_reasons ["version_unavailable"]
  @function_version_pattern ~r/\A[A-Za-z0-9_-]{1,64}\z/

  @doc "The current wire protocol version string."
  @spec version() :: String.t()
  def version, do: @version

  @doc "Return true when `value` is a valid deployment function version token."
  @spec valid_function_version?(term()) :: boolean()
  def valid_function_version?(value) when is_binary(value) do
    Regex.match?(@function_version_pattern, value)
  end

  def valid_function_version?(_value), do: false

  @doc "Validate an opaque deployment function version token."
  @spec validate_function_version(term()) :: :ok | {:error, :invalid_function_version}
  def validate_function_version(value) do
    if valid_function_version?(value) do
      :ok
    else
      {:error, :invalid_function_version}
    end
  end

  @typedoc "Wire envelope head (request)"
  @type request_head :: %{
          required(:corrId) => String.t(),
          required(:version) => String.t(),
          optional(:"workflow:origin") => String.t()
        }

  @typedoc "Wire envelope head (response)"
  @type response_head :: %{
          required(:corrId) => String.t(),
          required(:version) => String.t(),
          required(:status) => integer()
        }

  @typedoc "Full request envelope"
  @type envelope :: %{
          required(:kind) => String.t(),
          required(:head) => request_head(),
          required(:data) => map()
        }

  @typedoc "Full response envelope"
  @type response_envelope :: %{
          required(:kind) => String.t(),
          required(:head) => response_head(),
          required(:data) => term()
        }

  @typedoc "A Value on a promise (param or value field)"
  @type value :: %{optional(:data) => String.t(), optional(:headers) => map()} | %{}

  @typedoc "A DurablePromise"
  @type durable_promise :: %{
          required(:id) => String.t(),
          required(:state) => String.t(),
          required(:param) => value(),
          required(:value) => value(),
          required(:tags) => map(),
          required(:timeoutAt) => integer(),
          required(:createdAt) => integer(),
          optional(:settledAt) => integer(),
          optional(:settlementSeq) => integer()
        }

  @typedoc "A Task"
  @type task :: %{
          required(:id) => String.t(),
          required(:state) => String.t(),
          required(:version) => integer(),
          required(:resumes) => list(),
          optional(:ttl) => integer(),
          optional(:pid) => String.t(),
          optional(:attempt) => integer(),
          optional(:attemptCount) => non_neg_integer(),
          optional(:policyId) => String.t(),
          optional(:failureClass) => String.t(),
          optional(:nextRetryAt) => integer(),
          optional(:parked) => task_parking()
        }

  @typedoc "Diagnostics for a versioned task that was dispatched and not acquired."
  @type task_parking :: %{
          required(:reason) => String.t(),
          required(:function) => String.t(),
          required(:version) => String.t(),
          required(:subject) => String.t(),
          required(:dispatchCount) => non_neg_integer(),
          required(:lastDispatchAt) => integer()
        }

  @typedoc "Run-wide application retry state retained by the engine."
  @type retry_envelope :: %{
          optional(:attemptCount) => non_neg_integer(),
          optional(:policyId) => String.t(),
          optional(:failureClass) => String.t(),
          optional(:nextRetryAt) => integer()
        }

  @typedoc "Application retry decision carried by task.release."
  @type retry_decision :: %{
          required(:policyId) => String.t(),
          required(:failureClass) => String.t(),
          required(:retryAfter) => non_neg_integer()
        }

  @typedoc "A Schedule"
  @type schedule :: %{
          required(:id) => String.t(),
          required(:cron) => String.t(),
          required(:promiseId) => String.t(),
          required(:promiseTimeout) => integer(),
          required(:promiseParam) => value(),
          required(:promiseTags) => map(),
          required(:createdAt) => integer(),
          required(:nextRunAt) => integer(),
          optional(:lastRunAt) => integer()
        }

  @doc """
  Build a request envelope map ready for JSON encoding.

  The `workflow:origin` key is only included when `origin` is a non-empty string.
  """
  @spec build_envelope(String.t(), String.t(), map(), String.t(), keyword()) :: envelope()
  def build_envelope(kind, corr_id, data, origin, opts \\ []) do
    head =
      if origin != "" do
        %{corrId: corr_id, version: @version, "workflow:origin": origin}
      else
        %{corrId: corr_id, version: @version}
      end

    head =
      case Keyword.get(opts, :debug_time) do
        nil -> head
        debug_time -> Map.put(head, :"workflow:debug_time", debug_time)
      end

    %{kind: kind, head: head, data: data}
  end

  @doc "Decode a response envelope from a parsed JSON map."
  @spec decode_response(map()) :: response_envelope()
  def decode_response(raw) do
    head = raw["head"] || raw[:head] || %{}

    %{
      kind: raw["kind"] || raw[:kind] || "",
      head: %{
        corrId: head["corrId"] || head[:corrId] || "",
        version: head["version"] || head[:version] || @version,
        status: head["status"] || head[:status] || 200
      },
      data: raw["data"] || raw[:data]
    }
  end

  @doc """
  Normalize a Value map: drop empty `data` strings and empty `headers` maps.

  Returns `%{}` for an absent/nil value.
  """
  @spec normalize_value(term()) :: value()
  def normalize_value(nil), do: %{}
  def normalize_value(v) when not is_map(v), do: %{}

  def normalize_value(v) do
    result = %{}

    result =
      case Map.get(v, "data") || Map.get(v, :data) do
        nil -> result
        "" -> result
        d -> Map.put(result, :data, d)
      end

    result =
      case Map.get(v, "headers") || Map.get(v, :headers) do
        nil -> result
        h when map_size(h) == 0 -> result
        h -> Map.put(result, :headers, h)
      end

    result
  end

  @doc """
  Coerce proto3 JSON int64 fields: they arrive as quoted strings, but the
  engine response stores them as integers.  Accept both forms and return
  an integer. Returns 0 for nil or missing.
  """
  @spec coerce_int64(term()) :: integer()
  def coerce_int64(nil), do: 0
  def coerce_int64(n) when is_integer(n), do: n

  def coerce_int64(s) when is_binary(s) do
    case Integer.parse(s) do
      {n, ""} -> n
      _ -> 0
    end
  end

  def coerce_int64(_), do: 0

  @doc "Normalize a DurablePromise from the HTTP response body."
  @spec normalize_promise(term()) :: durable_promise() | nil
  def normalize_promise(nil), do: nil
  def normalize_promise(p) when not is_map(p), do: nil

  def normalize_promise(p) do
    base = %{
      id: p["id"] || p[:id] || "",
      state: p["state"] || p[:state] || "",
      param: normalize_value(p["param"] || p[:param]),
      value: normalize_value(p["value"] || p[:value]),
      tags: p["tags"] || p[:tags] || %{},
      timeoutAt: coerce_int64(p["timeoutAt"] || p[:timeoutAt]),
      createdAt: coerce_int64(p["createdAt"] || p[:createdAt])
    }

    base =
      case p["settledAt"] || p[:settledAt] do
        nil -> base
        v -> Map.put(base, :settledAt, coerce_int64(v))
      end

    put_optional_int64(base, p, "settlementSeq", :settlementSeq)
  end

  @doc """
  Normalize a Task from the HTTP response body.

  Returns `nil` when the optional retry envelope is malformed. Pass
  `proto_int64: true` for the Connect representation, where int64 fields may
  be decimal strings.
  """
  @spec normalize_task(term(), keyword()) :: task() | nil
  def normalize_task(task, opts \\ [])

  def normalize_task(nil, _opts), do: nil
  def normalize_task(t, _opts) when not is_map(t), do: nil

  def normalize_task(t, opts) do
    case decode_task(t, opts) do
      {:ok, task} -> task
      {:error, _reason} -> nil
    end
  end

  @doc false
  @spec decode_task(term(), keyword()) :: {:ok, task()} | {:error, term()}
  def decode_task(task, opts \\ [])

  def decode_task(t, _opts) when not is_map(t), do: {:error, {:invalid_task, :not_a_map}}

  def decode_task(t, opts) do
    with {:ok, envelope} <- decode_retry_envelope(t, opts),
         {:ok, parking} <- decode_task_parking(t, opts) do
      task =
        t
        |> task_base()
        |> put_task_optionals(t)
        |> Map.merge(envelope)
        |> put_task_parking(parking)

      {:ok, task}
    end
  end

  @doc false
  @spec decode_task_parking(map(), keyword()) ::
          {:ok, task_parking() | :missing} | {:error, term()}
  def decode_task_parking(source, opts \\ []) when is_map(source) do
    case fetch_field(source, "parked", :parked) do
      :missing ->
        {:ok, :missing}

      {:ok, nil} ->
        {:ok, :missing}

      {:ok, parked} when is_map(parked) ->
        decode_task_parking_fields(parked, opts)

      {:ok, _other} ->
        {:error, {:invalid_task_parking, :not_a_map}}
    end
  end

  defp decode_task_parking_fields(parked, opts) do
    with {:ok, reason} <-
           required_parking_field(parked, "reason", &decode_parking_reason/1),
         {:ok, function} <-
           required_parking_field(parked, "function", &decode_parking_string/1),
         {:ok, version} <-
           required_parking_field(parked, "version", &decode_parking_string/1),
         {:ok, subject} <-
           required_parking_field(parked, "subject", &decode_parking_string/1),
         {:ok, dispatch_count} <-
           optional_parking_field(
             parked,
             "dispatchCount",
             &decode_attempt_count(&1, opts),
             0
           ),
         {:ok, last_dispatch_at} <-
           optional_parking_field(
             parked,
             "lastDispatchAt",
             &decode_next_retry_at(&1, opts),
             0
           ) do
      {:ok,
       %{
         reason: reason,
         function: function,
         version: version,
         subject: subject,
         dispatchCount: dispatch_count,
         lastDispatchAt: last_dispatch_at
       }}
    end
  end

  defp required_parking_field(source, key, decoder) do
    case fetch_field(source, key, String.to_atom(key)) do
      :missing ->
        {:error, {:invalid_task_parking, {:missing_field, key}}}

      {:ok, nil} ->
        {:error, {:invalid_task_parking, {:missing_field, key}}}

      {:ok, value} ->
        case decoder.(value) do
          {:ok, decoded} -> {:ok, decoded}
          :error -> {:error, {:invalid_task_parking, key}}
        end
    end
  end

  defp optional_parking_field(source, key, decoder, default) do
    case fetch_field(source, key, String.to_atom(key)) do
      :missing ->
        {:ok, default}

      {:ok, nil} ->
        {:ok, default}

      {:ok, value} ->
        case decoder.(value) do
          {:ok, decoded} -> {:ok, decoded}
          :error -> {:error, {:invalid_task_parking, key}}
        end
    end
  end

  defp decode_parking_reason(value) when value in @task_parked_reasons, do: {:ok, value}
  defp decode_parking_reason(_value), do: :error

  defp decode_parking_string(value) when is_binary(value), do: {:ok, value}
  defp decode_parking_string(_value), do: :error

  defp put_task_parking(task, :missing), do: task
  defp put_task_parking(task, parking), do: Map.put(task, :parked, parking)

  @doc false
  @spec decode_retry_envelope(map(), keyword()) ::
          {:ok, retry_envelope()} | {:error, term()}
  def decode_retry_envelope(source, opts \\ []) when is_map(source) do
    with {:ok, attempt_count} <-
           optional_retry_field(
             source,
             "attemptCount",
             :attemptCount,
             &decode_attempt_count(&1, opts)
           ),
         {:ok, policy_id} <-
           optional_retry_field(source, "policyId", :policyId, &decode_policy_id/1),
         {:ok, failure_class} <-
           optional_retry_field(source, "failureClass", :failureClass, &decode_failure_class/1),
         {:ok, next_retry_at} <-
           optional_retry_field(
             source,
             "nextRetryAt",
             :nextRetryAt,
             &decode_next_retry_at(&1, opts)
           ) do
      envelope =
        %{}
        |> put_envelope(:attemptCount, attempt_count)
        |> put_envelope(:policyId, policy_id)
        |> put_envelope(:failureClass, failure_class)
        |> put_envelope(:nextRetryAt, next_retry_at)

      {:ok, envelope}
    end
  end

  @doc false
  @spec normalize_retry_decision(term()) ::
          :none | {:ok, retry_decision()} | {:error, term()}
  def normalize_retry_decision(nil), do: :none

  def normalize_retry_decision(decision) when not is_map(decision),
    do: {:error, {:invalid_retry_decision, :not_a_map}}

  def normalize_retry_decision(decision) do
    with {:ok, policy_id} <-
           required_decision_field(decision, "policyId", :policyId, &decode_policy_id/1),
         {:ok, failure_class} <-
           required_decision_field(
             decision,
             "failureClass",
             :failureClass,
             &decode_failure_class/1
           ),
         {:ok, retry_after} <-
           required_decision_field(decision, "retryAfter", :retryAfter, &decode_retry_after/1) do
      {:ok,
       %{
         "policyId" => policy_id,
         "failureClass" => failure_class,
         "retryAfter" => retry_after
       }}
    end
  end

  @doc false
  @spec decode_retry_decision(term()) ::
          :none | {:ok, retry_decision()} | {:error, term()}
  def decode_retry_decision(decision), do: normalize_retry_decision(decision)

  defp task_base(t) do
    %{
      id: t["id"] || t[:id] || "",
      state: t["state"] || t[:state] || "",
      version: t["version"] || t[:version] || 0,
      resumes: t["resumes"] || t[:resumes] || []
    }
  end

  defp put_task_optionals(base, source) do
    base =
      case fetch_field(source, "ttl", :ttl) do
        :missing -> base
        {:ok, nil} -> base
        {:ok, value} -> Map.put(base, :ttl, coerce_int64(value))
      end

    base = put_optional_int64(base, source, "attempt", :attempt)

    case fetch_field(source, "pid", :pid) do
      :missing -> base
      {:ok, nil} -> base
      {:ok, pid} -> Map.put(base, :pid, pid)
    end
  end

  defp fetch_field(source, string_key, atom_key) do
    cond do
      Map.has_key?(source, string_key) -> {:ok, Map.get(source, string_key)}
      Map.has_key?(source, atom_key) -> {:ok, Map.get(source, atom_key)}
      true -> :missing
    end
  end

  defp optional_retry_field(source, string_key, atom_key, decoder) do
    case fetch_field(source, string_key, atom_key) do
      :missing ->
        {:ok, :missing}

      {:ok, nil} ->
        {:ok, :missing}

      {:ok, value} ->
        case decoder.(value) do
          {:ok, decoded} -> {:ok, decoded}
          :error -> {:error, {:invalid_retry_envelope, string_key}}
        end
    end
  end

  defp required_decision_field(source, string_key, atom_key, decoder) do
    case fetch_field(source, string_key, atom_key) do
      :missing ->
        {:error, {:missing_retry_decision_field, string_key}}

      {:ok, value} ->
        case decoder.(value) do
          {:ok, decoded} -> {:ok, decoded}
          :error -> {:error, {:invalid_retry_decision_field, string_key}}
        end
    end
  end

  defp put_envelope(envelope, _key, :missing), do: envelope
  defp put_envelope(envelope, key, value), do: Map.put(envelope, key, value)

  defp decode_attempt_count(value, _opts)
       when is_integer(value) and value >= 0 and value <= @max_u64,
       do: {:ok, value}

  defp decode_attempt_count(value, opts) when is_binary(value) do
    if Keyword.get(opts, :proto_int64, false) and Regex.match?(~r/^\d+$/, value) do
      parse_bounded_integer(value, 0, @max_u64)
    else
      :error
    end
  end

  defp decode_attempt_count(_value, _opts), do: :error

  defp decode_policy_id(value)
       when is_binary(value) and byte_size(value) > 0 and
              byte_size(value) <= @retry_policy_id_max_bytes do
    if String.contains?(value, <<0>>), do: :error, else: {:ok, value}
  end

  defp decode_policy_id(_value), do: :error

  defp decode_failure_class(value) when value in @retry_failure_classes, do: {:ok, value}
  defp decode_failure_class(_value), do: :error

  defp decode_next_retry_at(value, _opts)
       when is_integer(value) and value >= @min_i64 and value <= @max_i64,
       do: {:ok, value}

  defp decode_next_retry_at(value, opts) when is_binary(value) do
    if Keyword.get(opts, :proto_int64, false) and Regex.match?(~r/^-?\d+$/, value) do
      parse_bounded_integer(value, @min_i64, @max_i64)
    else
      :error
    end
  end

  defp decode_next_retry_at(_value, _opts), do: :error

  defp decode_retry_after(value)
       when is_integer(value) and value >= 0 and value <= @retry_after_max_ms,
       do: {:ok, value}

  defp decode_retry_after(_value), do: :error

  defp parse_bounded_integer(value, min, max) do
    case Integer.parse(value) do
      {integer, ""} when integer >= min and integer <= max -> {:ok, integer}
      _ -> :error
    end
  end

  defp put_optional_int64(base, source, string_key, atom_key) do
    case Map.get(source, string_key) || Map.get(source, atom_key) do
      nil ->
        base

      value ->
        case optional_int64(value) do
          nil -> base
          integer -> Map.put(base, atom_key, integer)
        end
    end
  end

  defp optional_int64(value) when is_integer(value) and value >= 0, do: value

  defp optional_int64(value) when is_binary(value) do
    case Integer.parse(value) do
      {integer, ""} when integer >= 0 -> integer
      _ -> nil
    end
  end

  defp optional_int64(_value), do: nil

  @doc "Normalize a Schedule from the HTTP response body."
  @spec normalize_schedule(term()) :: schedule() | nil
  def normalize_schedule(nil), do: nil
  def normalize_schedule(s) when not is_map(s), do: nil

  def normalize_schedule(s) do
    base = %{
      id: s["id"] || s[:id] || "",
      cron: s["cron"] || s[:cron] || "",
      promiseId: s["promiseId"] || s[:promiseId] || "",
      promiseTimeout: coerce_int64(s["promiseTimeout"] || s[:promiseTimeout]),
      promiseParam: normalize_value(s["promiseParam"] || s[:promiseParam]),
      promiseTags: s["promiseTags"] || s[:promiseTags] || %{},
      createdAt: coerce_int64(s["createdAt"] || s[:createdAt]),
      nextRunAt: coerce_int64(s["nextRunAt"] || s[:nextRunAt])
    }

    case s["lastRunAt"] || s[:lastRunAt] do
      nil -> base
      v -> Map.put(base, :lastRunAt, coerce_int64(v))
    end
  end

  @doc "Return true if the promise state is settled (not pending)."
  @spec settled?(durable_promise()) :: boolean()
  def settled?(%{state: "pending"}), do: false
  def settled?(%{state: _}), do: true

  @lifecycle_settlement_states ["rejected_timedout", "rejected_canceled"]

  @doc """
  Return true when a settlement is an engine lifecycle outcome.

  Timeout and cancellation settlements carry an empty Value. They are
  lifecycle outcomes, not application failures, and must never be decoded as
  protected payloads.
  """
  @spec lifecycle_settlement?(term(), term()) :: boolean()
  def lifecycle_settlement?(state, value) when state in @lifecycle_settlement_states do
    empty_value?(value)
  end

  def lifecycle_settlement?(_state, _value), do: false

  @doc "Return true when `value` is the protocol's empty Value marker."
  @spec empty_value?(term()) :: boolean()
  def empty_value?(nil), do: true

  def empty_value?(value) when is_map(value) do
    headers = Map.get(value, :headers) || Map.get(value, "headers")
    data = Map.get(value, :data) || Map.get(value, "data")
    (is_nil(headers) or headers == %{}) and (is_nil(data) or data == "")
  end

  def empty_value?(_value), do: false

  @doc "Return true if the promise state is resolved."
  @spec resolved?(durable_promise()) :: boolean()
  def resolved?(%{state: "resolved"}), do: true
  def resolved?(_), do: false
end
