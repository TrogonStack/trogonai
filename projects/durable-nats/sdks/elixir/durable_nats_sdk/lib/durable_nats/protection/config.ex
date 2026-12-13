defmodule DurableNats.Protection.KeyEntry do
  @moduledoc "One origin key entry. Secret key bytes are hidden from inspection."

  @derive {Inspect, only: [:read_only]}
  @enforce_keys [:encryption_key, :fingerprint_key]
  defstruct [:encryption_key, :fingerprint_key, read_only: false]

  @type t :: %__MODULE__{
          encryption_key: binary(),
          fingerprint_key: binary(),
          read_only: boolean()
        }

  @doc false
  @spec new(term()) :: t()
  def new(%__MODULE__{} = entry), do: entry

  def new(value) when is_map(value) do
    encryption =
      fetch(value, [:encryptionKey, :encryption_key, "encryptionKey", "encryption_key"])

    fingerprint =
      fetch(value, [:fingerprintKey, :fingerprint_key, "fingerprintKey", "fingerprint_key"])

    read_only = fetch(value, [:readOnly, :read_only, "readOnly", "read_only"]) || false

    %__MODULE__{
      encryption_key: decode_key!(encryption, "encryptionKey"),
      fingerprint_key: decode_key!(fingerprint, "fingerprintKey"),
      read_only: read_only
    }
    |> validate!()
  end

  def new(_value), do: raise(ArgumentError, "protection key entry must be a map")

  defp fetch(map, keys) do
    Enum.reduce_while(keys, nil, fn key, _acc ->
      case Map.fetch(map, key) do
        {:ok, value} -> {:halt, value}
        :error -> {:cont, nil}
      end
    end)
  end

  defp decode_key!({:binary, value}, _label) when is_binary(value) and byte_size(value) == 32,
    do: value

  defp decode_key!({:binary, value}, label) when is_binary(value) do
    raise ArgumentError, "#{label} must be exactly 32 bytes"
  end

  defp decode_key!(value, label) when is_binary(value) do
    with true <- Regex.match?(~r/\A[A-Za-z0-9_-]*\z/, value),
         {:ok, raw} <- Base.url_decode64(value, padding: false),
         true <- Base.url_encode64(raw, padding: false) == value,
         true <- byte_size(raw) == 32 do
      raw
    else
      _ -> raise ArgumentError, "#{label} must be base64url text for exactly 32 bytes"
    end
  end

  defp decode_key!(_value, label), do: raise(ArgumentError, "#{label} must be 32 bytes")

  defp validate!(%__MODULE__{} = entry) do
    cond do
      byte_size(entry.encryption_key) != 32 ->
        raise ArgumentError, "encryptionKey must be exactly 32 bytes"

      byte_size(entry.fingerprint_key) != 32 ->
        raise ArgumentError, "fingerprintKey must be exactly 32 bytes"

      entry.encryption_key == entry.fingerprint_key ->
        raise ArgumentError, "encryptionKey and fingerprintKey must differ"

      not is_boolean(entry.read_only) ->
        raise ArgumentError, "readOnly must be a boolean"

      true ->
        entry
    end
  end
end

defmodule DurableNats.Protection.OriginProtection do
  @moduledoc "Validated keyring for one protected origin."

  alias DurableNats.Protection.KeyEntry

  @derive {Inspect, only: [:current]}
  @enforce_keys [:current, :keys]
  defstruct [:current, :keys]

  @type t :: %__MODULE__{current: String.t(), keys: %{optional(String.t()) => KeyEntry.t()}}

  @doc false
  @spec new(term(), term()) :: t()
  def new(current, keys) when is_binary(current) and is_map(keys) do
    unless DurableNats.Protection.valid_alias?(current) do
      raise ArgumentError, "current key alias is invalid"
    end

    normalized =
      Map.new(keys, fn {alias, entry} ->
        alias = if is_atom(alias), do: Atom.to_string(alias), else: alias

        unless is_binary(alias) and DurableNats.Protection.valid_alias?(alias) do
          raise ArgumentError, "key alias is invalid"
        end

        {alias, KeyEntry.new(entry)}
      end)

    unless Map.has_key?(normalized, current) do
      raise ArgumentError, "current key alias is missing from the keyring"
    end

    writable =
      normalized
      |> Enum.filter(fn {_alias, entry} -> not entry.read_only end)
      |> Enum.map(fn {alias, _entry} -> alias end)

    if writable != [current] do
      raise ArgumentError, "exactly one current writable key is required"
    end

    %__MODULE__{current: current, keys: normalized}
  end

  def new(_current, _keys),
    do: raise(ArgumentError, "origin protection requires current and keys")
end

