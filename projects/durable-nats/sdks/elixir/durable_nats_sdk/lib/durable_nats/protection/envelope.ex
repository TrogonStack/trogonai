defmodule DurableNats.Protection.Envelope do
  @moduledoc false

  alias DurableNats.{
    AuthenticationFailed,
    KeyNotFound,
    UnsupportedEnvelope
  }

  alias DurableNats.Protection.{
    Canonical,
    KeyEntry,
    OriginProtection
  }

  @version 1
  @algorithm "A256GCM"
  @alias_header "durable-nats:key-alias"
  @error_header "workflow:error"
  @b64_pattern ~r/\A[A-Za-z0-9_-]*\z/
  @envelope_pattern ~r|\A\{"v":(0\|[1-9][0-9]*),"alg":"([A-Za-z0-9-]+)","nonce":"([A-Za-z0-9_-]*)","ciphertext":"([A-Za-z0-9_-]*)","tag":"([A-Za-z0-9_-]*)"\}\z|
  @max_safe_integer 9_007_199_254_740_991
  @retry_tag_keys ~w(baseDelayMs jitter maxAttempts maxDelayMs multiplier)

  @type context :: keyword() | map()

  @spec version() :: pos_integer()
  def version, do: @version

  @spec algorithm() :: String.t()
  def algorithm, do: @algorithm

  @spec alias_header() :: String.t()
  def alias_header, do: @alias_header

  @spec error_header() :: String.t()
  def error_header, do: @error_header

  @spec b64_encode(binary()) :: String.t()
  def b64_encode(raw), do: Base.url_encode64(raw, padding: false)

  @spec make_signal_binding(String.t(), String.t(), String.t()) :: binary()
  def make_signal_binding(inbox, signal, message_id) do
    unless Enum.all?([inbox, signal, message_id], &is_binary/1) do
      raise ArgumentError, "signal identity values must be strings"
    end

    IO.iodata_to_binary([field(inbox), field(signal), field(message_id)])
  end

  @spec make_aad(keyword() | map()) :: binary()
  def make_aad(opts) do
    opts = Map.new(opts)
    alias_name = required!(opts, :alias)
    version = Map.get(opts, :version, @version)
    algorithm = Map.get(opts, :algorithm, @algorithm)
    origin = required!(opts, :origin)
    field_name = required!(opts, :field) |> normalize_field()
    binding = Map.get(opts, :signal_binding)

    slot =
      if field_name == "signal" do
        if is_binary(binding) do
          field(binding)
        else
          raise ArgumentError, "signal binding required for a signal payload"
        end
      else
        if not is_nil(binding), do: raise(ArgumentError, "signal binding requires signal field")
        field(required!(opts, :promise_id))
      end

    IO.iodata_to_binary([
      "DNP1",
      u32(version),
      field(alias_name),
      field(algorithm),
      field(origin),
      slot,
      field(field_name)
    ])
  end

  @spec derive_signal_nonce(keyword() | map()) :: binary()
  def derive_signal_nonce(opts) do
    opts = Map.new(opts)
    fingerprint_key = required!(opts, :fingerprint_key)
    plaintext = required!(opts, :plaintext)
    aad = make_aad(opts)

    message =
      IO.iodata_to_binary([
        "DNS1",
        u32(1),
        field(aad),
        field(plaintext)
      ])

    :crypto.mac(:hmac, :sha256, fingerprint_key, message)
    |> binary_part(0, 12)
  end

  @spec fingerprint(term(), String.t(), String.t(), binary()) :: String.t()
  def fingerprint(arguments, alias, origin, fingerprint_key) do
    canonical =
      case Canonical.encode(arguments) do
        encoded when is_binary(encoded) -> encoded
      end

    message =
      IO.iodata_to_binary([
        "DNF1",
        u32(1),
        field(alias),
        field(origin),
        field(canonical)
      ])

    mac = :crypto.mac(:hmac, :sha256, fingerprint_key, message)
    "v1.#{alias}.#{b64_encode(mac)}"
  rescue
    _ ->
      raise UnsupportedEnvelope,
        reason: :invalid_plaintext,
        alias: alias,
        origin: origin
  end

  @spec parse_fingerprint(term(), String.t(), map()) ::
          {String.t(), binary(), KeyEntry.t()}
  def parse_fingerprint(value, origin, keyring) when is_binary(value) do
    with true <- String.starts_with?(value, "v1."),
         separator <- last_index(value, "."),
         true <- is_integer(separator) and separator > 3,
         alias <- binary_part(value, 3, separator - 3),
         true <- DurableNats.Protection.valid_alias?(alias),
         encoded <- binary_part(value, separator + 1, byte_size(value) - separator - 1),
         {:ok, mac} <- decode_base64(encoded),
         true <- byte_size(mac) == 32,
         %KeyEntry{} = entry <- Map.get(keyring, alias) do
      {alias, mac, entry}
    else
      nil ->
        raise KeyNotFound, reason: :key_not_found, alias: alias_from(value), origin: origin

      _ ->
        raise UnsupportedEnvelope, reason: :invalid_fingerprint, origin: origin
    end
  end

  def parse_fingerprint(_value, origin, _keyring) do
    raise UnsupportedEnvelope, reason: :invalid_fingerprint, origin: origin
  end

  @spec verify_fingerprint(term(), term(), String.t(), map()) :: boolean()
  def verify_fingerprint(recorded, arguments, origin, keyring) do
    {alias, expected, entry} = parse_fingerprint(recorded, origin, keyring)

    actual =
      fingerprint(arguments, alias, origin, entry.fingerprint_key)
      |> parse_fingerprint_value!(origin, keyring)

    :crypto.hash_equals(expected, actual)
  end

  @spec open(term(), keyword() | map()) :: map()
  def open(value, opts) do
    opts = Map.new(opts)
    origin = required!(opts, :origin)
    field_name = required!(opts, :field) |> normalize_field()
    promise_id = Map.get(opts, :promise_id)
    outcome = normalize_outcome(Map.get(opts, :outcome))
    binding = Map.get(opts, :signal_binding)
    keyring = keyring!(opts)

    context = %{origin: origin, field: field_name, promise_id: promise_id}

    headers = validate_headers!(value, context)
    alias_name = Map.get(headers, @alias_header)

    if is_nil(alias_name) do
      raise UnsupportedEnvelope, put_context(:missing_key_alias, context)
    end

    data = value_data(value)

    if not is_binary(data) or data == "" do
      raise UnsupportedEnvelope,
            put_context(:missing_envelope, Map.put(context, :alias, alias_name))
    end

    context = Map.put(context, :alias, alias_name)
    validate_field!(field_name, binding, context)

    if field_name in ["param", "value"] and
         (not is_binary(promise_id) or promise_id == "") do
      raise UnsupportedEnvelope, put_context(:invalid_value, context)
    end

    if field_name == "param" and Map.has_key?(headers, @error_header) do
      raise UnsupportedEnvelope, put_context(:forbidden_clear_metadata, context)
    end

    if outcome == "resolved" and Map.has_key?(headers, @error_header) do
      raise UnsupportedEnvelope, put_context(:forbidden_clear_metadata, context)
    end

    if outcome == "rejected" and not Map.has_key?(headers, @error_header) do
      raise UnsupportedEnvelope, put_context(:forbidden_clear_metadata, context)
    end

    envelope = parse_envelope!(data, context)

    if envelope.v != @version do
      raise UnsupportedEnvelope, put_context(:unsupported_version, context)
    end

    if envelope.alg != @algorithm do
      raise UnsupportedEnvelope, put_context(:unsupported_algorithm, context)
    end

    entry = Map.get(keyring, alias_name)

    if is_nil(entry) do
      raise KeyNotFound, put_context(:key_not_found, context)
    end

    nonce = decode_base64!(envelope.nonce, :invalid_nonce, context)
    ciphertext = decode_base64!(envelope.ciphertext, :invalid_ciphertext, context)
    tag = decode_base64!(envelope.tag, :invalid_tag, context)

    if byte_size(nonce) != 12 or byte_size(tag) != 16 do
      raise UnsupportedEnvelope, put_context(:invalid_envelope, context)
    end

    aad =
      make_aad(
        alias: alias_name,
        version: envelope.v,
        algorithm: envelope.alg,
        origin: origin,
        promise_id: promise_id,
        field: field_name,
        signal_binding: binding
      )

    case :crypto.crypto_one_time_aead(
           :aes_256_gcm,
           entry.encryption_key,
           nonce,
           ciphertext,
           aad,
           tag,
           false
         ) do
      :error ->
        raise AuthenticationFailed, put_context(:authentication_failed, context)

      plaintext ->
        %{alias: alias_name, envelope: envelope, plaintext: plaintext, aad: aad, headers: headers}
    end
  end

  @spec validate_value!(term(), keyword() | map()) :: :ok
  def validate_value!(value, opts) do
    opts = Map.new(opts)
    origin = required!(opts, :origin)
    field_name = required!(opts, :field) |> normalize_field()
    promise_id = Map.get(opts, :promise_id)
    outcome = normalize_outcome(Map.get(opts, :outcome))
    binding = Map.get(opts, :signal_binding)
    context = %{origin: origin, field: field_name, promise_id: promise_id}

    headers = validate_headers!(value, context)
    alias_name = Map.get(headers, @alias_header)

    if is_nil(alias_name) do
      raise UnsupportedEnvelope, put_context(:missing_key_alias, context)
    end

    data = value_data(value)

    if not is_binary(data) or data == "" do
      raise UnsupportedEnvelope,
            put_context(:missing_envelope, Map.put(context, :alias, alias_name))
    end

    context = Map.put(context, :alias, alias_name)
    validate_field!(field_name, binding, context)

    if field_name in ["param", "value"] and
         (not is_binary(promise_id) or promise_id == "") do
      raise UnsupportedEnvelope, put_context(:invalid_value, context)
    end

    if field_name == "param" and Map.has_key?(headers, @error_header) do
      raise UnsupportedEnvelope, put_context(:forbidden_clear_metadata, context)
    end

    if outcome == "resolved" and Map.has_key?(headers, @error_header) do
      raise UnsupportedEnvelope, put_context(:forbidden_clear_metadata, context)
    end

    if outcome == "rejected" and not Map.has_key?(headers, @error_header) do
      raise UnsupportedEnvelope, put_context(:forbidden_clear_metadata, context)
    end

    envelope = parse_envelope!(data, context)

    if envelope.v != @version do
      raise UnsupportedEnvelope, put_context(:unsupported_version, context)
    end

    if envelope.alg != @algorithm do
      raise UnsupportedEnvelope, put_context(:unsupported_algorithm, context)
    end

    nonce = decode_base64!(envelope.nonce, :invalid_nonce, context)
    _ciphertext = decode_base64!(envelope.ciphertext, :invalid_ciphertext, context)
    tag = decode_base64!(envelope.tag, :invalid_tag, context)

    if byte_size(nonce) != 12 or byte_size(tag) != 16 do
      raise UnsupportedEnvelope, put_context(:invalid_envelope, context)
    end

    :ok
  end

  @spec seal(binary(), keyword() | map()) :: map()
  def seal(plaintext, opts) when is_binary(plaintext) do
    opts = Map.new(opts)
    origin = required!(opts, :origin)
    field_name = required!(opts, :field) |> normalize_field()
    promise_id = Map.get(opts, :promise_id)
    binding = Map.get(opts, :signal_binding)
    alias_name = required!(opts, :alias)
    encryption_key = required!(opts, :encryption_key)
    nonce = required!(opts, :nonce)
    extra_headers = Map.get(opts, :extra_headers, %{})

    unless DurableNats.Protection.valid_alias?(alias_name) do
      raise UnsupportedEnvelope,
        reason: :invalid_key_alias,
        origin: origin,
        field: field_name,
        promise_id: promise_id
    end

    validate_field!(field_name, binding, %{
      alias: alias_name,
      origin: origin,
      field: field_name,
      promise_id: promise_id
    })

    unless is_binary(nonce) and byte_size(nonce) == 12 do
      raise UnsupportedEnvelope,
        reason: :invalid_envelope,
        alias: alias_name,
        origin: origin,
        field: field_name,
        promise_id: promise_id
    end

    aad =
      make_aad(
        alias: alias_name,
        version: @version,
        algorithm: @algorithm,
        origin: origin,
        promise_id: promise_id,
        field: field_name,
        signal_binding: binding
      )

    {ciphertext, tag} =
      :crypto.crypto_one_time_aead(
        :aes_256_gcm,
        encryption_key,
        nonce,
        plaintext,
        aad,
        16,
        true
      )

    envelope = %{
      v: @version,
      alg: @algorithm,
      nonce: b64_encode(nonce),
      ciphertext: b64_encode(ciphertext),
      tag: b64_encode(tag)
    }

    extra_headers = stringify_headers(extra_headers)

    if Map.has_key?(extra_headers, @alias_header) and
         Map.get(extra_headers, @alias_header) != alias_name do
      raise UnsupportedEnvelope,
            put_context(:forbidden_clear_metadata, %{
              alias: alias_name,
              origin: origin,
              field: field_name,
              promise_id: promise_id
            })
    end

    headers = Map.put(extra_headers, @alias_header, alias_name)

    validate_sealed_headers!(headers, alias_name, field_name, %{
      alias: alias_name,
      origin: origin,
      field: field_name,
      promise_id: promise_id
    })

    %{
      value: %{headers: headers, data: envelope |> envelope_bytes() |> b64_encode()},
      envelope: envelope,
      aad: aad
    }
  end

  @spec redact(term(), keyword() | map()) :: map()
  def redact(value, opts \\ []) do
    opts = Map.new(opts)
    field_name = opts |> Map.get(:field) |> normalize_optional_field()
    generic = %{redacted: true, reason: "protected"}

    with true <- is_map(value),
         headers when is_map(headers) <- value_headers(value),
         data when is_binary(data) <- value_data(value),
         alias_name when is_binary(alias_name) <- Map.get(headers, @alias_header),
         true <- DurableNats.Protection.valid_alias?(alias_name),
         {:ok, envelope} <-
           parse_envelope(data, %{
             alias: alias_name,
             origin: "",
             field: field_name,
             promise_id: ""
           }) do
      %{
        redacted: true,
        keyAlias: alias_name,
        envelopeVersion: envelope.v,
        algorithm: envelope.alg,
        field: field_name,
        encodedBytes: byte_size(data)
      }
    else
      _ -> generic
    end
  end

  @spec validate_tags(term(), keyword() | map()) :: :ok
  def validate_tags(nil, _opts), do: :ok

  def validate_tags(tags, opts) when is_map(tags) do
    opts = Map.new(opts)
    origin = required!(opts, :origin)
    keyring = keyring!(opts)

    Enum.each(tags, fn {name, value} ->
      unless is_binary(name) and is_binary(value) do
        raise UnsupportedEnvelope, reason: :forbidden_clear_metadata, origin: origin
      end

      unless name in DurableNats.Protection.allowed_tags() do
        raise UnsupportedEnvelope, reason: :forbidden_clear_metadata, origin: origin
      end

      if name == "workflow:args" do
        parse_fingerprint(value, origin, keyring)
      else
        unless valid_tag_value?(name, value) do
          raise UnsupportedEnvelope, reason: :forbidden_clear_metadata, origin: origin
        end
      end
    end)

    :ok
  end

  def validate_tags(_tags, opts) do
    raise UnsupportedEnvelope,
      reason: :forbidden_clear_metadata,
      origin: Map.get(Map.new(opts), :origin)
  end

  @spec restore_receipt(String.t(), [{String.t(), term()}]) :: map()
  def restore_receipt(origin, entries) do
    {aliases, fields} =
      Enum.reduce(entries, {%{}, MapSet.new()}, fn {field_name, value}, {aliases, fields} ->
        field_name = normalize_field(field_name)

        unless field_name in ["param", "value"] do
          raise UnsupportedEnvelope, reason: :invalid_field, origin: origin, field: field_name
        end

        headers = value_headers(value)
        data = value_data(value)
        alias_name = if is_map(headers), do: Map.get(headers, @alias_header), else: nil

        unless DurableNats.Protection.valid_alias?(alias_name) and is_binary(data) do
          raise UnsupportedEnvelope,
            reason: :missing_key_alias,
            origin: origin,
            field: field_name
        end

        envelope =
          case parse_envelope(data, %{
                 alias: alias_name,
                 origin: origin,
                 field: field_name,
                 promise_id: ""
               }) do
            {:ok, envelope} ->
              envelope

            {:error, reason} ->
              raise UnsupportedEnvelope, reason: reason, origin: origin, field: field_name
          end

        bucket = Map.get(aliases, alias_name, %{versions: MapSet.new(), algorithms: MapSet.new()})

        bucket = %{
          versions: MapSet.put(bucket.versions, envelope.v),
          algorithms: MapSet.put(bucket.algorithms, envelope.alg)
        }

        {Map.put(aliases, alias_name, bucket), MapSet.put(fields, field_name)}
      end)

    %{
      format: "durable-nats-protection-restore/v1",
      origin: origin,
      requiredKeys: restore_aliases(aliases),
      fields: fields |> MapSet.to_list() |> Enum.sort(),
      oldKeysReadOnly: true
    }
  end

  defp restore_aliases(aliases) do
    aliases
    |> Enum.sort_by(fn {alias_name, _bucket} -> alias_name end)
    |> Enum.map(fn {alias_name, bucket} ->
      %{
        alias: alias_name,
        purposes: ["decrypt", "fingerprint"],
        envelopeVersions: bucket.versions |> MapSet.to_list() |> Enum.sort(),
        algorithms: bucket.algorithms |> MapSet.to_list() |> Enum.sort()
      }
    end)
  end

  defp valid_tag_value?(name, value) do
    cond do
      name in ~w(workflow:invoke workflow:fn workflow:origin workflow:parent workflow:run workflow:branch workflow:prefix workflow:schedule workflow:version) ->
        value != "" and not String.match?(value, ~r/[\x00-\x1f]/)

      name == "workflow:target" ->
        valid_target?(value)

      name == "workflow:fn-version" ->
        String.match?(value, ~r/\A[A-Za-z0-9_-]{1,64}\z/)

      name in ["workflow:timer", "workflow:external"] ->
        value == "true"

      name == "workflow:delay" ->
        String.match?(value, ~r/\A[0-9]+\z/)

      name == "workflow:scope" ->
        value in ["local", "global"]

      name == "workflow:marker" ->
        value == "inflight"

      name == "workflow:compensation" ->
        value == "true"

      name == "workflow:compensation-action" ->
        valid_compensation_action?(value)

      name == "workflow:compensation-idempotent" ->
        value in ["true", "false"]

      name == "workflow:compensation-retry" ->
        valid_compensation_retry?(value)

      true ->
        false
    end
  end

  defp valid_compensation_action?(value) do
    is_binary(value) and String.valid?(value) and byte_size(value) in 1..256 and
      not String.match?(value, ~r/[\x00-\x1F\x7F-\x9F]/u)
  end

  defp valid_compensation_retry?(value) when is_binary(value) do
    byte_size(value) <= 256 and valid_compensation_retry_json?(value)
  end

  defp valid_compensation_retry?(_value), do: false

  defp valid_compensation_retry_json?(value) do
    case Jason.decode(value) do
      {:ok, decoded} when is_map(decoded) ->
        Enum.sort(Map.keys(decoded)) == @retry_tag_keys and
          valid_retry_attempts?(Map.get(decoded, "maxAttempts")) and
          valid_retry_delay?(Map.get(decoded, "baseDelayMs")) and
          valid_retry_delay?(Map.get(decoded, "maxDelayMs")) and
          valid_retry_multiplier?(Map.get(decoded, "multiplier")) and
          is_boolean(Map.get(decoded, "jitter"))

      _ ->
        false
    end
  end

  defp valid_retry_attempts?("infinity"), do: true

  defp valid_retry_attempts?(attempts)
       when is_integer(attempts) and attempts >= 1 and attempts <= @max_safe_integer,
       do: true

  defp valid_retry_attempts?(_attempts), do: false

  defp valid_retry_delay?(delay)
       when is_integer(delay) and delay >= 0 and delay <= @max_safe_integer,
       do: true

  defp valid_retry_delay?(_delay), do: false

  defp valid_retry_multiplier?(multiplier) when is_integer(multiplier) and multiplier >= 1,
    do: true

  defp valid_retry_multiplier?(multiplier)
       when is_float(multiplier) and multiplier >= 1.0 and
              multiplier <= 1.7976931348623157e308,
       do: true

  defp valid_retry_multiplier?(_multiplier), do: false

  defp valid_target?(value) do
    if value == "" or String.contains?(value, "@") or String.match?(value, ~r/[\x00-\x1f]/) do
      false
    else
      case URI.parse(value) do
        %URI{userinfo: nil, query: nil, fragment: nil} -> true
        _ -> false
      end
    end
  rescue
    _ -> false
  end

  defp parse_envelope(data, context) do
    case decode_base64(data) do
      {:ok, raw} -> parse_envelope_bytes(raw, context)
      :error -> {:error, :invalid_envelope_encoding}
    end
  end

  defp parse_envelope!(data, context) do
    case parse_envelope(data, context) do
      {:ok, envelope} -> envelope
      {:error, reason} -> raise UnsupportedEnvelope, put_context(reason, context)
    end
  end

  defp parse_envelope_bytes(raw, _context) do
    with true <- String.valid?(raw),
         text <- :binary.bin_to_list(raw) |> List.to_string(),
         [_, version, alg, nonce, ciphertext, tag] <- Regex.run(@envelope_pattern, text),
         {version_number, ""} <- Integer.parse(version),
         true <- version_number <= @max_safe_integer do
      {:ok, %{v: version_number, alg: alg, nonce: nonce, ciphertext: ciphertext, tag: tag}}
    else
      _ -> {:error, :malformed_envelope}
    end
  end

  defp decode_base64(value) when is_binary(value) do
    if Regex.match?(@b64_pattern, value) and rem(byte_size(value), 4) != 1 do
      case Base.url_decode64(value, padding: false) do
        {:ok, raw} ->
          if b64_encode(raw) == value, do: {:ok, raw}, else: :error

        :error ->
          :error
      end
    else
      :error
    end
  end

  defp decode_base64(_value), do: :error

  defp decode_base64!(value, reason, context) do
    case decode_base64(value) do
      {:ok, raw} -> raw
      :error -> raise UnsupportedEnvelope, put_context(reason, context)
    end
  end

  defp validate_headers!(value, context) do
    if not is_map(value) do
      raise UnsupportedEnvelope, put_context(:invalid_value, context)
    end

    headers = value_headers(value)

    unless is_map(headers) do
      raise UnsupportedEnvelope, put_context(:invalid_headers, context)
    end

    Enum.each(headers, fn {name, item} ->
      unless is_binary(name) and is_binary(item) do
        raise UnsupportedEnvelope, put_context(:invalid_headers, context)
      end
    end)

    alias_name = Map.get(headers, @alias_header)

    if not is_nil(alias_name) and not DurableNats.Protection.valid_alias?(alias_name) do
      raise UnsupportedEnvelope, put_context(:invalid_key_alias, context)
    end

    error_kind = Map.get(headers, @error_header)

    Enum.each(headers, fn {name, item} ->
      cond do
        name == @alias_header ->
          :ok

        name == @error_header and item in DurableNats.Protection.error_kinds() ->
          :ok

        true ->
          raise UnsupportedEnvelope,
                put_context(:forbidden_clear_metadata, Map.put(context, :alias, alias_name))
      end
    end)

    if not is_nil(error_kind) and error_kind not in DurableNats.Protection.error_kinds() do
      raise UnsupportedEnvelope,
            put_context(:forbidden_clear_metadata, Map.put(context, :alias, alias_name))
    end

    headers
  end

  defp validate_field!("signal", binding, context) do
    unless is_binary(binding) do
      raise UnsupportedEnvelope, put_context(:invalid_field, context)
    end

    :ok
  end

  defp validate_field!(field_name, binding, context) when field_name in ["param", "value"] do
    unless is_nil(binding) do
      raise UnsupportedEnvelope, put_context(:invalid_field, context)
    end

    :ok
  end

  defp validate_field!(_field_name, _binding, context) do
    raise UnsupportedEnvelope, put_context(:invalid_field, context)
  end

  defp validate_sealed_headers!(headers, alias_name, field_name, context) do
    Enum.each(headers, fn {name, value} ->
      cond do
        name == @alias_header and value == alias_name ->
          :ok

        name == @error_header and value in DurableNats.Protection.error_kinds() and
            field_name != "param" ->
          :ok

        true ->
          raise UnsupportedEnvelope, put_context(:forbidden_clear_metadata, context)
      end
    end)

    :ok
  end

  defp value_headers(value) when is_map(value) do
    headers =
      cond do
        Map.has_key?(value, :headers) -> Map.get(value, :headers)
        Map.has_key?(value, "headers") -> Map.get(value, "headers")
        true -> %{}
      end

    if is_nil(headers), do: %{}, else: headers
  end

  defp value_headers(_value), do: nil

  defp value_data(value) when is_map(value) do
    cond do
      Map.has_key?(value, :data) -> Map.get(value, :data)
      Map.has_key?(value, "data") -> Map.get(value, "data")
      true -> nil
    end
  end

  defp value_data(_value), do: nil

  defp stringify_headers(nil), do: %{}

  defp stringify_headers(headers) when is_map(headers) do
    Map.new(headers, fn
      {name, value} when is_binary(name) and is_binary(value) -> {name, value}
      _ -> raise ArgumentError, "headers must be string values"
    end)
  end

  defp keyring!(opts) do
    case Map.get(opts, :keyring) do
      %OriginProtection{keys: keys} -> keys
      keys when is_map(keys) -> keys
      _ -> raise ArgumentError, "keyring is required"
    end
  end

  defp required!(opts, key) do
    case Map.fetch(opts, key) do
      {:ok, value} when not is_nil(value) -> value
      _ -> raise ArgumentError, "#{key} is required"
    end
  end

  defp put_context(reason, context), do: [{:reason, reason} | Map.to_list(context)]

  defp normalize_field(value) when is_atom(value), do: Atom.to_string(value)
  defp normalize_field(value) when is_binary(value), do: value
  defp normalize_field(value), do: value

  defp normalize_optional_field(nil), do: nil
  defp normalize_optional_field(value), do: normalize_field(value)

  defp normalize_outcome(nil), do: nil
  defp normalize_outcome(value) when is_atom(value), do: Atom.to_string(value)
  defp normalize_outcome(value), do: value

  defp field(raw) when is_binary(raw), do: [u32(byte_size(raw)), raw]
  defp field(_raw), do: raise(ArgumentError, "field must be bytes")

  defp u32(value) when is_integer(value) and value >= 0 and value <= 0xFFFFFFFF do
    <<value::unsigned-big-32>>
  end

  defp u32(_value), do: raise(ArgumentError, "u32 value out of range")

  defp envelope_bytes(envelope) do
    ~s({"v":#{envelope.v},"alg":"#{envelope.alg}","nonce":"#{envelope.nonce}","ciphertext":"#{envelope.ciphertext}","tag":"#{envelope.tag}"})
  end

  defp last_index(binary, part) do
    case :binary.matches(binary, part) do
      [] -> nil
      matches -> matches |> List.last() |> elem(0)
    end
  end

  defp parse_fingerprint_value!(value, origin, keyring) do
    {_alias, mac, _entry} = parse_fingerprint(value, origin, keyring)
    mac
  end

  defp alias_from(value) when is_binary(value) do
    case last_index(value, ".") do
      separator when is_integer(separator) and separator > 3 ->
        binary_part(value, 3, separator - 3)

      _ ->
        nil
    end
  end
end
