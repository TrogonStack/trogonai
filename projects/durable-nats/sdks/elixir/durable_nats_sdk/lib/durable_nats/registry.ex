defmodule DurableNats.Registry do
  @moduledoc """
  Function registry shared by the worker, the local runner, and the replay
  debugger.

  A registry maps a function name to one registration or a list of
  registrations. A registration is a function or a `{function, options}`
  tuple. The options are:

    * `:idempotent` (default `true`). A function registered with
      `idempotent: false` is never run twice for the same promise: an attempt
      that started without recording an outcome is reported as
      `DurableNats.InterruptedError`.
    * `:retry`, a `DurableNats.RetryPolicy` (default
      `DurableNats.RetryPolicy.default/0`) applied when the function fails.
    * `:version`, an opaque deployment version token. A registration without
      this option serves the legacy, untagged function name. Registering the
      same name at several versions uses a list of registrations.

  Registration is fixed when the worker starts. A worker that registers only
  versioned functions does not subscribe to the legacy worker subject.
  """

  alias DurableNats.{RetryPolicy, Wire}

  @type fun :: (pid(), list() -> term())
  @type registration :: fun() | {fun(), keyword()}
  @type entry :: registration() | [registration()]
  @type t :: %{String.t() => entry()}
  @type normalized :: {String.t(), fun(), keyword()}

  @type plan :: %{
          entries: [normalized()],
          declaration: [map()],
          legacy: [String.t()],
          versioned: [{String.t(), String.t()}],
          version_aware?: boolean()
        }

  @reserved_prefix "durable-nats:"
  @max_declaration_pairs 256

  @doc false
  def now_name, do: @reserved_prefix <> "now"

  @doc false
  def random_name, do: @reserved_prefix <> "random"

  @doc false
  def uuid_name, do: @reserved_prefix <> "uuid"

  @doc false
  @spec reserved?(String.t()) :: boolean()
  def reserved?(name) when is_binary(name), do: String.starts_with?(name, @reserved_prefix)

  @doc "Return the maximum number of declaration pairs a worker may send."
  @spec max_declaration_pairs() :: pos_integer()
  def max_declaration_pairs, do: @max_declaration_pairs

  @doc """
  Validate a registry and derive the worker registration plan.

  Returns `{:error, {:reserved_function_name, name}}` for a reserved name,
  `{:error, {:invalid_function_version, name, version}}` for a malformed
  deployment version, `{:error, {:duplicate_registration, name, version}}` for
  a repeated function/version pair, and
  `{:error, {:declaration_too_large, count}}` above the declaration bound.
  """
  @spec plan(t()) :: {:ok, plan()} | {:error, term()}
  def plan(registry) when is_map(registry) do
    with :ok <- validate_names(registry),
         {:ok, entries} <- normalize(registry),
         :ok <- validate_entries(entries),
         :ok <- validate_declaration_bound(entries) do
      versioned =
        for {name, _fun, opts} <- entries,
            version = registration_version(opts),
            not is_nil(version),
            do: {name, version}

      legacy =
        for {name, _fun, opts} <- entries,
            is_nil(registration_version(opts)),
            do: name

      {:ok,
       %{
         entries: entries,
         declaration: declaration_pairs(entries),
         legacy: legacy,
         versioned: versioned,
         version_aware?: versioned != []
       }}
    end
  end

  def plan(registry), do: {:error, {:invalid_registry, registry}}

  @doc """
  Checks that no function is registered under a reserved name.

  Names starting with `durable-nats:` belong to the SDK
  (`DurableNats.Context.now/1`, `DurableNats.Context.random/1`, and
  `DurableNats.Context.uuid/1`). Returns
  `{:error, {:reserved_function_name, name}}` for the first offender.
  """
  @spec validate(t()) :: :ok | {:error, term()}
  def validate(registry) do
    case plan(registry) do
      {:ok, _plan} -> :ok
      {:error, _reason} = error -> error
    end
  end

  @doc false
  @spec entries(t()) :: {:ok, [normalized()]} | {:error, term()}
  def entries(registry), do: normalize(registry)

  @doc "Return the deployment version of a normalized registration, or nil."
  @spec registration_version(keyword()) :: String.t() | nil
  def registration_version(opts) when is_list(opts) do
    case Keyword.get(opts, :version) do
      nil -> nil
      version -> version
    end
  end

  @doc false
  @spec declaration_pair(normalized()) :: map()
  def declaration_pair({name, _fun, opts}) do
    case registration_version(opts) do
      nil -> %{"function" => name}
      version -> %{"function" => name, "version" => version}
    end
  end

  @doc false
  @spec fetch(t(), String.t(), String.t() | nil) :: {:ok, fun(), boolean()} | :error
  def fetch(registry, name, version \\ nil) do
    case normalize(registry) do
      {:ok, entries} ->
        case find_entry(entries, name, version) do
          nil -> :error
          {_name, fun, opts} -> {:ok, fun, Keyword.get(opts, :idempotent, true)}
        end

      {:error, _reason} ->
        :error
    end
  end

  @doc false
  @spec retry_policy(t(), String.t(), String.t() | nil) :: RetryPolicy.t()
  def retry_policy(registry, name, version \\ nil) do
    case normalize(registry) do
      {:ok, entries} ->
        case find_entry(entries, name, version) do
          nil -> RetryPolicy.default()
          {_name, _fun, opts} -> Keyword.get_lazy(opts, :retry, &RetryPolicy.default/0)
        end

      {:error, _reason} ->
        RetryPolicy.default()
    end
  end

  defp validate_names(registry) do
    case Enum.find(Map.keys(registry), &(is_binary(&1) and reserved?(&1))) do
      nil -> :ok
      name -> {:error, {:reserved_function_name, name}}
    end
  end

  defp normalize(registry) when is_map(registry) do
    registry
    |> Enum.reduce_while({:ok, []}, fn {name, value}, {:ok, acc} ->
      if is_binary(name) do
        case normalize_value(value) do
          {:ok, registrations} ->
            named = Enum.map(registrations, fn {fun, opts} -> {name, fun, opts} end)
            {:cont, {:ok, Enum.reverse(named, acc)}}

          {:error, reason} ->
            {:halt, {:error, reason}}
        end
      else
        {:halt, {:error, {:invalid_function_name, name}}}
      end
    end)
    |> case do
      {:ok, entries} -> {:ok, entries |> Enum.reverse() |> sort_entries()}
      {:error, _reason} = error -> error
    end
  end

  defp normalize(_registry), do: {:error, :invalid_registry}

  defp normalize_value(fun) when is_function(fun, 2), do: {:ok, [{fun, []}]}

  defp normalize_value({fun, opts}) when is_function(fun, 2) and is_list(opts) do
    {:ok, [{fun, opts}]}
  end

  defp normalize_value(registrations) when is_list(registrations) do
    Enum.reduce_while(registrations, {:ok, []}, fn registration, {:ok, acc} ->
      case normalize_value(registration) do
        {:ok, entries} -> {:cont, {:ok, Enum.reverse(entries, acc)}}
        {:error, reason} -> {:halt, {:error, reason}}
      end
    end)
    |> case do
      {:ok, entries} -> {:ok, Enum.reverse(entries)}
      {:error, _reason} = error -> error
    end
  end

  defp normalize_value(value), do: {:error, {:invalid_registration, value}}

  defp sort_entries(entries) do
    Enum.sort_by(entries, fn {name, _fun, opts} ->
      {name, registration_version(opts) || ""}
    end)
  end

  defp validate_entries(entries) do
    Enum.reduce_while(entries, :ok, fn {name, fun, opts}, :ok ->
      with :ok <- validate_fun(name, fun),
           :ok <- validate_version(name, opts) do
        {:cont, :ok}
      else
        {:error, _reason} = error -> {:halt, error}
      end
    end)
    |> case do
      :ok -> validate_unique(entries)
      {:error, _reason} = error -> error
    end
  end

  defp validate_fun(_name, fun) when is_function(fun, 2), do: :ok
  defp validate_fun(name, fun), do: {:error, {:invalid_registration, name, fun}}

  defp validate_version(name, opts) do
    case Keyword.fetch(opts, :version) do
      :error ->
        :ok

      {:ok, nil} ->
        :ok

      {:ok, version} ->
        case Wire.validate_function_version(version) do
          :ok ->
            :ok

          {:error, :invalid_function_version} ->
            {:error, {:invalid_function_version, name, version}}
        end
    end
  end

  defp validate_unique(entries) do
    entries
    |> Enum.reduce_while(MapSet.new(), fn {name, _fun, opts}, seen ->
      key = {name, registration_version(opts)}

      if MapSet.member?(seen, key) do
        {:halt, {:error, {:duplicate_registration, name, registration_version(opts)}}}
      else
        {:cont, MapSet.put(seen, key)}
      end
    end)
    |> case do
      %MapSet{} -> :ok
      {:error, _reason} = error -> error
    end
  end

  defp validate_declaration_bound(entries) do
    count = length(entries)

    if count <= @max_declaration_pairs do
      :ok
    else
      {:error, {:declaration_too_large, count}}
    end
  end

  defp find_entry(entries, name, version) do
    Enum.find(entries, fn {entry_name, _fun, opts} ->
      entry_name == name and registration_version(opts) == version
    end)
  end

  defp declaration_pairs(entries) do
    if Enum.any?(entries, fn {_name, _fun, opts} -> registration_version(opts) != nil end) do
      Enum.map(entries, &declaration_pair/1)
    else
      []
    end
  end
end