defmodule DurableNats.PayloadProtection do
  @moduledoc "Public payload-protection configuration for one or more origins."

  alias DurableNats.Protection.OriginProtection

  @derive {Inspect, only: [:failure_stacks]}
  @enforce_keys [:origins]
  defstruct [:origins, failure_stacks: false]

  @type t :: %__MODULE__{
          origins: %{optional(String.t()) => OriginProtection.t()},
          failure_stacks: boolean()
        }

  @spec new(map() | keyword()) :: t()
  def new(%__MODULE__{} = protection), do: protection

  def new(value) when is_list(value), do: value |> Map.new() |> new()

  def new(value) when is_map(value) do
    {raw_origins, failure_stacks} =
      case Map.fetch(value, :origins) do
        {:ok, origins} ->
          {origins, failure_stacks(value)}

        :error ->
          case Map.fetch(value, "origins") do
            {:ok, origins} ->
              {origins, failure_stacks(value)}

            :error ->
              origins =
                value
                |> Map.drop([:failure_stacks, :failureStacks, "failure_stacks", "failureStacks"])

              {origins, failure_stacks(value)}
          end
      end

    unless is_map(raw_origins) and map_size(raw_origins) > 0 do
      raise ArgumentError, "payload protection requires at least one origin"
    end

    unless is_boolean(failure_stacks) do
      raise ArgumentError, "failureStacks must be a boolean"
    end

    origins =
      Map.new(raw_origins, fn {origin, protection} ->
        origin = if is_atom(origin), do: Atom.to_string(origin), else: origin

        unless is_binary(origin) and origin != "" do
          raise ArgumentError, "origin must be a non-empty string"
        end

        {origin, normalize_origin!(protection)}
      end)

    %__MODULE__{origins: origins, failure_stacks: failure_stacks}
  end

  def new(_value), do: raise(ArgumentError, "payload protection must be a map")

  @spec new!(map() | keyword() | t()) :: t()
  def new!(value), do: new(value)

  @spec from_mapping(map() | t()) :: t()
  def from_mapping(value), do: new(value)

  @spec for_origin(t(), String.t()) :: OriginProtection.t()
  def for_origin(%__MODULE__{origins: origins}, origin) do
    case Map.fetch(origins, origin) do
      {:ok, protection} ->
        protection

      :error ->
        raise ArgumentError, "payload protection is not configured for origin #{inspect(origin)}"
    end
  end

  defp normalize_origin!(%OriginProtection{} = protection), do: protection

  defp normalize_origin!(value) when is_map(value) do
    current = Map.get(value, :current, Map.get(value, "current"))
    keys = Map.get(value, :keys, Map.get(value, "keys"))

    unless is_map(keys) do
      raise ArgumentError, "origin protection requires current and keys"
    end

    OriginProtection.new(current, keys)
  end

  defp normalize_origin!(_value), do: raise(ArgumentError, "origin protection must be a map")

  defp failure_stacks(value) do
    Map.get(
      value,
      :failure_stacks,
      Map.get(
        value,
        :failureStacks,
        Map.get(value, "failure_stacks", Map.get(value, "failureStacks", false))
      )
    )
  end
end

defmodule DurableNats.Protection do
  @moduledoc "Validation helpers for protected payload configuration."

  alias DurableNats.Protection.{Canonical, Envelope}

  @alias_pattern ~r/\A[A-Za-z0-9][A-Za-z0-9._~-]{0,63}\z/
  @error_kinds ~w(application interrupted invalid_input payload_too_large retry_policy_mismatch decode_failed protection_failed)
  @allowed_tags ~w(
    workflow:target
    workflow:invoke
    workflow:fn
    workflow:fn-version
    workflow:origin
    workflow:parent
    workflow:run
    workflow:branch
    workflow:prefix
    workflow:schedule
    workflow:timer
    workflow:delay
    workflow:external
    workflow:scope
    workflow:version
    workflow:marker
    workflow:args
    workflow:compensation
    workflow:compensation-action
    workflow:compensation-idempotent
    workflow:compensation-retry
  )

  @spec valid_alias?(term()) :: boolean()
  def valid_alias?(value) when is_binary(value), do: Regex.match?(@alias_pattern, value)
  def valid_alias?(_value), do: false

  @spec error_kinds() :: [String.t()]
  def error_kinds, do: @error_kinds

  @spec allowed_tags() :: [String.t()]
  def allowed_tags, do: @allowed_tags

  @spec canonical_encode(term()) :: binary()
  def canonical_encode(value), do: Canonical.encode(value)

  @spec canonical_decode(binary()) :: {:ok, term()} | :error
  def canonical_decode(value), do: Canonical.decode(value)

  @spec make_signal_binding(String.t(), String.t(), String.t()) :: binary()
  def make_signal_binding(inbox, signal, message_id),
    do: Envelope.make_signal_binding(inbox, signal, message_id)

  @spec make_aad(keyword() | map()) :: binary()
  def make_aad(opts), do: Envelope.make_aad(opts)

  @spec derive_signal_nonce(keyword() | map()) :: binary()
  def derive_signal_nonce(opts), do: Envelope.derive_signal_nonce(opts)

  @spec restore_receipt(String.t(), [{String.t(), term()}]) :: map()
  def restore_receipt(origin, entries), do: Envelope.restore_receipt(origin, entries)

  @spec redact(term(), keyword() | map()) :: map()
  def redact(value, opts \\ []), do: Envelope.redact(value, opts)
end
