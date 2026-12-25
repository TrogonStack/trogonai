defmodule DurableNats.Client do
  @moduledoc false

  alias DurableNats.{
    Cancellation,
    Codec,
    Compensation,
    ConnectTransport,
    EngineDiscovery,
    EngineInfo,
    ExternalWait,
    LazyNats,
    PayloadLimit,
    PayloadProtection,
    PayloadTooLargeError,
    UnsupportedEnvelope,
    Wire
  }

  @max_i64 9_223_372_036_854_775_807
  @default_timeout_ms 24 * 60 * 60 * 1_000
  @default_request_timeout_ms 30_000
  @default_http_body_limit 4_194_304
  @no_value :__durable_nats_no_value__
  @recognized_statuses [0, 200, 300, 400, 403, 404, 408, 409, 410, 422, 429, 500, 501, 503]
  @recognized_http_statuses [200, 400, 403, 404, 408, 409, 422, 429, 500, 501, 503]

  @typedoc "Client connection struct"
  @type t :: %__MODULE__{
          http_url: String.t(),
          lazy_nats: LazyNats.t(),
          group: String.t(),
          origin: String.t(),
          request_timeout_ms: pos_integer(),
          http_body_limit: pos_integer(),
          transport: (String.t(), map() -> {:ok, map()} | {:error, term()}) | nil,
          nats_ownership: LazyNats.ownership(),
          request_observer: pid() | nil,
          clock_ms: (-> integer()) | nil,
          capabilities: map() | MapSet.t(String.t()) | nil,
          payload_protection: PayloadProtection.t() | nil
        }

  defstruct http_url: nil,
            lazy_nats: nil,
            group: nil,
            origin: nil,
            request_timeout_ms: @default_request_timeout_ms,
            http_body_limit: @default_http_body_limit,
            transport: nil,
            nats_ownership: :owned,
            request_observer: nil,
            clock_ms: nil,
            capabilities: nil,
            payload_protection: nil

  @doc """
  Connect to a durable-nats server.

  Both `nats_url` and `http_url` are required. All RPC requests are sent over
  HTTP via `ConnectTransport`. NATS is used for push subscriptions (listener
  fast path) and is connected lazily on first use.

  Options:
    - `group` (String.t()) - worker group name, defaults to `"default"`
    - `pid` (String.t()) - worker process ID (optional, for worker use)
    - `request_timeout_ms` (pos_integer()) - complete Connect request budget,
      defaults to 30 seconds
    - `http_body_limit` (pos_integer()) - Connect request body limit in bytes,
      defaults to 4,194,304
    - `nats_connection` (pid()) - an application-owned Gnat connection. The
      client uses it for subscriptions and never closes it. When absent, the
      client creates and owns the connection.
    - `payload_protection` - a `DurableNats.PayloadProtection` value or the
      equivalent map, keyed by origin. The `group` selects the origin.

  There is no application-config or environment lookup. An explicit
  `nats_connection` takes precedence over `nats_url` for the connection. The
  `nats_url` remains required for the address and diagnostics.
  """
  @spec connect(String.t(), String.t(), keyword()) :: {:ok, t()} | {:error, term()}
  def connect(nats_url, http_url, opts \\ []) when is_binary(nats_url) and is_binary(http_url) do
    group = Keyword.get(opts, :group, "default")
    request_timeout_ms = Keyword.get(opts, :request_timeout_ms, @default_request_timeout_ms)
    http_body_limit = Keyword.get(opts, :http_body_limit, @default_http_body_limit)
    nats_connection = Keyword.get(opts, :nats_connection)
    payload_protection = Keyword.get(opts, :payload_protection)

    with {:ok, request_timeout_ms} <- validate_request_timeout(request_timeout_ms),
         {:ok, http_body_limit} <- validate_http_body_limit(http_body_limit),
         {:ok, payload_protection} <- normalize_protection(payload_protection),
         {:ok, lazy_nats} <- start_nats(nats_url, nats_connection) do
      client = %__MODULE__{
        http_url: String.trim_trailing(http_url, "/"),
        lazy_nats: lazy_nats,
        group: group,
        origin: group,
        request_timeout_ms: request_timeout_ms,
        http_body_limit: http_body_limit,
        nats_ownership: if(nats_connection, do: :external, else: :owned),
        payload_protection: payload_protection
      }

      {:ok, client}
    end
  end

  defp start_nats(nats_url, nil), do: LazyNats.start_link(nats_url: nats_url)

  defp start_nats(nats_url, connection) when is_pid(connection) do
    LazyNats.start_link(nats_url: nats_url, connection: connection, ownership: :external)
  end

  defp start_nats(_nats_url, connection), do: {:error, {:invalid_nats_connection, connection}}

  defp normalize_protection(nil), do: {:ok, nil}
  defp normalize_protection(%PayloadProtection{} = protection), do: {:ok, protection}

  defp normalize_protection(value) do
    {:ok, PayloadProtection.new(value)}
  rescue
    exception -> {:error, exception}
  end

  @doc "Bind a durable object to this origin and key. Pass `transport: :nats` to use NATS."
  @spec object(t(), DurableNats.Object.t(), String.t(), keyword()) ::
          DurableNats.Object.Handle.t()
  def object(%__MODULE__{} = client, definition, key, opts \\ []),
    do: DurableNats.Object.bind(client, definition, key, opts)

  @doc "Bind an actor address without loading its handlers. Pass `transport: :nats` to use NATS."
  @spec actor(t(), String.t(), String.t(), keyword()) :: DurableNats.ActorClient.t()
  def actor(%__MODULE__{} = client, name, key, opts \\ []),
    do: DurableNats.ActorClient.bind(client, name, key, opts)

  @doc "Stop the client, releasing the NATS connection."
  @spec stop(t()) :: :ok
  def stop(%__MODULE__{lazy_nats: nil}), do: :ok

  def stop(%__MODULE__{lazy_nats: lazy_nats}) do
    LazyNats.stop(lazy_nats)
    :ok
  end

  @doc false
  @spec now_ms(t()) :: integer()
  def now_ms(%__MODULE__{clock_ms: nil}), do: System.system_time(:millisecond)
  def now_ms(%__MODULE__{clock_ms: clock}) when is_function(clock, 0), do: clock.()

  @doc """
  Return discovery metadata from the engine instance that answers.

  The default `:connect` transport uses the same Connect HTTP request path as
  the rest of the client. Pass `transport: :nats` to use the NATS request path.
  The response is scoped to the answering process, not the whole deployment.
  """
  @spec engine_info(t(), keyword()) :: {:ok, EngineInfo.t()} | {:error, term()}
  def engine_info(%__MODULE__{} = client, opts \\ []) do
    EngineDiscovery.discover(client, opts)
  end

  defp send_request(%__MODULE__{} = client, kind, data) do
    result = do_send_request(client, kind, data)
    notify_request_observer(client.request_observer, result)
    result
  end

  defp do_send_request(%__MODULE__{transport: transport}, kind, data)
       when is_function(transport, 2) do
    transport.(kind, data) |> PayloadLimit.map_result(kind)
  end

  defp do_send_request(%__MODULE__{} = client, kind, data) do
    case ConnectTransport.endpoint(kind) do
      nil ->
        {:error, "unknown kind: #{kind}"}

      {service, method} ->
        corr_id = new_corr_id()
        url = "#{client.http_url}/durable_nats.v1.#{service}/#{method}"

        case ConnectTransport.build_http_body_safe(kind, client.origin, data) do
          {:error, reason} ->
            {:error, {:invalid_request, kind, reason}}

          {:ok, body} ->
            size = PayloadLimit.http_body_size(body)

            case PayloadLimit.check(kind, size, client.http_body_limit, :transport) do
              :ok -> bounded_request(url, body, client.request_timeout_ms, kind)
              {:error, _reason} = error -> error
            end
        end
        |> case do
          {:ok, %Req.Response{status: status, body: resp_body}} ->
            payload_error =
              PayloadLimit.from_http_body_refusal(kind, status, resp_body) ||
                PayloadLimit.from_http_state_refusal(kind, status, resp_body)

            cond do
              payload_error != nil ->
                {:error, payload_error}

              status >= 400 and ConnectTransport.signal_kind?(kind) ->
                case ConnectTransport.validate_signal_error(resp_body, status) do
                  :ok ->
                    response_result(kind, corr_id, status, resp_body, data)

                  {:error, reason} ->
                    {:error,
                     {:unrecognized_reply,
                      signal_unrecognized_http(status, kind, resp_body, reason)}}
                end

              status >= 400 and status not in @recognized_http_statuses ->
                {:error, {:unrecognized_reply, unrecognized_http(status, kind, resp_body)}}

              status >= 400 and not ConnectTransport.recognized_error_body?(resp_body) and
                  not engine_info_without_code?(kind, resp_body) ->
                {:error, {:unrecognized_reply, unrecognized_http(status, kind, resp_body)}}

              status < 400 and not is_map(resp_body) ->
                {:error,
                 {:unrecognized_reply,
                  %{transport: :http, status: status, reason: :malformed_body, kind: kind}}}

              true ->
                response_result(kind, corr_id, status, resp_body, data)
            end

          {:error, %Jason.DecodeError{} = reason} ->
            {:error,
             {:unrecognized_reply,
              %{transport: :http, reason: :malformed_json, kind: kind, details: reason}}}

          {:error, reason} ->
            {:error, reason}
        end
    end
  end

  defp engine_info_without_code?(kind, body) do
    kind == "engine.info" and (not is_map(body) or not Map.has_key?(body, "code"))
  end

  defp unrecognized_http(status, kind, body) do
    code = if is_map(body), do: body["code"], else: nil
    message = if is_map(body), do: body["message"], else: nil

    %{transport: :http, status: status, code: code, kind: kind, data: message}
  end

  defp signal_unrecognized_http(status, kind, body, reason) do
    body = if is_map(body), do: body, else: %{}

    %{
      transport: :http,
      status: status,
      code: body["code"],
      kind: kind,
      data: body["message"],
      reason: reason
    }
  end

  defp response_result(kind, corr_id, status, body, request_data) do
    resp = ConnectTransport.reconstruct_response(kind, corr_id, status, body, request_data)

    if resp.head.status >= 400 do
      {:error, {resp.head.status, kind, resp.data}}
    else
      {:ok, resp}
    end
  end

  defp bounded_request(url, body, timeout_ms, kind) do
    task =
      Task.async(fn ->
        Req.post(url,
          json: body,
          retry: false,
          pool_timeout: timeout_ms,
          receive_timeout: timeout_ms,
          connect_options: [timeout: timeout_ms]
        )
      end)

    case Task.yield(task, timeout_ms) do
      {:ok, result} ->
        classify_budget_result(result, timeout_ms, kind)

      {:exit, reason} ->
        {:error, reason}

      nil ->
        Task.shutdown(task, :brutal_kill)
        {:error, {:request_timeout, timeout_ms, kind}}
    end
  end

  @doc false
  @spec classify_budget_result(term(), pos_integer(), String.t()) :: term()
  def classify_budget_result({:error, %Req.TransportError{reason: :timeout}}, timeout_ms, kind),
    do: {:error, {:request_timeout, timeout_ms, kind}}

  def classify_budget_result(result, _timeout_ms, _kind), do: result

  defp validate_request_timeout(timeout_ms) when is_integer(timeout_ms) and timeout_ms > 0,
    do: {:ok, timeout_ms}

  defp validate_request_timeout(timeout_ms),
    do: {:error, {:invalid_request_timeout, timeout_ms}}

  defp validate_http_body_limit(limit) when is_integer(limit) and limit > 0,
    do: {:ok, limit}

  defp validate_http_body_limit(limit), do: {:error, {:invalid_http_body_limit, limit}}

  defp notify_request_observer(pid, result) when is_pid(pid) do
    status = if request_transport_ok?(result), do: :ok, else: :error
    reason = if status == :error, do: request_failure_reason(result), else: nil
    send(pid, {:request_transport_result, status, reason})
    :ok
  end

  defp notify_request_observer(_pid, _result), do: :ok

  @doc false
  @spec request_transport_ok?(term()) :: boolean()
  def request_transport_ok?({:ok, _result}), do: true
  def request_transport_ok?({:error, %PayloadTooLargeError{}}), do: true

  def request_transport_ok?({:error, {status, _kind, _data}}) when is_integer(status) do
    status >= 200 and status < 500 and status not in [401, 403, 408, 429]
  end

  def request_transport_ok?(_result), do: false

  @doc false
  @spec request_failure_reason(term()) :: String.t() | nil
  def request_failure_reason(nil), do: nil
  def request_failure_reason({:ok, _result}), do: nil
  def request_failure_reason(%PayloadTooLargeError{}), do: nil
  def request_failure_reason({:error, reason}), do: request_failure_reason(reason)

  def request_failure_reason(reason)
      when reason in ["timeout", "connection_refused", "status_503", "other"],
      do: reason

  def request_failure_reason({:request_timeout, _timeout, _kind}), do: "timeout"
  def request_failure_reason(:timeout), do: "timeout"
  def request_failure_reason(%Req.TransportError{reason: :timeout}), do: "timeout"
  def request_failure_reason(:econnrefused), do: "connection_refused"

  def request_failure_reason(%Req.TransportError{reason: :econnrefused}),
    do: "connection_refused"

  def request_failure_reason({503, _kind, _data}), do: "status_503"
  def request_failure_reason(_reason), do: "other"

  defp new_corr_id do
    :crypto.strong_rand_bytes(16) |> Base.encode16(case: :lower)
  end

  # ---- Promises ----

  @doc "Create a durable promise."
  @spec create_promise(t(), String.t(), keyword()) ::
          {:ok, Wire.durable_promise()} | {:error, term()}
  def create_promise(%__MODULE__{} = client, id, opts \\ []) do
    tags = Keyword.get(opts, :tags, %{})
    param_option = Keyword.get(opts, :param, @no_value)
    timeout_ms = Keyword.get(opts, :timeout_ms, @default_timeout_ms)

    timeout_at =
      if timeout_ms == :infinity, do: @max_i64, else: now_ms(client) + timeout_ms

    with :ok <- validate_tags(client, tags),
         {:ok, param} <- encode_param(client, id, param_option) do
      data = %{
        "id" => id,
        "timeoutAt" => timeout_at,
        "param" => param,
        "tags" => tags
      }

      case send_request(client, "promise.create", data) do
        {:ok, resp} ->
          {:ok, resp.data.promise}

        {:error, reason} ->
          {:error, Cancellation.Error.from_reason(reason, data) || reason}

        other ->
          other
      end
    end
  end

  @doc "Retrieve a durable promise by ID."
  @spec get_promise(t(), String.t()) :: {:ok, Wire.durable_promise()} | {:error, term()}
  def get_promise(%__MODULE__{} = client, id) do
    case send_request(client, "promise.get", %{"id" => id}) do
      {:ok, resp} -> {:ok, resp.data.promise}
      error -> error
    end
  end

  @doc false
  # Reads the promise at `id` and, when `limit` is set, the consecutive journal
  # entries after it that the engine returned with it.
  @spec get_journal_page(t(), String.t(), pos_integer() | nil) ::
          {:ok, [Wire.durable_promise()]} | {:error, term()}
  def get_journal_page(%__MODULE__{} = client, id, limit) do
    data = if limit, do: %{"id" => id, "journalLimit" => limit}, else: %{"id" => id}

    case send_request(client, "promise.get", data) do
      {:ok, %{data: %{promise: promise} = reply}} ->
        case Map.get(reply, :journal_tail, []) do
          tail when is_list(tail) -> bounded_page(promise, tail, limit || 1)
          _ -> {:error, {:malformed_reply, :invalid_journal_tail}}
        end

      {:ok, _} ->
        {:error, {:malformed_reply, :missing_journal_promise}}

      error ->
        error
    end
  end

  defp bounded_page(promise, tail, limit) when length(tail) < limit, do: {:ok, [promise | tail]}

  defp bounded_page(_promise, _tail, _limit),
    do: {:error, {:malformed_reply, :invalid_journal_tail}}

  @doc "Resolve a promise with a value."
  @spec resolve_promise(t(), String.t(), term()) ::
          {:ok, Wire.durable_promise()} | {:error, term()}
  def resolve_promise(%__MODULE__{} = client, id, value \\ @no_value) do
    with {:ok, encoded} <- encode_settlement_value(client, id, value, "resolved") do
      data = %{"id" => id, "state" => "resolved", "value" => encoded}

      case send_request(client, "promise.settle", data) do
        {:ok, resp} ->
          {:ok, resp.data.promise}

        {:error, reason} ->
          {:error, Compensation.Error.from_reason(reason, data, "promise.settle") || reason}

        other ->
          other
      end
    end
  end

  @doc "Reject a promise with a reason."
  @spec reject_promise(t(), String.t(), term()) ::
          {:ok, Wire.durable_promise()} | {:error, term()}
  def reject_promise(%__MODULE__{} = client, id, reason \\ @no_value) do
    with {:ok, encoded} <- encode_rejection(client, id, reason) do
      data = %{"id" => id, "state" => "rejected", "value" => encoded}

      case send_request(client, "promise.settle", data) do
        {:ok, resp} ->
          {:ok, resp.data.promise}

        {:error, reason} ->
          {:error, Compensation.Error.from_reason(reason, data, "promise.settle") || reason}

        other ->
          other
      end
    end
  end

  @doc """
  Resolve a one-time external wait, creating its promise if needed.

  The value is encoded with the SDK codec. Repeated identical settlements
  return the recorded promise. A different settlement returns
  `{:error, %DurableNats.ExternalWait.ConflictError{}}` and leaves the first
  outcome unchanged.
  """
  @spec resolve_external(t(), String.t() | ExternalWait.t(), term(), keyword()) ::
          {:ok, Wire.durable_promise()} | {:error, term()}
  def resolve_external(client, wait, value \\ %{}, opts \\ []) do
    settle_external(client, wait, {:resolved, value}, opts)
  end

  @doc "Reject a one-time external wait with a reason."
  @spec reject_external(t(), String.t() | ExternalWait.t(), term(), keyword()) ::
          {:ok, Wire.durable_promise()} | {:error, term()}
  def reject_external(client, wait, reason \\ %{}, opts \\ []) do
    settle_external(client, wait, {:rejected, reason}, opts)
  end

  @doc "Resolve a one-time external wait. Alias for `resolve_external/4`."
  @spec settle_external(t(), String.t() | ExternalWait.t(), term()) ::
          {:ok, Wire.durable_promise()} | {:error, term()}
  def settle_external(client, wait, value) do
    resolve_external(client, wait, value)
  end

  @doc """
  Settle a one-time external wait with `{:resolved, value}` or
  `{:rejected, reason}`.

  The external promise is created when absent and validated when present.
  Settlement is first-write-wins.
  """
  @spec settle_external(
          t(),
          String.t() | ExternalWait.t(),
          {:resolved, term()} | {:rejected, term()},
          keyword()
        ) :: {:ok, Wire.durable_promise()} | {:error, term()}
  def settle_external(client, wait, outcome, opts)

  def settle_external(%__MODULE__{} = client, %ExternalWait{} = wait, {:resolved, value}, _opts) do
    write_external(client, wait, "resolved", value)
  end

  def settle_external(
        %__MODULE__{} = client,
        %ExternalWait{} = wait,
        {:rejected, reason},
        _opts
      ) do
    write_external(client, wait, "rejected", reason)
  end

  def settle_external(%__MODULE__{} = client, id, outcome, opts) when is_binary(id) do
    case ExternalWait.new(id, opts) do
      {:ok, wait} -> settle_external(client, wait, outcome, opts)
      {:error, reason} -> {:error, reason}
    end
  end

  def settle_external(%__MODULE__{}, %ExternalWait{} = wait, outcome, _opts) do
    {:error, {:invalid_external_settlement, wait.id, outcome}}
  end

  def settle_external(_client, id, _outcome, _opts) do
    {:error, {:invalid_external_wait_id, id}}
  end

  @doc "Register a callback on a promise."
  @spec register_callback(t(), String.t(), String.t()) :: :ok | {:error, term()}
  def register_callback(%__MODULE__{} = client, awaited_id, awaiter_id) do
    data = %{"awaited" => awaited_id, "awaiter" => awaiter_id}

    case send_request(client, "promise.register_callback", data) do
      {:ok, _} -> :ok
      error -> error
    end
  end

  @doc """
  Register a listener on a promise.

  Returns `{:ok, promise}` where `promise` is the current state of the promise.
  If the promise is already settled, it is returned immediately.
  """
  @spec register_listener(t(), String.t(), String.t()) ::
          {:ok, Wire.durable_promise()} | {:error, term()}
  def register_listener(%__MODULE__{} = client, awaited_id, address) do
    data = %{"awaited" => awaited_id, "address" => address}

    case send_request(client, "promise.register_listener", data) do
      {:ok, resp} -> {:ok, resp.data.promise}
      error -> error
    end
  end

  # ---- Workflows ----

  @doc """
  Start a workflow instance.

  Creates a durable promise tagged with `workflow:target` pointing at the
  worker group's NATS subject and `workflow:fn` identifying the function.
  Pass `version: token` to route the run to a worker registered for that
  deployment version; the token is written as `workflow:fn-version`. The
  timeout defaults to int64 max (never times out at the engine level).
  """
  @spec start_workflow(t(), String.t(), String.t(), keyword()) ::
          {:ok, Wire.durable_promise()} | {:error, term()}
  def start_workflow(%__MODULE__{} = client, id, fn_name, opts \\ []) do
    timeout_ms = Keyword.get(opts, :timeout_ms, @max_i64)
    param_option = Keyword.get(opts, :param, @no_value)
    worker_address = worker_address(client.group)

    with {:ok, tags} <- workflow_tags(fn_name, worker_address, opts),
         :ok <- validate_tags(client, tags),
         {:ok, param} <- encode_workflow_param(client, id, param_option) do
      timeout_at =
        if timeout_ms == @max_i64 do
          @max_i64
        else
          now_ms(client) + timeout_ms
        end

      data = %{
        "id" => id,
        "timeoutAt" => timeout_at,
        "param" => param,
        "tags" => tags
      }

      case send_request(client, "promise.create", data) do
        {:ok, resp} -> {:ok, resp.data.promise}
        error -> error
      end
    end
  end

  @doc """
  Cancel a run with a required reason code.

  Options are `:detail`, `:requester`, `:cancel_id`, and `:transport`. The
  returned struct carries the cancellation record, root promise, and
  `created`.
  """
  @spec cancel_run(t(), String.t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def cancel_run(%__MODULE__{} = client, run_id, code, opts \\ []) do
    Cancellation.request(client, run_id, code, opts)
  end

  @doc "Alias for `cancel_run/4`."
  @spec cancel(t(), String.t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def cancel(%__MODULE__{} = client, run_id, code, opts \\ []) do
    cancel_run(client, run_id, code, opts)
  end

  @doc "Alias for `cancel_run/4`."
  @spec request_cancellation(t(), String.t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def request_cancellation(%__MODULE__{} = client, run_id, code, opts \\ []) do
    cancel_run(client, run_id, code, opts)
  end

  @doc "Read a run's cancellation record and root promise."
  @spec get_cancellation(t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def get_cancellation(%__MODULE__{} = client, run_id, opts \\ []) do
    Cancellation.get(client, run_id, opts)
  end

  @doc "Alias for `get_cancellation/3`."
  @spec read_cancellation(t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def read_cancellation(%__MODULE__{} = client, run_id, opts \\ []) do
    get_cancellation(client, run_id, opts)
  end

  @doc "Alias for `get_cancellation/3`."
  @spec cancellation(t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def cancellation(%__MODULE__{} = client, run_id, opts \\ []) do
    get_cancellation(client, run_id, opts)
  end

  @doc "Declare or read back a compensation plan for an acquired run."
  @spec begin_compensation(t(), String.t(), keyword() | map()) ::
          {:ok, Compensation.Result.t()} | {:error, term()}
  def begin_compensation(%__MODULE__{} = client, run_id, opts) do
    Compensation.begin(client, run_id, opts)
  end

  @doc "Report a compensation action start, wait, or terminal outcome."
  @spec report_compensation_action(t(), String.t(), keyword() | map()) ::
          {:ok, Compensation.Result.t()} | {:error, term()}
  def report_compensation_action(%__MODULE__{} = client, run_id, opts) do
    Compensation.report_action(client, run_id, opts)
  end

  @doc "Open a structured compensation intervention."
  @spec open_compensation_intervention(t(), String.t(), keyword() | map()) ::
          {:ok, Compensation.Result.t()} | {:error, term()}
  def open_compensation_intervention(%__MODULE__{} = client, run_id, opts) do
    Compensation.open_intervention(client, run_id, opts)
  end

  @doc "Resolve a compensation intervention as the operator."
  @spec resolve_compensation(t(), String.t(), keyword() | map()) ::
          {:ok, Compensation.ResolutionResult.t()} | {:error, term()}
  def resolve_compensation(%__MODULE__{} = client, run_id, opts) do
    Compensation.resolve_compensation(client, run_id, opts)
  end

  @doc "Read a run's compensation record and root promise."
  @spec get_compensation(t(), String.t(), keyword()) ::
          {:ok, Compensation.Result.t()} | {:error, term()}
  def get_compensation(%__MODULE__{} = client, run_id, opts \\ []) do
    Compensation.get(client, run_id, opts)
  end

  @doc "Alias for `get_compensation/3`."
  @spec compensation(t(), String.t(), keyword()) ::
          {:ok, Compensation.Result.t()} | {:error, term()}
  def compensation(%__MODULE__{} = client, run_id, opts \\ []) do
    get_compensation(client, run_id, opts)
  end

  @doc "Read the engine inspection view for a run."
  @spec inspect_run(t(), String.t(), keyword()) ::
          {:ok, DurableNats.Inspection.Result.t()} | {:error, term()}
  def inspect_run(%__MODULE__{} = client, run_id, opts \\ []) do
    DurableNats.Inspection.get(client, run_id, opts)
  end

  @doc """
  Reconcile a canceled run's external effect.

  `outcome` is `no_effect`, `effect_kept`, or `effect_reverted`.
  """
  @spec reconcile_cancellation(t(), String.t(), String.t(), String.t(), keyword()) ::
          {:ok, Cancellation.Result.t()} | {:error, term()}
  def reconcile_cancellation(
        %__MODULE__{} = client,
        run_id,
        outcome,
        evidence \\ "",
        opts \\ []
      ) do
    Cancellation.reconcile(client, run_id, outcome, evidence, opts)
  end

  defp workflow_tags(fn_name, worker_address, opts) do
    tags = %{
      "workflow:fn" => fn_name,
      "workflow:target" => worker_address
    }

    case Keyword.fetch(opts, :version) do
      :error ->
        {:ok, tags}

      {:ok, nil} ->
        {:ok, tags}

      {:ok, version} ->
        case Wire.validate_function_version(version) do
          :ok -> {:ok, Map.put(tags, "workflow:fn-version", version)}
          {:error, :invalid_function_version} -> {:error, {:invalid_function_version, version}}
        end
    end
  end

  @doc "Get a workflow instance by ID (alias for get_promise)."
  @spec get_workflow(t(), String.t()) :: {:ok, Wire.durable_promise()} | {:error, term()}
  def get_workflow(%__MODULE__{} = client, id) do
    get_promise(client, id)
  end

  # ---- Schedules ----

  @doc "Create a schedule."
  @spec create_schedule(t(), String.t(), String.t(), String.t(), integer(), keyword()) ::
          {:ok, Wire.schedule()} | {:error, term()}
  def create_schedule(
        %__MODULE__{} = client,
        id,
        cron,
        promise_id_template,
        promise_timeout_ms,
        opts \\ []
      ) do
    if protected?(client) do
      {:error,
       %UnsupportedEnvelope{
         reason: :schedule_binding_unsupported,
         origin: client.origin
       }}
    else
      do_create_schedule(client, id, cron, promise_id_template, promise_timeout_ms, opts)
    end
  end

  defp do_create_schedule(client, id, cron, promise_id_template, promise_timeout_ms, opts) do
    promise_param = Keyword.get(opts, :promise_param, %{})
    promise_tags = Keyword.get(opts, :promise_tags, %{})

    data = %{
      "id" => id,
      "cron" => cron,
      "promiseId" => promise_id_template,
      "promiseTimeout" => promise_timeout_ms,
      "promiseParam" => promise_param,
      "promiseTags" => promise_tags
    }

    case send_request(client, "schedule.create", data) do
      {:ok, resp} -> {:ok, resp.data.schedule}
      error -> error
    end
  end

  @doc "Get a schedule by ID."
  @spec get_schedule(t(), String.t()) :: {:ok, Wire.schedule()} | {:error, term()}
  def get_schedule(%__MODULE__{} = client, id) do
    case send_request(client, "schedule.get", %{"id" => id}) do
      {:ok, resp} -> {:ok, resp.data.schedule}
      error -> error
    end
  end

  @doc "Delete a schedule by ID."
  @spec delete_schedule(t(), String.t()) :: :ok | {:error, term()}
  def delete_schedule(%__MODULE__{} = client, id) do
    case send_request(client, "schedule.delete", %{"id" => id}) do
      {:ok, _} -> :ok
      error -> error
    end
  end

  @doc false
  @spec raw_request(t(), String.t(), map()) :: {:ok, Wire.response_envelope()} | {:error, term()}
  def raw_request(%__MODULE__{} = client, kind, data), do: send_request(client, kind, data)

  @doc false
  @spec recognized_status?(term()) :: boolean()
  def recognized_status?(status) when is_integer(status), do: status in @recognized_statuses
  def recognized_status?(_status), do: false

  @doc false
  @spec unrecognized_reply?(term()) :: boolean()
  def unrecognized_reply?({:unrecognized_reply, _details}), do: true
  def unrecognized_reply?({:malformed_reply, _reason}), do: true
  def unrecognized_reply?({:nats_status, _status, _description}), do: true

  def unrecognized_reply?({status, _kind, _data}) when is_integer(status),
    do: not recognized_status?(status)

  def unrecognized_reply?(_reason), do: false

  @doc false
  @spec infrastructure_error?(term()) :: boolean()
  def infrastructure_error?({:unrecognized_reply, _details}), do: false
  def infrastructure_error?(%PayloadTooLargeError{}), do: false
  def infrastructure_error?({:malformed_reply, _reason}), do: false
  def infrastructure_error?({:nats_status, _status, _description}), do: false

  def infrastructure_error?({status, _kind, _data}) when is_integer(status),
    do: recognized_status?(status) and (status == 0 or status >= 500)

  def infrastructure_error?(_reason), do: true

  @lease_lost_kinds ["task.fence", "task.fulfill", "task.suspend", "task.release", "task.halt"]

  @doc false
  @spec lease_lost?(term()) :: boolean()
  def lease_lost?({409, kind, _data}) when kind in @lease_lost_kinds, do: true
  def lease_lost?(_reason), do: false

  # ---- Helpers ----

  defp write_external(client, %ExternalWait{} = wait, state_name, value) do
    with {:ok, existing} <- find_external(client, wait),
         {:ok, settled} <- settle_external_write(client, wait, state_name, value, existing),
         :ok <- verify_external_settlement(client, wait, state_name, value, settled) do
      {:ok, settled}
    end
  end

  defp find_external(client, %ExternalWait{} = wait) do
    case get_promise(client, wait.id) do
      {:ok, promise} -> ensure_external(wait, promise)
      {:error, {404, _, _}} -> create_external(client, wait)
      {:error, reason} -> {:error, reason}
    end
  end

  defp create_external(client, %ExternalWait{} = wait) do
    case send_request(client, "promise.create", ExternalWait.create_request(wait)) do
      {:ok, %{data: %{promise: promise}}} -> ensure_external(wait, promise)
      {:ok, _resp} -> {:error, {:missing_external_wait, wait.id}}
      {:error, reason} -> {:error, reason}
    end
  end

  defp ensure_external(%ExternalWait{} = wait, promise) do
    if ExternalWait.external?(promise) do
      {:ok, promise}
    else
      {:error, %ExternalWait.NotExternalError{id: wait.id}}
    end
  end

  defp settle_external_write(_client, _wait, _state_name, _value, %{state: state} = existing)
       when state != "pending" do
    {:ok, existing}
  end

  defp settle_external_write(client, %ExternalWait{} = wait, state_name, value, _existing) do
    with {:ok, encoded} <- encode_external_value(client, wait.id, state_name, value) do
      data = %{
        "id" => wait.id,
        "state" => state_name,
        "value" => encoded
      }

      case send_request(client, "promise.settle", data) do
        {:ok, %{data: %{promise: promise}}} -> {:ok, promise}
        {:ok, _resp} -> {:error, {:missing_external_wait, wait.id}}
        {:error, reason} -> {:error, reason}
      end
    end
  end

  defp verify_external_settlement(client, %ExternalWait{} = wait, state_name, value, settled) do
    if settled.state == state_name and
         same_settlement_value?(client, wait, state_name, settled.value, value) do
      :ok
    else
      {:error,
       %ExternalWait.ConflictError{
         id: wait.id,
         existing: settled,
         attempted: {settlement_tag(state_name), value}
       }}
    end
  end

  defp settlement_tag("resolved"), do: :resolved
  defp settlement_tag("rejected"), do: :rejected

  defp same_settlement_value?(client, %ExternalWait{} = wait, state_name, stored, attempted) do
    opts =
      codec_opts(client,
        promise_id: wait.id,
        field: :value,
        outcome: state_name
      )

    case Codec.decode_safe(stored, opts) do
      {:ok, decoded} ->
        expected =
          if protected?(client) and state_name == "rejected" do
            Codec.failure_object(attempted, opts)
          else
            attempted
          end

        decoded == json_roundtrip(expected)

      {:error, _} ->
        false
    end
  end

  defp encode_external_value(client, id, state_name, value) do
    if protected?(client) do
      opts =
        codec_opts(client,
          promise_id: id,
          field: :value,
          outcome: state_name
        )

      try do
        encoded =
          if state_name == "rejected" do
            Codec.encode_failure(value, Keyword.put(opts, :error_kind, "application"))
          else
            Codec.encode(value, opts)
          end

        {:ok, encoded}
      rescue
        exception -> {:error, exception}
      end
    else
      {:ok, Codec.encode(value)}
    end
  end

  defp json_roundtrip(value) do
    value |> Jason.encode!() |> Jason.decode!()
  rescue
    _ -> value
  end

  defp protected?(%__MODULE__{payload_protection: protection}), do: not is_nil(protection)

  defp codec_opts(%__MODULE__{} = client, attrs) do
    Codec.context_opts(client, attrs)
  end

  defp validate_tags(client, tags) do
    Codec.validate_tags(tags, codec_opts(client, []))
    :ok
  rescue
    exception -> {:error, exception}
  end

  defp encode_param(_client, _id, @no_value), do: {:ok, %{}}

  defp encode_param(client, id, value) do
    if protected?(client) do
      safe_encode(client, id, value, :param, nil)
    else
      {:ok, value}
    end
  end

  defp encode_workflow_param(client, id, @no_value) do
    if protected?(client) do
      safe_encode(client, id, [], :param, nil)
    else
      {:ok, %{}}
    end
  end

  defp encode_workflow_param(client, id, value) do
    if protected?(client) do
      safe_encode(client, id, value, :param, nil)
    else
      {:ok, value}
    end
  end

  defp encode_settlement_value(client, id, value, state_name) do
    cond do
      protected?(client) ->
        logical = if value == @no_value, do: nil, else: value
        safe_encode(client, id, logical, :value, state_name)

      value == @no_value ->
        {:ok, %{}}

      true ->
        {:ok, value}
    end
  end

  defp encode_rejection(client, id, reason) do
    cond do
      protected?(client) ->
        logical = if reason == @no_value, do: nil, else: reason

        opts =
          codec_opts(client,
            promise_id: id,
            field: :value,
            outcome: "rejected",
            error_kind: "application"
          )

        try do
          {:ok, Codec.encode_failure(logical, opts)}
        rescue
          exception -> {:error, exception}
        end

      reason == @no_value ->
        {:ok, %{}}

      true ->
        {:ok, reason}
    end
  end

  defp safe_encode(client, id, value, field, outcome) do
    opts =
      codec_opts(client,
        promise_id: id,
        field: field,
        outcome: outcome
      )

    try do
      {:ok, Codec.encode(value, opts)}
    rescue
      exception -> {:error, exception}
    end
  end

  @doc "Return the NATS subject for the worker group, optionally versioned."
  @spec worker_subject(String.t(), String.t() | nil) :: String.t()
  def worker_subject(group, version \\ nil) do
    token =
      if byte_size(group) <= 1024 and not String.starts_with?(group, "w1=") do
        group
      else
        "w1=" <> Base.url_encode64(:crypto.hash(:sha256, group), padding: false)
      end

    encoded = worker_subject_token(token)

    case version do
      nil -> "workers.#{encoded}"
      version -> "workers.#{encoded}.#{version}"
    end
  end

  @worker_token_escaped String.to_charlist("%#/:<>?@[\\]^|*")

  defp worker_subject_token(token) do
    for codepoint <- String.to_charlist(token), into: "" do
      char = <<codepoint::utf8>>

      if codepoint in @worker_token_escaped or codepoint < 0x20 or codepoint == 0x7F or
           String.trim(char) == "" do
        URI.encode(char, fn _ -> false end)
      else
        char
      end
    end
  end

  @doc "Return the queue group for one versioned function registration."
  @spec worker_queue_group(String.t(), String.t()) :: String.t()
  def worker_queue_group(function, version) do
    "#{function}.#{version}"
  end

  @doc "Return the `nats://` address used as `workflow:target` tag value."
  @spec worker_address(String.t()) :: String.t()
  def worker_address(group) do
    "nats://#{worker_subject(group)}"
  end

  @doc "Return the NATS request subject for an origin."
  @spec publish_subject(String.t()) :: String.t()
  def publish_subject(origin) when is_binary(origin) do
    token =
      if byte_size(origin) <= 1024 do
        Base.url_encode64(origin, padding: false)
      else
        "h1=" <> Base.url_encode64(:crypto.hash(:sha256, origin), padding: false)
      end

    "workflow.requests.#{token}"
  end
end
