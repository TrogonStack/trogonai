defmodule DurableNats.PayloadLimit do
  @moduledoc false

  alias DurableNats.{Codec, PayloadTooLargeError}

  @state_refusal ~r/state of (\d+) bytes exceeds the (\d+) byte payload limit/
  @http_body_refusal ~r/\Arequest body size exceeds limit (\d+)\z/

  @doc "Return whether an encoded request of `size` bytes exceeds `limit`."
  @spec check(String.t(), non_neg_integer(), pos_integer(), PayloadTooLargeError.kind()) ::
          :ok | {:error, PayloadTooLargeError.t()}
  def check(operation, size, limit, kind) when size > limit do
    {:error,
     %PayloadTooLargeError{
       operation: operation,
       size: size,
       limit: limit,
       kind: kind
     }}
  end

  def check(_operation, _size, _limit, _kind), do: :ok

  @doc "Return the broker-visible size of an HPUB request: payload plus headers."
  @spec nats_request_size(binary(), [{iodata(), iodata()}]) :: non_neg_integer()
  def nats_request_size(payload, headers) do
    byte_size(payload) + :erlang.iolist_size(Gnat.Headers.encode(headers)) + 12
  end

  @doc "Return the exact JSON body size the Connect transport will send."
  @spec http_body_size(term()) :: non_neg_integer()
  def http_body_size(body) do
    body |> Jason.encode!() |> byte_size()
  end

  @doc "Map a 400 state refusal to the typed error, or return nil."
  @spec from_state_refusal(String.t(), integer(), term()) :: PayloadTooLargeError.t() | nil
  def from_state_refusal(operation, 400, data) when is_binary(data) do
    case Regex.run(@state_refusal, data) do
      [_match, size, limit] ->
        %PayloadTooLargeError{
          operation: operation,
          size: String.to_integer(size),
          limit: String.to_integer(limit),
          kind: :state
        }

      nil ->
        nil
    end
  end

  def from_state_refusal(_operation, _status, _data), do: nil

  @doc "Map a raw Connect HTTP 400 invalid_argument state refusal to the typed error."
  @spec from_http_state_refusal(String.t(), integer(), term()) ::
          PayloadTooLargeError.t() | nil
  def from_http_state_refusal(
        operation,
        400,
        %{"code" => "invalid_argument", "message" => message}
      )
      when is_binary(message) do
    from_state_refusal(operation, 400, message)
  end

  def from_http_state_refusal(_operation, _status, _body), do: nil

  @doc "Map a Connect body-limit 429 to the typed error, or return nil."
  @spec from_http_body_refusal(String.t(), integer(), term()) ::
          PayloadTooLargeError.t() | nil
  def from_http_body_refusal(
        operation,
        429,
        %{"code" => "resource_exhausted", "message" => message}
      )
      when is_binary(message) do
    case Regex.run(@http_body_refusal, message) do
      [_match, limit] ->
        %PayloadTooLargeError{
          operation: operation,
          size: nil,
          limit: String.to_integer(limit),
          kind: :transport
        }

      nil ->
        nil
    end
  end

  def from_http_body_refusal(_operation, _status, _body), do: nil

  @doc "Map a `{status, kind, data}` reply while preserving every other reply."
  @spec map_reply(String.t(), integer(), term()) :: {:error, term()}
  def map_reply(operation, status, data) do
    case from_state_refusal(operation, status, data) do
      nil -> {:error, {status, operation, data}}
      error -> {:error, error}
    end
  end

  @doc "Map an already-returned client error while preserving every other result."
  @spec map_result(term(), String.t()) :: term()
  def map_result({:error, {status, kind, data}}, _operation) when is_integer(status) do
    case from_state_refusal(kind, status, data) do
      nil -> {:error, {status, kind, data}}
      error -> {:error, error}
    end
  end

  def map_result(result, _operation), do: result

  @doc "Build the small rejection value recorded when a worker result is too large."
  @spec failure_value(PayloadTooLargeError.t()) :: map()
  def failure_value(%PayloadTooLargeError{} = error) do
    details = %{
      "code" => PayloadTooLargeError.code(),
      "operation" => error.operation,
      "size" => error.size,
      "limit" => error.limit,
      "kind" => Atom.to_string(error.kind)
    }

    Codec.encode(details)
    |> Map.put(:headers, %{"workflow:error" => PayloadTooLargeError.code()})
  end
end
