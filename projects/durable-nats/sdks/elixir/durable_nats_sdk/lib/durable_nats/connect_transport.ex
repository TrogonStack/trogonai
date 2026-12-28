defmodule DurableNats.ConnectTransport do
  @moduledoc false

  alias DurableNats.{Compensation, SignalWire, Wire}

  @kind_to_endpoint %{
    "object.get" => {"ObjectService", "GetObject"},
    "object.invoke" => {"ObjectService", "InvokeObject"},
    "object.commit" => {"ObjectService", "CommitObject"},
    "object.turn" => {"ObjectService", "TurnObject"},
    "object.turn.commit" => {"ObjectService", "CommitObjectTurn"},
    "engine.info" => {"EngineService", "Info"},
    "promise.get" => {"PromiseService", "Get"},
    "promise.search" => {"PromiseService", "Search"},
    "promise.create" => {"PromiseService", "Create"},
    "promise.settle" => {"PromiseService", "Settle"},
    "promise.register_callback" => {"PromiseService", "RegisterCallback"},
    "promise.register_listener" => {"PromiseService", "RegisterListener"},
    "cancel.request" => {"CancelService", "Request"},
    "cancel.get" => {"CancelService", "Get"},
    "cancel.ack" => {"CancelService", "Ack"},
    "cancel.reconcile" => {"CancelService", "Reconcile"},
    "compensation.begin" => {"CompensationService", "Begin"},
    "compensation.action_report" => {"CompensationService", "ReportAction"},
    "compensation.intervention_open" => {"CompensationService", "OpenIntervention"},
    "compensation.resolve" => {"CompensationService", "Resolve"},
    "compensation.get" => {"CompensationService", "Get"},
    "task.get" => {"TaskService", "Get"},
    "task.create" => {"TaskService", "Create"},
    "task.acquire" => {"TaskService", "Acquire"},
    "task.release" => {"TaskService", "Release"},
    "task.heartbeat" => {"TaskService", "Heartbeat"},
    "task.fulfill" => {"TaskService", "Fulfill"},
    "task.suspend" => {"TaskService", "Suspend"},
    "task.fence" => {"TaskService", "Fence"},
    "task.halt" => {"TaskService", "Halt"},
    "task.continue" => {"TaskService", "Continue"},
    "worker.announce" => {"WorkerService", "Announce"},
    "schedule.get" => {"ScheduleService", "Get"},
    "schedule.create" => {"ScheduleService", "Create"},
    "schedule.delete" => {"ScheduleService", "Delete"},
    "signal.send" => {"SignalService", "Send"},
    "signal.receive" => {"SignalService", "Receive"},
    "signal.bind" => {"SignalService", "Bind"},
    "signal.receipt" => {"SignalService", "Receipt"},
    "signal.close" => {"SignalService", "Close"}
  }

  @connect_error_code_to_status %{
    "invalid_argument" => 400,
    "not_found" => 404,
    "already_exists" => 409,
    "failed_precondition" => 422,
    "permission_denied" => 403,
    "unimplemented" => 501,
    "unavailable" => 503
  }

  @recognized_error_codes Map.keys(@connect_error_code_to_status) ++ ["internal"]

  @doc false
  @spec recognized_error_code?(term()) :: boolean()
  def recognized_error_code?(code) when is_binary(code), do: code in @recognized_error_codes
  def recognized_error_code?(_code), do: false

  @doc false
  @spec recognized_error_body?(term()) :: boolean()
  def recognized_error_body?(%{"code" => code}), do: recognized_error_code?(code)
  def recognized_error_body?(_body), do: false

  @doc false
  @spec signal_kind?(term()) :: boolean()
  def signal_kind?(kind), do: SignalWire.signal_kind?(kind)

  @doc false
  @spec validate_signal_error(term(), integer()) :: :ok | {:error, atom()}
  def validate_signal_error(body, http_status) do
    case SignalWire.validate_connect_error(body, http_status) do
      :ok -> SignalWire.validate_error_details(body, http_status)
      {:error, _reason} = error -> error
    end
  end

  @fence_kind_map %{
    "promise.create" => "TASK_FENCE_KIND_PROMISE_CREATE",
    "promise.settle" => "TASK_FENCE_KIND_PROMISE_SETTLE"
  }

  @doc """
  Return `{service, method}` for a known kind, or `nil` for unknown/debug kinds.
  """
  @spec endpoint(String.t()) :: {String.t(), String.t()} | nil
  def endpoint(kind), do: Map.get(@kind_to_endpoint, kind)

  @doc """
  Build the HTTP request body for a given kind, origin, and NATS data payload.

  Returns a map suitable for JSON encoding. All keys are camelCase strings
  matching the Connect-RPC protobuf field names.
  """
  @spec build_http_body(String.t(), String.t(), map()) :: map()
  def build_http_body(kind, origin, data) do
    if SignalWire.signal_kind?(kind) do
      SignalWire.build_http_body(kind, origin, data)
    else
      do_build(kind, data, %{"origin" => origin})
    end
  end

  @doc "Build a Connect body while rejecting malformed string-form suspend actions."
  @spec build_http_body_safe(String.t(), String.t(), map()) ::
          {:ok, map()} | {:error, term()}
  def build_http_body_safe("task.suspend", origin, data) do
    with {:ok, callbacks} <- decode_suspend_actions(data["actions"] || []) do
      {:ok,
       %{
         "origin" => origin,
         "id" => data["id"],
         "version" => data["version"] || 0,
         "callbacks" => callbacks
       }}
    end
  end

  def build_http_body_safe("task.release", origin, data) do
    with {:ok, retry} <- retry_decision(data) do
      body =
        %{"origin" => origin}
        |> task_release_body(data)
        |> put_retry_decision(retry)

      {:ok, body}
    end
  end

  def build_http_body_safe(kind, origin, data), do: {:ok, build_http_body(kind, origin, data)}

  defp decode_suspend_actions(actions) do
    Enum.reduce_while(actions, {:ok, []}, fn action, {:ok, callbacks} ->
      parsed = if is_binary(action), do: Jason.decode(action), else: {:ok, action}

      case parsed do
        {:ok, action} ->
          action_data = action["data"] || action

          callback = %{
            "awaiter" => action_data["awaiter"] || "",
            "awaited" => action_data["awaited"] || ""
          }

          {:cont, {:ok, [callback | callbacks]}}

        {:error, reason} ->
          {:halt, {:error, reason}}
      end
    end)
    |> case do
      {:ok, callbacks} -> {:ok, Enum.reverse(callbacks)}
      error -> error
    end
  end

  defp do_build("promise.get", data, body) do
    body = Map.put(body, "id", data["id"])

    case data["journalLimit"] do
      nil -> body
      limit -> Map.put(body, "journalLimit", limit)
    end
  end

  defp do_build("promise.search", data, body) do
    Enum.reduce(["state", "tags", "limit", "cursor", "inventoryToken"], body, fn key, acc ->
      if data[key] == nil, do: acc, else: Map.put(acc, key, data[key])
    end)
  end

  defp do_build("promise.create", data, body) do
    body
    |> Map.put("id", data["id"])
    |> Map.put("timeoutAt", data["timeoutAt"] || 0)
    |> Map.put("param", data["param"] || %{})
    |> Map.put("tags", data["tags"] || %{})
  end

  defp do_build("promise.settle", data, body) do
    body
    |> Map.put("id", data["id"])
    |> Map.put("state", data["state"])
    |> Map.put("value", data["value"] || %{})
  end

  defp do_build("promise.register_callback", data, body) do
    body
    |> Map.put("awaiter", data["awaiter"])
    |> Map.put("awaited", data["awaited"])
  end

  defp do_build("promise.register_listener", data, body) do
    body
    |> Map.put("awaited", data["awaited"])
    |> Map.put("address", data["address"])
  end

  defp do_build("task.get", data, body) do
    Map.put(body, "id", data["id"])
  end

  defp do_build("task.create", data, body) do
    action = data["action"] || %{}
    action_data = action["data"] || action

    body
    |> Map.put("pid", data["pid"] || "")
    |> Map.put("ttl", data["ttl"] || 0)
    |> Map.put("action", %{
      "promiseId" => action_data["id"] || "",
      "promiseTimeoutAt" => action_data["timeoutAt"] || 0,
      "promiseParam" => action_data["param"] || %{},
      "promiseTags" => action_data["tags"] || %{}
    })
  end

  defp do_build("task.acquire", data, body) do
    body
    |> Map.put("id", data["id"])
    |> Map.put("version", data["version"] || 0)
    |> Map.put("pid", data["pid"] || "")
    |> Map.put("ttl", data["ttl"] || 0)
    |> put_declaration(data)
  end

  defp do_build("worker.announce", data, body) do
    body
    |> Map.put("group", data["group"] || "")
    |> put_declaration(data)
  end

  defp do_build("task.release", data, body) do
    case retry_decision(data) do
      {:ok, retry} ->
        body
        |> task_release_body(data)
        |> put_retry_decision(retry)

      {:error, reason} ->
        raise ArgumentError, "invalid retry decision: #{inspect(reason)}"
    end
  end

  defp do_build("task.heartbeat", data, body) do
    tasks =
      (data["tasks"] || [])
      |> Enum.map(fn t -> %{"id" => t["id"], "version" => t["version"] || 0} end)

    body
    |> Map.put("pid", data["pid"] || "")
    |> Map.put("tasks", tasks)
  end

  defp do_build("task.fulfill", data, body) do
    action = data["action"] || %{}
    action_data = action["data"] || action

    body
    |> Map.put("id", data["id"])
    |> Map.put("version", data["version"] || 0)
    |> Map.put("action", %{
      "promiseState" => action_data["state"] || "",
      "promiseValue" => action_data["value"] || %{}
    })
  end

  defp do_build("task.suspend", data, body) do
    callbacks =
      (data["actions"] || [])
      |> Enum.map(fn a ->
        a =
          case a do
            s when is_binary(s) -> Jason.decode!(s)
            m -> m
          end

        a_data = a["data"] || a
        %{"awaiter" => a_data["awaiter"] || "", "awaited" => a_data["awaited"] || ""}
      end)

    body
    |> Map.put("id", data["id"])
    |> Map.put("version", data["version"] || 0)
    |> Map.put("callbacks", callbacks)
  end

  defp do_build("task.fence", data, body) do
    action = data["action"] || %{}
    action_kind = action["kind"] || ""
    action_data = action["data"] || %{}
    mapped_kind = Map.get(@fence_kind_map, action_kind, action_kind)

    fence_action =
      case action_kind do
        "promise.create" ->
          %{
            "kind" => mapped_kind,
            "promiseId" => action_data["id"] || "",
            "promiseTimeoutAt" => action_data["timeoutAt"] || 0,
            "promiseParam" => action_data["param"] || %{},
            "promiseTags" => action_data["tags"] || %{}
          }

        "promise.settle" ->
          %{
            "kind" => mapped_kind,
            "promiseId" => action_data["id"] || "",
            "promiseState" => action_data["state"] || "",
            "promiseValue" => action_data["value"] || %{}
          }

        _ ->
          %{"kind" => mapped_kind}
      end

    body
    |> Map.put("id", data["id"])
    |> Map.put("version", data["version"] || 0)
    |> Map.put("action", fence_action)
  end

  defp do_build("task.halt", data, body) do
    Map.put(body, "id", data["id"])
  end

  defp do_build("task.continue", data, body) do
    Map.put(body, "id", data["id"])
  end

  defp do_build("schedule.get", data, body) do
    Map.put(body, "id", data["id"])
  end

  defp do_build("schedule.create", data, body) do
    body
    |> Map.put("id", data["id"])
    |> Map.put("cron", data["cron"] || "")
    |> Map.put("promiseId", data["promiseId"] || "")
    |> Map.put("promiseTimeout", data["promiseTimeout"] || 0)
    |> Map.put("promiseParam", data["promiseParam"] || %{})
    |> Map.put("promiseTags", data["promiseTags"] || %{})
  end

  defp do_build("schedule.delete", data, body) do
    Map.put(body, "id", data["id"])
  end

  defp do_build(kind, data, body)
       when kind in [
              "object.get",
              "object.commit",
              "object.turn",
              "object.turn.commit",
              "object.invoke"
            ],
       do: Map.merge(data, body)

  defp do_build(_kind, data, body) do
    Map.merge(body, data)
  end

  defp put_declaration(body, data) do
    case Map.fetch(data, "declaration") do
      {:ok, declaration} when is_list(declaration) ->
        Map.put(body, "declaration", Enum.map(declaration, &declaration_pair/1))

      _ ->
        body
    end
  end

  defp declaration_pair(pair) do
    base = %{"function" => pair["function"] || ""}

    case Map.fetch(pair, "version") do
      {:ok, version} when not is_nil(version) -> Map.put(base, "version", version)
      _ -> base
    end
  end

  defp task_release_body(body, data) do
    body
    |> Map.put("id", data["id"])
    |> Map.put("version", data["version"] || 0)
  end

  defp retry_decision(data) do
    value =
      cond do
        Map.has_key?(data, "retry") -> data["retry"]
        Map.has_key?(data, :retry) -> data[:retry]
        true -> nil
      end

    case Wire.normalize_retry_decision(value) do
      :none -> {:ok, nil}
      {:ok, _decision} = ok -> ok
      {:error, _reason} = error -> error
    end
  end

  defp put_retry_decision(body, nil), do: body
  defp put_retry_decision(body, retry), do: Map.put(body, "retry", retry)

  @doc """
  Reconstruct a response envelope from the HTTP layer.

  `kind` - the request kind
  `corr_id` - the correlation ID from the request
  `http_status` - HTTP status code (200 = success, 4xx/5xx = error)
  `body` - parsed JSON response body

  When `http_status >= 400`, the body is expected to be a Connect error object
  `{code, message}`. The Connect error code is mapped to the engine status code.
  When `http_status == 200`, the inline `status` field is used (proto3 encodes
  non-zero int32).

  The `request_data` parameter is only used for `task.fence` to recover the
  original action kind, which is not present in the HTTP response body.
  """
  @spec reconstruct_response(String.t(), String.t(), integer(), map(), map()) ::
          Wire.response_envelope()
  def reconstruct_response(kind, corr_id, http_status, body, request_data \\ %{}) do
    if http_status >= 400 do
      body_map = if is_map(body), do: body, else: %{}
      message = body_map["message"] || "http error"

      signal_data =
        if SignalWire.signal_kind?(kind) do
          SignalWire.error_data_for_http(body_map["details"], message, http_status)
        end

      status = error_status(kind, body_map, message, http_status, signal_data)

      data =
        cond do
          not is_nil(signal_data) ->
            signal_data

          SignalWire.signal_kind?(kind) ->
            case SignalWire.engine_code_from_message(kind, message) do
              nil -> message
              engine_code -> %{"code" => engine_code, "message" => message}
            end

          true ->
            task_error_data(kind, status, message)
        end

      %{
        kind: kind,
        head: %{corrId: corr_id, status: status, version: Wire.version()},
        data: data
      }
    else
      body_map = if is_map(body), do: body, else: %{}

      inline_status =
        case body_map["status"] do
          s when is_integer(s) and s != 0 -> s
          _ -> 200
        end

      data = build_response_data(kind, corr_id, body, request_data)

      %{
        kind: kind,
        head: %{corrId: corr_id, status: inline_status, version: Wire.version()},
        data: data
      }
    end
  end

  defp error_status(kind, body, message, http_status, signal_data) do
    code = body["code"]

    cond do
      SignalWire.signal_kind?(kind) ->
        signal_error_status(kind, code, message, http_status, signal_data)

      http_status == 400 and code == "failed_precondition" and gone_detail?(body["details"]) ->
        410

      true ->
        Map.get(
          @connect_error_code_to_status,
          code,
          if(kind == "engine.info", do: http_status, else: 500)
        )
    end
  end

  defp gone_detail?(details) when is_list(details) do
    Enum.any?(details, fn
      %{"type" => type, "value" => ""} ->
        type in [
          "durable_nats.v1.GoneErrorDetail",
          "type.googleapis.com/durable_nats.v1.GoneErrorDetail"
        ]

      _ ->
        false
    end)
  end

  defp gone_detail?(_details), do: false

  defp signal_error_status(kind, code, message, http_status, signal_data) do
    case signal_data do
      %{"code" => engine_code} ->
        SignalWire.code_status(engine_code) || http_status

      _ ->
        case SignalWire.engine_code_from_message(kind, message) do
          nil ->
            case SignalWire.connect_code_http_status(code) do
              nil when is_binary(code) -> 500
              nil -> http_status
              mapped -> mapped
            end

          engine_code ->
            SignalWire.code_status(engine_code) || http_status
        end
    end
  end

  defp task_error_data(kind, 409, message)
       when kind in ["task.acquire", "task.create"] and is_binary(message) do
    if String.starts_with?(message, kind <> " failed: version_mismatch: ") do
      %{"code" => "version_mismatch", "reason" => "version_mismatch", "message" => message}
    else
      message
    end
  end

  defp task_error_data(_kind, _status, message), do: message

  defp build_response_data("promise.get", _corr_id, body, _req) do
    data =
      case body["promise"] do
        nil -> %{}
        p -> %{promise: Wire.normalize_promise(p)}
      end

    # Malformed values stay as they are, or become nil, for the journal reader.
    case Map.take(body, ["journalTail", "journal_tail"]) |> Map.values() do
      [] ->
        data

      [tail | _] when is_list(tail) ->
        Map.put(data, :journal_tail, Enum.map(tail, &Wire.normalize_promise/1))

      [tail | _] ->
        Map.put(data, :journal_tail, tail)
    end
    |> then(fn data ->
      case Map.take(body, ["journalComplete", "journal_complete"]) |> Map.values() do
        [complete | _] -> Map.put(data, :journal_complete, complete)
        [] -> data
      end
    end)
  end

  defp build_response_data(kind, _corr_id, body, _req)
       when kind in [
              "promise.create",
              "promise.settle",
              "promise.register_callback",
              "promise.register_listener"
            ] do
    case body["promise"] do
      nil -> %{}
      p -> %{promise: Wire.normalize_promise(p)}
    end
  end

  defp build_response_data("promise.search", _corr_id, body, _req) do
    promises =
      (body["promises"] || [])
      |> Enum.map(&Wire.normalize_promise/1)
      |> Enum.reject(&is_nil/1)

    data =
      case body["cursor"] do
        cursor when is_binary(cursor) and cursor != "" -> %{promises: promises, cursor: cursor}
        _ -> %{promises: promises}
      end

    Enum.reduce(
      [
        {"inventoryToken", :inventory_token},
        {"inventoryRevision", :inventory_revision},
        {"inventoryCount", :inventory_count},
        {"inventoryComplete", :inventory_complete}
      ],
      data,
      fn {body_key, data_key}, acc ->
        if Map.has_key?(body, body_key), do: Map.put(acc, data_key, body[body_key]), else: acc
      end
    )
  end

  defp build_response_data("task.get", _corr_id, body, _req) do
    %{task: Wire.normalize_task(body["task"], proto_int64: true)}
  end

  defp build_response_data(kind, _corr_id, body, _req)
       when kind in ["task.create", "task.acquire"] do
    preload =
      case body["preload"] do
        p when is_list(p) -> p
        _ -> []
      end

    %{
      task: Wire.normalize_task(body["task"], proto_int64: true),
      promise: Wire.normalize_promise(body["promise"]),
      preload: preload
    }
  end

  defp build_response_data("task.suspend", _corr_id, body, _req) do
    case body["status"] do
      300 ->
        preload =
          case body["preload"] do
            p when is_list(p) -> p
            _ -> []
          end

        %{preload: preload}

      _ ->
        %{}
    end
  end

  defp build_response_data("task.fulfill", _corr_id, body, _req) do
    %{promise: Wire.normalize_promise(body["promise"])}
  end

  defp build_response_data("task.fence", corr_id, body, req) do
    preload =
      case body["preload"] do
        p when is_list(p) -> p
        _ -> []
      end

    action_promise = Wire.normalize_promise(body["actionPromise"])
    action_status = Wire.coerce_int64(body["actionStatus"])

    req_action = req["action"] || %{}
    req_action_kind = req_action["kind"] || ""

    fence_action = %{
      kind: req_action_kind,
      head: %{corrId: corr_id, status: action_status, version: Wire.version()},
      data: %{promise: action_promise || %{}}
    }

    %{action: fence_action, preload: preload}
  end

  defp build_response_data("task.heartbeat", _corr_id, body, _req) do
    %{cancellations: body["cancellations"] || []}
  end

  defp build_response_data(kind, _corr_id, _body, _req)
       when kind in ["task.release", "task.halt", "task.continue"] do
    %{}
  end

  defp build_response_data(kind, _corr_id, body, _req)
       when kind in ["cancel.request", "cancel.get", "cancel.ack", "cancel.reconcile"] do
    %{}
    |> put_response_value(body, "cancellation")
    |> put_response_promise(body)
    |> put_created(body)
  end

  defp build_response_data(kind, _corr_id, body, _req)
       when kind in [
              "compensation.begin",
              "compensation.action_report",
              "compensation.intervention_open",
              "compensation.resolve",
              "compensation.get"
            ] do
    data = %{
      compensation: Compensation.normalize_record(body["compensation"]),
      promise: Wire.normalize_promise(body["promise"])
    }

    if kind == "compensation.begin" do
      Map.put(data, :created, body["created"] == true)
    else
      data
    end
  end

  defp build_response_data(kind, _corr_id, body, _req)
       when kind in ["schedule.get", "schedule.create"] do
    sched = body["schedule"] || %{}
    sched = Map.put_new(sched, "promiseTags", %{})
    %{schedule: Wire.normalize_schedule(sched)}
  end

  defp build_response_data("schedule.delete", _corr_id, _body, _req), do: %{}

  defp build_response_data(kind, _corr_id, body, _req)
       when kind in [
              "signal.send",
              "signal.receive",
              "signal.bind",
              "signal.receipt",
              "signal.close"
            ] do
    SignalWire.normalize_response(kind, body)
  end

  # Protobuf omits empty repeated fields on the Connect JSON wire.
  defp build_response_data("object.invoke", _, body, %{"action" => "readsteering"})
       when is_map(body),
       do: Map.put_new(body, "instructions", [])

  defp build_response_data("object.invoke", _, body, %{"action" => "inspect"}) when is_map(body),
    do: Map.put_new(body, "entries", [])

  defp build_response_data(_kind, _corr_id, body, _req), do: body

  defp put_response_value(data, body, key) do
    case body[key] do
      nil -> data
      value -> Map.put(data, String.to_atom(key), value)
    end
  end

  defp put_response_promise(data, body) do
    case body["promise"] do
      nil -> data
      promise -> Map.put(data, :promise, Wire.normalize_promise(promise))
    end
  end

  defp put_created(data, body) do
    if Map.has_key?(body, "created") do
      Map.put(data, :created, body["created"] == true)
    else
      data
    end
  end
end
