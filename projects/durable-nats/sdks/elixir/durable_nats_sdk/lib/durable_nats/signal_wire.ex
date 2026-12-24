defmodule DurableNats.SignalWire do
  @moduledoc false

  import Bitwise

  alias DurableNats.Wire

  @capability "signal.inbox.v1"
  @codes ~w(conflict workflow_finished generation_closed expired inbox_full)
  @code_status %{
    "expired" => 410,
    "inbox_full" => 429,
    "conflict" => 409,
    "workflow_finished" => 409,
    "generation_closed" => 409
  }

  @error_connect_http_status %{
    "expired" => 400,
    "inbox_full" => 429,
    "conflict" => 409,
    "workflow_finished" => 409,
    "generation_closed" => 409
  }

  # Connect protocol HTTP status for each error code. SignalService uses the
  # protocol mapping, unlike the legacy services' historical mapping.
  @connect_code_http_status %{
    "canceled" => 499,
    "invalid_argument" => 400,
    "deadline_exceeded" => 504,
    "not_found" => 404,
    "already_exists" => 409,
    "permission_denied" => 403,
    "resource_exhausted" => 429,
    "failed_precondition" => 400,
    "aborted" => 409,
    "out_of_range" => 400,
    "unimplemented" => 501,
    "internal" => 500,
    "unavailable" => 503,
    "data_loss" => 500,
    "unauthenticated" => 401
  }

  @error_detail_type "durable_nats.v1.SignalErrorDetail"

  @doc false
  @spec capability() :: String.t()
  def capability, do: @capability

  @doc false
  @spec codes() :: [String.t()]
  def codes, do: @codes

  @doc false
  @spec signal_kind?(term()) :: boolean()
  def signal_kind?(kind) when is_binary(kind), do: String.starts_with?(kind, "signal.")
  def signal_kind?(_kind), do: false

  @doc false
  @spec code_status(String.t()) :: integer() | nil
  def code_status(code), do: Map.get(@code_status, code)

  @doc false
  @spec connect_code_http_status(String.t()) :: integer() | nil
  def connect_code_http_status(code), do: Map.get(@connect_code_http_status, code)

  @doc false
  @spec engine_code_from_message(String.t(), term()) :: String.t() | nil
  def engine_code_from_message(kind, message) when is_binary(kind) and is_binary(message) do
    prefix = kind <> " failed: "

    with true <- String.starts_with?(message, prefix),
         rest <- binary_part(message, byte_size(prefix), byte_size(message) - byte_size(prefix)),
         [code, _detail] <- String.split(rest, ": ", parts: 2),
         true <- code in @codes do
      code
    else
      _ -> nil
    end
  end

  def engine_code_from_message(_kind, _message), do: nil

  @doc false
  @spec error_data_from_details(term(), term()) :: map() | nil
  def error_data_from_details(details, fallback_message) when is_list(details) do
    Enum.find_value(details, fn entry ->
      with true <- is_map(entry),
           type when type in [@error_detail_type, "type.googleapis.com/" <> @error_detail_type] <-
             entry["type"] do
        debug = entry["debug"]

        cond do
          is_map(debug) and is_binary(debug["code"]) and debug["code"] in @codes ->
            debug

          is_binary(entry["value"]) ->
            decode_error_detail(entry["value"], fallback_message)

          true ->
            nil
        end
      else
        _ -> nil
      end
    end)
  end

  def error_data_from_details(_details, _fallback_message), do: nil

  @doc false
  @spec error_data_for_http(term(), term(), integer()) :: map() | nil
  def error_data_for_http(details, fallback_message, http_status) do
    case error_data_from_details(details, fallback_message) do
      %{"code" => code} = data ->
        if connect_http_status_for_engine_code(code) == http_status, do: data, else: nil

      _ ->
        nil
    end
  end

  @doc false
  @spec validate_error_details(term(), integer()) :: :ok | {:error, atom()}
  def validate_error_details(body, http_status) do
    details = if is_map(body), do: body["details"], else: nil
    message = if is_map(body), do: body["message"], else: nil

    case error_data_from_details(details, message) do
      nil ->
        :ok

      %{"code" => code} ->
        if connect_http_status_for_engine_code(code) == http_status do
          :ok
        else
          {:error, :signal_detail_status_mismatch}
        end

      _ ->
        :ok
    end
  end

  @doc false
  @spec connect_http_status_for_engine_code(String.t()) :: integer() | nil
  def connect_http_status_for_engine_code(code),
    do: Map.get(@error_connect_http_status, code)

  defp decode_error_detail(value, fallback_message) do
    with :error <- Base.decode64(value),
         :error <- Base.decode64(value, padding: false) do
      nil
    else
      {:ok, data} -> decode_error_detail_fields(data, fallback_message)
    end
  end

  defp decode_error_detail_fields(data, fallback_message) do
    fields = proto_fields(data)
    code = proto_value(fields, 1, 2)

    if code in @codes do
      detail = %{"code" => code}
      detail = put_proto_string(detail, fields, 2, "message")
      detail = put_receipt(detail, proto_value(fields, 3, 2))
      detail = put_proto_bool(detail, fields, 4, "retryable")
      detail = put_proto_integer(detail, fields, 5, "activeGeneration")
      detail = put_proto_string(detail, fields, 6, "taskId")

      if detail["message"] == nil and is_binary(fallback_message) do
        Map.put(detail, "message", fallback_message)
      else
        detail
      end
    end
  end

  defp put_receipt(detail, nil), do: detail

  defp put_receipt(detail, data) do
    case decode_receipt(data) do
      nil -> detail
      receipt -> Map.put(detail, "receipt", receipt)
    end
  end

  defp decode_receipt(data) do
    fields = proto_fields(data)
    inbox = proto_value(fields, 1, 2)
    signal = proto_value(fields, 2, 2)
    message_id = proto_value(fields, 3, 2)
    state = proto_value(fields, 5, 2)
    payload_hash = proto_value(fields, 6, 2)

    if Enum.all?([inbox, signal, message_id, state, payload_hash], &is_binary/1) do
      %{
        "inbox" => inbox,
        "signal" => signal,
        "messageId" => message_id,
        "sequence" => proto_integer(fields, 4, 0),
        "state" => state,
        "payloadHash" => payload_hash,
        "acceptedAt" => proto_integer(fields, 8, 0),
        "deliveryCount" => proto_integer(fields, 10, 0),
        "generation" => proto_integer(fields, 11, 0)
      }
      |> put_optional_integer(fields, 7, "timeoutAt")
      |> put_optional_integer(fields, 9, "deliveredAt")
    end
  end

  defp put_optional_integer(receipt, fields, field, key) do
    case proto_value(fields, field, 0) do
      nil -> receipt
      value -> Map.put(receipt, key, value)
    end
  end

  defp put_proto_string(detail, fields, field, key) do
    case proto_value(fields, field, 2) do
      nil -> detail
      value -> Map.put(detail, key, value)
    end
  end

  defp put_proto_bool(detail, fields, field, key) do
    case proto_value(fields, field, 0) do
      nil -> detail
      value -> Map.put(detail, key, value != 0)
    end
  end

  defp put_proto_integer(detail, fields, field, key) do
    case proto_value(fields, field, 0) do
      nil -> detail
      value -> Map.put(detail, key, value)
    end
  end

  defp proto_integer(fields, field, default) do
    case proto_value(fields, field, 0) do
      nil -> default
      value -> value
    end
  end

  defp proto_value(fields, field, wire) do
    Enum.find_value(fields, fn
      {^field, ^wire, value} -> {:ok, value}
      _ -> nil
    end)
    |> case do
      {:ok, value} -> value
      nil -> nil
    end
  end

  defp proto_fields(data) do
    parse_proto_fields(data, [])
  rescue
    _ -> []
  end

  defp parse_proto_fields(<<>>, fields), do: Enum.reverse(fields)

  defp parse_proto_fields(data, fields) do
    {tag, rest} = take_varint(data)
    field = bsr(tag, 3)
    wire = band(tag, 0x07)

    case wire do
      0 ->
        {value, rest} = take_varint(rest)
        parse_proto_fields(rest, [{field, 0, value} | fields])

      1 ->
        <<value::64-little, rest::binary>> = rest
        parse_proto_fields(rest, [{field, 1, value} | fields])

      2 ->
        {length, rest} = take_varint(rest)
        <<value::binary-size(^length), rest::binary>> = rest
        parse_proto_fields(rest, [{field, 2, value} | fields])

      5 ->
        <<value::32-little, rest::binary>> = rest
        parse_proto_fields(rest, [{field, 5, value} | fields])

      _ ->
        raise "unsupported protobuf wire type"
    end
  end

  defp take_varint(data), do: take_varint(data, 0, 0)

  defp take_varint(<<byte, rest::binary>>, value, shift) when shift < 70 do
    if shift == 63 and byte > 1 do
      raise "invalid protobuf varint"
    end

    value = value + bsl(band(byte, 0x7F), shift)

    if band(byte, 0x80) == 0 do
      {value, rest}
    else
      take_varint(rest, value, shift + 7)
    end
  end

  defp take_varint(_data, _value, _shift), do: raise("invalid protobuf varint")

  @doc false
  @spec validate_connect_error(term(), integer()) :: :ok | {:error, atom()}
  def validate_connect_error(body, http_status) do
    code = if is_map(body), do: fetch(body, "code", :code), else: nil

    cond do
      not is_binary(code) or code == "" ->
        {:error, :missing_connect_code}

      true ->
        case connect_code_http_status(code) do
          nil -> {:error, :unknown_connect_code}
          ^http_status -> :ok
          _expected -> {:error, :connect_status_mismatch}
        end
    end
  end

  @doc false
  @spec build_http_body(String.t(), String.t(), map()) :: map()
  def build_http_body("signal.send", origin, data) do
    body = %{
      "origin" => origin,
      "inbox" => fetch(data, "inbox", :inbox),
      "signal" => fetch(data, "signal", :signal),
      "messageId" => fetch(data, "messageId", :messageId),
      "payload" =>
        case fetch_present(data, "payload", :payload) do
          {:ok, payload} -> payload
          :error -> %{}
        end
    }

    copy_present(body, data, [
      {"timeoutAt", :timeoutAt},
      {"generation", :generation},
      {"inboxCapacity", :inboxCapacity},
      {"signalCapacity", :signalCapacity}
    ])
  end

  def build_http_body("signal.receive", origin, data) do
    cursor =
      case fetch_present(data, "cursor", :cursor) do
        {:ok, value} -> value
        :error -> 0
      end

    wait =
      case fetch_present(data, "wait", :wait) do
        {:ok, value} -> value
        :error -> false
      end

    body = %{
      "origin" => origin,
      "inbox" => fetch(data, "inbox", :inbox),
      "signal" => fetch(data, "signal", :signal),
      "cursor" => cursor,
      "wait" => wait
    }

    copy_present(body, data, [
      {"taskId", :taskId},
      {"version", :version},
      {"generation", :generation}
    ])
  end

  def build_http_body("signal.bind", origin, data) do
    %{
      "origin" => origin,
      "inbox" => fetch(data, "inbox", :inbox),
      "generation" => fetch(data, "generation", :generation),
      "taskId" => fetch(data, "taskId", :taskId)
    }
  end

  def build_http_body("signal.receipt", origin, data) do
    %{
      "origin" => origin,
      "inbox" => fetch(data, "inbox", :inbox),
      "signal" => fetch(data, "signal", :signal),
      "messageId" => fetch(data, "messageId", :messageId)
    }
  end

  def build_http_body("signal.close", origin, data) do
    %{
      "origin" => origin,
      "inbox" => fetch(data, "inbox", :inbox)
    }
  end

  def build_http_body(_kind, origin, _data), do: %{"origin" => origin}

  @doc false
  @spec normalize_response(String.t(), term()) :: term()
  def normalize_response("signal.send", data) when is_map(data) do
    %{
      receipt: normalize_receipt(fetch(data, "receipt", :receipt)),
      duplicate: fetch_bool(data, "duplicate", :duplicate),
      activeGeneration: fetch_int(data, "activeGeneration", :activeGeneration)
    }
  end

  def normalize_response("signal.receive", data) when is_map(data) do
    message =
      case fetch(data, "message", :message) do
        nil -> nil
        value -> normalize_delivery(value)
      end

    receipt = normalize_receipt(fetch(data, "receipt", :receipt))

    base = %{
      message: message,
      waiting: fetch_bool(data, "waiting", :waiting),
      replay: fetch_bool(data, "replay", :replay),
      activeGeneration: fetch_int(data, "activeGeneration", :activeGeneration),
      compacted: fetch_bool(data, "compacted", :compacted)
    }

    if receipt, do: Map.put(base, :receipt, receipt), else: base
  end

  def normalize_response("signal.bind", data) when is_map(data) do
    %{
      inbox: fetch(data, "inbox", :inbox) || "",
      activeGeneration: fetch_int(data, "activeGeneration", :activeGeneration),
      taskId: fetch(data, "taskId", :taskId) || ""
    }
  end

  def normalize_response("signal.receipt", data) when is_map(data) do
    %{
      receipt: normalize_receipt(fetch(data, "receipt", :receipt)),
      activeGeneration: fetch_int(data, "activeGeneration", :activeGeneration)
    }
  end

  def normalize_response("signal.close", data) when is_map(data) do
    %{
      inbox: fetch(data, "inbox", :inbox) || "",
      state: fetch(data, "state", :state) || ""
    }
  end

  def normalize_response(_kind, data), do: data

  @doc false
  @spec normalize_receipt(term()) :: map() | nil
  def normalize_receipt(receipt) when is_map(receipt) do
    inbox = fetch(receipt, "inbox", :inbox)
    signal = fetch(receipt, "signal", :signal)
    message_id = fetch(receipt, "messageId", :messageId)
    state = fetch(receipt, "state", :state)
    payload_hash = fetch(receipt, "payloadHash", :payloadHash)

    if Enum.all?([inbox, signal, message_id, state, payload_hash], &is_binary/1) do
      base = %{
        inbox: inbox,
        signal: signal,
        messageId: message_id,
        sequence: fetch_int(receipt, "sequence", :sequence),
        state: state,
        payloadHash: payload_hash,
        acceptedAt: fetch_int(receipt, "acceptedAt", :acceptedAt),
        deliveryCount: fetch_int(receipt, "deliveryCount", :deliveryCount),
        generation: fetch_int(receipt, "generation", :generation)
      }

      base
      |> put_optional_int(receipt, "timeoutAt", :timeoutAt)
      |> put_optional_int(receipt, "deliveredAt", :deliveredAt)
    end
  end

  def normalize_receipt(_receipt), do: nil

  @doc false
  @spec normalize_delivery(term()) :: map() | nil
  def normalize_delivery(delivery) when is_map(delivery) do
    nested = fetch(delivery, "receipt", :receipt)
    receipt_source = if is_nil(nested), do: delivery, else: nested

    case normalize_receipt(receipt_source) do
      nil ->
        nil

      receipt ->
        %{
          receipt: receipt,
          payload: Wire.normalize_value(fetch(delivery, "payload", :payload))
        }
    end
  end

  def normalize_delivery(_delivery), do: nil

  defp copy_present(body, data, fields) do
    Enum.reduce(fields, body, fn {string_key, atom_key}, acc ->
      case fetch_present(data, string_key, atom_key) do
        {:ok, nil} -> acc
        {:ok, value} -> Map.put(acc, string_key, value)
        :error -> acc
      end
    end)
  end

  defp fetch_present(map, string_key, atom_key) do
    cond do
      Map.has_key?(map, string_key) -> {:ok, Map.get(map, string_key)}
      Map.has_key?(map, atom_key) -> {:ok, Map.get(map, atom_key)}
      true -> :error
    end
  end

  defp put_optional_int(base, source, string_key, atom_key) do
    case fetch_present(source, string_key, atom_key) do
      {:ok, nil} -> base
      {:ok, value} -> Map.put(base, atom_key, coerce_int(value))
      :error -> base
    end
  end

  defp fetch(map, string_key, atom_key) do
    case Map.fetch(map, string_key) do
      {:ok, value} -> value
      :error -> Map.get(map, atom_key)
    end
  end

  defp fetch_bool(map, string_key, atom_key) do
    fetch(map, string_key, atom_key) == true
  end

  defp fetch_int(map, string_key, atom_key) do
    map |> fetch(string_key, atom_key) |> coerce_int()
  end

  defp coerce_int(value) when is_integer(value), do: value

  defp coerce_int(value) when is_binary(value) do
    case Integer.parse(value) do
      {integer, ""} -> integer
      _ -> 0
    end
  end

  defp coerce_int(_value), do: 0
end
