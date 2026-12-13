defmodule DurableNats.Codec do
  @moduledoc false

  alias DurableNats.{
    ProtectedCodec,
    UnsupportedEnvelope
  }

  alias DurableNats.Protection.Envelope

  @alias_header "durable-nats:key-alias"

  @doc "Encode a value to the legacy wire format."
  @spec encode(term()) :: map()
  def encode(nil), do: %{}

  def encode(value) do
    data =
      value
      |> Jason.encode!()
      |> Base.url_encode64(padding: false)

    %{data: data}
  end

  @doc "Encode a value with optional protected-origin context."
  @spec encode(term(), keyword() | map()) :: map()
  def encode(value, opts) when is_list(opts) or is_map(opts) do
    opts = Map.new(opts)

    case Map.get(opts, :payload_protection) do
      nil ->
        encoded = encode(value)

        case Map.get(opts, :headers) do
          nil -> encoded
          headers when is_map(headers) -> Map.put(encoded, :headers, headers)
          _headers -> encoded
        end

      protection ->
        protection
        |> codec!(Map.get(opts, :origin))
        |> ProtectedCodec.encode(value, opts)
    end
  end

  @doc "Encode a structured failure with optional protected-origin context."
  @spec encode_failure(term(), keyword() | map()) :: map()
  def encode_failure(failure, opts) do
    opts = Map.new(opts)

    case Map.get(opts, :payload_protection) do
      nil ->
        encode(failure)

      protection ->
        protection
        |> codec!(Map.get(opts, :origin))
        |> ProtectedCodec.encode_failure(failure, opts)
    end
  end

  @doc "Build the logical structured failure used by a protected origin."
  @spec failure_object(term(), keyword() | map()) :: term()
  def failure_object(failure, opts) do
    opts = Map.new(opts)

    case Map.get(opts, :payload_protection) do
      nil ->
        failure

      protection ->
        codec = codec!(protection, Map.get(opts, :origin))
        ProtectedCodec.failure_object(failure, codec.failure_stacks, opts)
    end
  end

  @doc "Lowercase hex SHA-256 of the JSON bytes of a value."
  @spec digest(term()) :: String.t()
  def digest(value) do
    :sha256
    |> :crypto.hash(Jason.encode!(value))
    |> Base.encode16(case: :lower)
  end

  @doc "Compute a clear digest or a keyed fingerprint for protected arguments."
  @spec fingerprint(term(), keyword() | map()) :: String.t()
  def fingerprint(value, opts) when is_list(opts) or is_map(opts) do
    opts = Map.new(opts)

    case Map.get(opts, :payload_protection) do
      nil ->
        digest(value)

      protection ->
        protection
        |> codec!(Map.get(opts, :origin))
        |> ProtectedCodec.fingerprint(value, Map.get(opts, :alias))
    end
  end

  @doc "Verify a clear digest or a keyed fingerprint."
  @spec verify_fingerprint(term(), term(), keyword() | map()) :: boolean()
  def verify_fingerprint(recorded, arguments, opts) do
    opts = Map.new(opts)

    case Map.get(opts, :payload_protection) do
      nil ->
        recorded == digest(arguments)

      protection ->
        protection
        |> codec!(Map.get(opts, :origin))
        |> ProtectedCodec.verify_fingerprint(recorded, arguments)
    end
  end

  @doc "Validate metadata tags for the configured origin."
  @spec validate_tags(term(), keyword() | map()) :: :ok
  def validate_tags(tags, opts) do
    opts = Map.new(opts)

    case Map.get(opts, :payload_protection) do
      nil ->
        :ok

      protection ->
        protection
        |> codec!(Map.get(opts, :origin))
        |> ProtectedCodec.validate_tags(tags)
    end
  end

  @doc "Return a redacted summary for a protected value."
  @spec redact(term(), keyword() | map()) :: map()
  def redact(value, opts \\ []) do
    opts = Map.new(opts)

    case Map.get(opts, :payload_protection) do
      nil ->
        Envelope.redact(value, opts)

      protection ->
        protection
        |> codec!(Map.get(opts, :origin))
        |> ProtectedCodec.redact(value, opts)
    end
  end

  @doc "Build a restore receipt from `{field, value}` entries."
  @spec restore_receipt(String.t(), [{String.t(), term()}]) :: map()
  def restore_receipt(origin, entries) do
    DurableNats.Protection.restore_receipt(origin, entries)
  end

  @doc "Decode a wire value map back to an Elixir term."
  @spec decode(map()) :: term()
  def decode(value) do
    if protected_alias(value) do
      raise UnsupportedEnvelope, reason: :protection_not_configured
    end

    do_decode(value)
  end

  @doc "Decode a wire value with optional protected-origin context."
  @spec decode(map(), keyword() | map()) :: term()
  def decode(value, opts) when is_list(opts) or is_map(opts) do
    opts = Map.new(opts)

    case Map.get(opts, :payload_protection) do
      nil ->
        if protected_alias(value) do
          raise UnsupportedEnvelope,
            reason: :protection_not_configured,
            origin: Map.get(opts, :origin),
            field: Map.get(opts, :field),
            promise_id: Map.get(opts, :promise_id)
        end

        do_decode(value)

      protection ->
        protection
        |> codec!(Map.get(opts, :origin))
        |> ProtectedCodec.decode(value, opts)
    end
  end

  @doc "Decode a wire value without raising on malformed persisted data."
  @spec decode_safe(term()) :: {:ok, term()} | {:error, Exception.t()}
  def decode_safe(value) do
    {:ok, decode(value)}
  rescue
    exception -> {:error, exception}
  end

  @doc "Decode a wire value with optional protection context, without raising."
  @spec decode_safe(term(), keyword() | map()) :: {:ok, term()} | {:error, Exception.t()}
  def decode_safe(value, opts) do
    {:ok, decode(value, opts)}
  rescue
    exception -> {:error, exception}
  end

  @doc "Decode a promise param into the argument list passed to a function."
  @spec decode_args(term()) :: list()
  def decode_args(%{data: _} = value), do: to_args(decode(value))
  def decode_args(%{"data" => _} = value), do: to_args(decode(value))
  def decode_args(_), do: []

  @doc "Decode a promise param with optional protection context."
  @spec decode_args(term(), keyword() | map()) :: list()
  def decode_args(%{data: _} = value, opts), do: to_args(decode(value, opts))
  def decode_args(%{"data" => _} = value, opts), do: to_args(decode(value, opts))
  def decode_args(_, _opts), do: []

  @doc "Decode function arguments without raising on malformed persisted data."
  @spec decode_args_safe(term()) :: {:ok, list()} | {:error, Exception.t()}
  def decode_args_safe(value) do
    case decode_safe(value) do
      {:ok, decoded} -> {:ok, to_args(decoded)}
      {:error, _} = error -> error
    end
  end

  @doc "Decode function arguments with optional protection context, without raising."
  @spec decode_args_safe(term(), keyword() | map()) ::
          {:ok, list()} | {:error, Exception.t()}
  def decode_args_safe(value, opts) do
    case decode_safe(value, opts) do
      {:ok, decoded} -> {:ok, to_args(decoded)}
      {:error, _} = error -> error
    end
  end

  @doc "Build codec options from a client or another map carrying origin and protection."
  @spec context_opts(map() | nil, keyword() | map()) :: keyword()
  def context_opts(source, attrs \\ []) do
    attrs = Map.new(attrs)
    source = source || %{}

    attrs
    |> Map.put_new(:origin, Map.get(source, :origin))
    |> Map.put_new(:payload_protection, Map.get(source, :payload_protection))
    |> Map.to_list()
  end

  @doc "Return whether options select a protected origin."
  @spec protected?(keyword() | map()) :: boolean()
  def protected?(opts) do
    opts = Map.new(opts)
    not is_nil(Map.get(opts, :payload_protection))
  end

  defp codec!(protection, origin) do
    unless is_binary(origin) and origin != "" do
      raise ArgumentError, "origin is required for payload protection"
    end

    ProtectedCodec.new(origin, protection)
  end

  defp protected_alias(value) when is_map(value) do
    headers =
      cond do
        Map.has_key?(value, :headers) -> Map.get(value, :headers)
        Map.has_key?(value, "headers") -> Map.get(value, "headers")
        true -> nil
      end

    is_map(headers) and Map.has_key?(headers, @alias_header)
  end

  defp protected_alias(_value), do: false

  defp do_decode(%{data: d}) when is_binary(d) and d != "", do: decode_b64(d)
  defp do_decode(%{"data" => d}) when is_binary(d) and d != "", do: decode_b64(d)
  defp do_decode(_), do: nil

  defp to_args(args) when is_list(args), do: args
  defp to_args(nil), do: []
  defp to_args(other), do: [other]

  defp decode_b64(d) do
    d
    |> Base.url_decode64!(padding: false)
    |> Jason.decode!()
  end
end
