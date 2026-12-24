defmodule DurableNats.ProtectedCodec do
  @moduledoc "Protected payload codec for one origin."

  alias DurableNats.{
    KeyNotFound,
    PayloadProtection,
    UnsupportedEnvelope
  }

  alias DurableNats.Protection.{
    Canonical,
    Envelope,
    OriginProtection
  }

  @enforce_keys [:origin, :protection, :origin_protection]
  defstruct [:origin, :protection, :origin_protection, :current_alias, :failure_stacks]

  @type t :: %__MODULE__{
          origin: String.t(),
          protection: PayloadProtection.t(),
          origin_protection: OriginProtection.t(),
          current_alias: String.t(),
          failure_stacks: boolean()
        }

  @spec new(String.t(), PayloadProtection.t() | map()) :: t()
  def new(origin, protection) when is_binary(origin) do
    protection = PayloadProtection.new(protection)
    origin_protection = PayloadProtection.for_origin(protection, origin)

    %__MODULE__{
      origin: origin,
      protection: protection,
      origin_protection: origin_protection,
      current_alias: origin_protection.current,
      failure_stacks: protection.failure_stacks
    }
  end

  @spec encode(t(), term(), keyword() | map()) :: map()
  def encode(%__MODULE__{} = codec, value, opts) do
    opts = Map.new(opts)
    {promise_id, field_name, binding} = context!(codec, opts)
    {alias_name, entry} = current_key!(codec)
    extra = write_headers!(codec, opts, field_name, alias_name)
    plaintext = canonical_plaintext!(codec, value, alias_name, field_name, promise_id)

    nonce =
      if field_name == "signal" do
        Envelope.derive_signal_nonce(
          alias: alias_name,
          version: Envelope.version(),
          algorithm: Envelope.algorithm(),
          origin: codec.origin,
          promise_id: promise_id,
          field: field_name,
          signal_binding: binding,
          plaintext: plaintext,
          fingerprint_key: entry.fingerprint_key
        )
      else
        :crypto.strong_rand_bytes(12)
      end

    Envelope.seal(
      plaintext,
      alias: alias_name,
      encryption_key: entry.encryption_key,
      nonce: nonce,
      origin: codec.origin,
      promise_id: promise_id,
      field: field_name,
      signal_binding: binding,
      extra_headers: extra
    ).value
  end

  @spec decode(t(), term(), keyword() | map()) :: term()
  def decode(%__MODULE__{} = codec, value, opts) do
    opts = Map.new(opts)
    {promise_id, field_name, binding} = decode_context!(codec, opts)

    opened =
      Envelope.open(
        value,
        origin: codec.origin,
        promise_id: promise_id,
        field: field_name,
        signal_binding: binding,
        outcome: Map.get(opts, :outcome),
        keyring: codec.origin_protection
      )

    case Canonical.decode(opened.plaintext) do
      {:ok, decoded} ->
        decoded

      :error ->
        raise UnsupportedEnvelope,
          reason: :invalid_plaintext,
          alias: opened.alias,
          origin: codec.origin,
          field: field_name,
          promise_id: promise_id
    end
  end

  @spec encode_failure(t(), term(), keyword() | map()) :: map()
  def encode_failure(%__MODULE__{} = codec, failure, opts) do
    opts = Map.new(opts)
    {promise_id, field_name, _binding} = context!(codec, opts)

    error_kind =
      case Map.get(opts, :error_kind, "application") do
        value when is_atom(value) -> Atom.to_string(value)
        value -> value
      end

    {alias_name, _entry} = current_key!(codec)

    unless error_kind in DurableNats.Protection.error_kinds() do
      raise UnsupportedEnvelope,
        reason: :forbidden_clear_metadata,
        alias: alias_name,
        origin: codec.origin,
        field: field_name,
        promise_id: promise_id
    end

    logical = failure_object(failure, codec.failure_stacks, opts)
    encode(codec, logical, Map.put(opts, :headers, %{Envelope.error_header() => error_kind}))
  end

  @spec failure_object(term(), boolean(), keyword() | map()) :: map()
  def failure_object(failure, failure_stacks \\ false, opts \\ [])

  def failure_object(%{__exception__: true} = exception, failure_stacks, opts) do
    base = %{
      "name" => exception_name(exception),
      "message" => Exception.message(exception)
    }

    base
    |> maybe_put_cause(exception, failure_stacks, opts)
    |> maybe_strip_stacks(failure_stacks)
    |> maybe_put_stack(failure_stacks, opts)
  end

  def failure_object(failure, failure_stacks, opts) when is_map(failure) do
    name = Map.get(failure, "name", Map.get(failure, :name))
    message = Map.get(failure, "message", Map.get(failure, :message))

    if is_binary(name) and is_binary(message) do
      failure
      |> stringify_map()
      |> maybe_strip_stacks(failure_stacks)
      |> maybe_put_stack(failure_stacks, opts)
    else
      %{"name" => "Error", "message" => inspect(failure), "detail" => failure}
      |> maybe_put_stack(failure_stacks, opts)
    end
  end

  def failure_object(failure, failure_stacks, opts) when is_binary(failure) do
    %{"name" => "Error", "message" => failure}
    |> maybe_put_stack(failure_stacks, opts)
  end

  def failure_object(failure, failure_stacks, opts) do
    %{"name" => "Error", "message" => inspect(failure), "detail" => failure}
    |> maybe_put_stack(failure_stacks, opts)
  end

  @spec open(t(), term(), keyword() | map()) :: map()
  def open(%__MODULE__{} = codec, value, opts) do
    opts = Map.new(opts)

    Envelope.open(
      value,
      origin: codec.origin,
      promise_id: Map.get(opts, :promise_id),
      field: Map.get(opts, :field),
      signal_binding: Map.get(opts, :signal_binding),
      outcome: Map.get(opts, :outcome),
      keyring: codec.origin_protection
    )
  end

  @spec seal_bytes(t(), binary(), keyword() | map()) :: map()
  def seal_bytes(%__MODULE__{} = codec, plaintext, opts) do
    opts = Map.new(opts)
    {promise_id, field_name, binding} = context!(codec, opts)
    alias_name = Map.get(opts, :alias, codec.current_alias)
    entry = Map.get(codec.origin_protection.keys, alias_name)

    if is_nil(entry) do
      raise KeyNotFound,
        reason: :key_not_found,
        alias: alias_name,
        origin: codec.origin,
        field: field_name,
        promise_id: promise_id
    end

    Envelope.seal(
      plaintext,
      alias: alias_name,
      encryption_key: entry.encryption_key,
      nonce: required_opt!(opts, :nonce),
      origin: codec.origin,
      promise_id: promise_id,
      field: field_name,
      signal_binding: binding,
      extra_headers: Map.get(opts, :extra_headers)
    )
  end

  @spec fingerprint(t(), term(), String.t() | nil) :: String.t()
  def fingerprint(%__MODULE__{} = codec, arguments, alias \\ nil) do
    alias_name = alias || codec.current_alias
    entry = Map.get(codec.origin_protection.keys, alias_name)

    if is_nil(entry) do
      raise KeyNotFound,
        reason: :key_not_found,
        alias: alias_name,
        origin: codec.origin
    end

    Envelope.fingerprint(arguments, alias_name, codec.origin, entry.fingerprint_key)
  end

  @spec verify_fingerprint(t(), term(), term()) :: boolean()
  def verify_fingerprint(%__MODULE__{} = codec, recorded, arguments) do
    Envelope.verify_fingerprint(
      recorded,
      arguments,
      codec.origin,
      codec.origin_protection.keys
    )
  end

  @spec validate_tags(t(), term()) :: :ok
  def validate_tags(%__MODULE__{} = codec, tags) do
    Envelope.validate_tags(tags, origin: codec.origin, keyring: codec.origin_protection)
  end

  @spec redact(t(), term(), keyword() | map()) :: map()
  def redact(%__MODULE__{} = _codec, value, opts \\ []) do
    Envelope.redact(value, opts)
  end

  defp context!(codec, opts) do
    promise_id = Map.get(opts, :promise_id)
    field_name = Map.get(opts, :field) |> normalize_field()
    binding = Map.get(opts, :signal_binding)

    unless is_binary(promise_id) and promise_id != "" do
      raise UnsupportedEnvelope,
        reason: :invalid_value,
        origin: codec.origin,
        field: field_name,
        promise_id: promise_id
    end

    validate_field!(codec, field_name, binding, promise_id)
    {promise_id, field_name, binding}
  end

  defp decode_context!(codec, opts) do
    promise_id = Map.get(opts, :promise_id)
    field_name = Map.get(opts, :field) |> normalize_field()
    binding = Map.get(opts, :signal_binding)

    unless is_binary(promise_id) and promise_id != "" do
      raise UnsupportedEnvelope,
        reason: :invalid_value,
        origin: codec.origin,
        field: field_name,
        promise_id: promise_id
    end

    validate_field!(codec, field_name, binding, promise_id)
    {promise_id, field_name, binding}
  end

  defp validate_field!(codec, "signal", binding, promise_id) do
    if not is_binary(binding) do
      raise UnsupportedEnvelope,
        reason: :invalid_field,
        origin: codec.origin,
        field: "signal",
        promise_id: promise_id
    end
  end

  defp validate_field!(codec, field_name, binding, promise_id)
       when field_name in ["param", "value"] do
    if not is_nil(binding) do
      raise UnsupportedEnvelope,
        reason: :invalid_field,
        origin: codec.origin,
        field: field_name,
        promise_id: promise_id
    end
  end

  defp validate_field!(codec, field_name, _binding, promise_id) do
    raise UnsupportedEnvelope,
      reason: :invalid_field,
      origin: codec.origin,
      field: field_name,
      promise_id: promise_id
  end

  defp current_key!(codec) do
    alias_name = codec.origin_protection.current
    entry = Map.get(codec.origin_protection.keys, alias_name)

    if is_nil(entry) or entry.read_only do
      raise KeyNotFound, reason: :key_not_found, alias: alias_name, origin: codec.origin
    else
      {alias_name, entry}
    end
  end

  defp write_headers!(codec, opts, field_name, alias_name) do
    supplied = Map.get(opts, :headers, %{}) || %{}
    outcome = Map.get(opts, :outcome) |> normalize_outcome()

    unless is_map(supplied) do
      raise UnsupportedEnvelope,
        reason: :invalid_headers,
        alias: alias_name,
        origin: codec.origin,
        field: field_name
    end

    Enum.each(supplied, fn {name, value} ->
      unless is_binary(name) and is_binary(value) do
        raise UnsupportedEnvelope,
          reason: :invalid_headers,
          alias: alias_name,
          origin: codec.origin,
          field: field_name
      end

      cond do
        name == Envelope.alias_header() and value == alias_name ->
          :ok

        name == Envelope.error_header() and value in DurableNats.Protection.error_kinds() and
          field_name != "param" and outcome != "resolved" ->
          :ok

        true ->
          raise UnsupportedEnvelope,
            reason: :forbidden_clear_metadata,
            alias: alias_name,
            origin: codec.origin,
            field: field_name
      end
    end)

    if outcome == "rejected" and not Map.has_key?(supplied, Envelope.error_header()) do
      raise UnsupportedEnvelope,
        reason: :forbidden_clear_metadata,
        alias: alias_name,
        origin: codec.origin,
        field: field_name
    end

    supplied
  end

  defp canonical_plaintext!(codec, value, alias_name, field_name, promise_id) do
    Canonical.encode(value)
  rescue
    _ ->
      reraise UnsupportedEnvelope.exception(
                reason: :invalid_plaintext,
                alias: alias_name,
                origin: codec.origin,
                field: field_name,
                promise_id: promise_id
              ),
              __STACKTRACE__
  end

  defp maybe_put_cause(base, exception, failure_stacks, opts) do
    case Map.get(exception, :cause) do
      nil -> base
      cause -> Map.put(base, "cause", normalize_cause(cause, failure_stacks, opts))
    end
  end

  defp normalize_cause(%{__exception__: true} = exception, failure_stacks, opts) do
    failure_object(exception, failure_stacks, drop_stack_opt(opts))
  end

  defp normalize_cause(cause, false, _opts) when is_map(cause) do
    strip_failure_stacks(cause)
  end

  defp normalize_cause(cause, _failure_stacks, _opts), do: cause

  defp drop_stack_opt(opts) do
    opts |> Map.new() |> Map.delete(:stack)
  end

  defp maybe_strip_stacks(failure, true), do: failure
  defp maybe_strip_stacks(failure, false), do: strip_failure_stacks(failure)

  defp strip_failure_stacks(failure) when is_map(failure) do
    failure
    |> Map.delete("stack")
    |> Map.delete(:stack)
    |> strip_cause_stacks()
  end

  defp strip_cause_stacks(failure) do
    cond do
      Map.has_key?(failure, "cause") ->
        Map.update!(failure, "cause", &strip_cause_value/1)

      Map.has_key?(failure, :cause) ->
        Map.update!(failure, :cause, &strip_cause_value/1)

      true ->
        failure
    end
  end

  defp strip_cause_value(cause) when is_map(cause) do
    strip_failure_stacks(cause)
  end

  defp strip_cause_value(cause), do: cause

  defp maybe_put_stack(base, false, _opts), do: base

  defp maybe_put_stack(base, true, opts) do
    opts = Map.new(opts)

    case Map.get(opts, :stack) do
      stack when is_binary(stack) -> Map.put(base, "stack", stack)
      _ -> base
    end
  end

  defp stringify_map(map) do
    Map.new(map, fn
      {key, value} when is_atom(key) -> {Atom.to_string(key), value}
      {key, value} -> {key, value}
    end)
  end

  defp exception_name(%{__struct__: module}) do
    module |> Module.split() |> List.last()
  end

  defp normalize_field(nil), do: nil
  defp normalize_field(value) when is_atom(value), do: Atom.to_string(value)
  defp normalize_field(value), do: value

  defp normalize_outcome(nil), do: nil
  defp normalize_outcome(value) when is_atom(value), do: Atom.to_string(value)
  defp normalize_outcome(value), do: value

  defp required_opt!(opts, key) do
    case Map.fetch(opts, key) do
      {:ok, value} when not is_nil(value) -> value
      _ -> raise ArgumentError, "#{key} is required"
    end
  end
end
