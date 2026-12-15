defmodule DurableNats.SignalWire do
  @moduledoc false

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
