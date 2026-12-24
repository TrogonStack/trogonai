defmodule DurableNats.Race do
  @moduledoc """
  Branch descriptions and the recorded result of a deterministic race.

  A race waits for the branch the engine settles first. Branches are child
  calls, external waits, and timers. The winner is chosen by the engine's
  settlement sequence, never by the order a worker observes them.
  """

  alias DurableNats.{Codec, ExternalWait, Registry, Wire}

  @max_timeout_at 9_223_372_036_854_775_807
  @default_run_timeout_ms 24 * 60 * 60 * 1_000
  @settlement_capability "promise.settlement_sequence.v1"
  @choice_name "durable-nats:race"

  defmodule Result do
    @moduledoc "The winning branch of a race."
    @enforce_keys [:index, :promise_id, :value]
    @derive {Jason.Encoder, only: [:index, :promise_id, :value]}
    defstruct [:index, :promise_id, :value]

    @type t :: %__MODULE__{
            index: non_neg_integer(),
            promise_id: String.t(),
            value: term()
          }
  end

  @type branch ::
          {:run, String.t(), list()}
          | {:run, String.t(), list(), keyword()}
          | {:sleep, non_neg_integer()}
          | {:timer_at, non_neg_integer()}
          | {:external, String.t() | ExternalWait.t()}
          | {:external, String.t() | ExternalWait.t(), keyword()}

  @type normalized ::
          %{
            kind: :run,
            index: non_neg_integer(),
            fn_name: String.t(),
            args: list(),
            digest: String.t(),
            timeout_at: non_neg_integer(),
            version: String.t() | nil
          }
          | %{
              kind: :timer,
              index: non_neg_integer(),
              timeout_at: non_neg_integer()
            }
          | %{
              kind: :external,
              index: non_neg_integer(),
              wait: ExternalWait.t()
            }

  @spec settlement_capability() :: String.t()
  def settlement_capability, do: @settlement_capability

  @spec choice_name() :: String.t()
  def choice_name, do: @choice_name

  @spec max_timeout_at() :: pos_integer()
  def max_timeout_at, do: @max_timeout_at

  @spec normalize([branch()], integer(), boolean(), keyword()) ::
          {:ok, [normalized()]} | {:error, term()}
  def normalize(branches, now_ms, require_finite, opts \\ []) when is_list(branches) do
    fingerprint = Keyword.get(opts, :fingerprint, &Codec.digest/1)

    if branches == [] do
      {:error, :race_requires_a_branch}
    else
      branches
      |> Enum.with_index()
      |> Enum.reduce_while({:ok, []}, fn {branch, index}, {:ok, acc} ->
        case normalize_branch(branch, index, now_ms, require_finite, fingerprint) do
          {:ok, normalized} -> {:cont, {:ok, [normalized | acc]}}
          {:error, _reason} = error -> {:halt, error}
        end
      end)
      |> case do
        {:ok, normalized} -> {:ok, Enum.reverse(normalized)}
        {:error, _reason} = error -> error
      end
    end
  end

  defp normalize_branch({:run, fn_name, args}, index, now_ms, require_finite, fingerprint),
    do: normalize_run(fn_name, args, [], index, now_ms, require_finite, fingerprint)

  defp normalize_branch({:run, fn_name, args, opts}, index, now_ms, require_finite, fingerprint)
       when is_list(opts),
       do: normalize_run(fn_name, args, opts, index, now_ms, require_finite, fingerprint)

  defp normalize_branch({:sleep, milliseconds}, index, now_ms, require_finite, _fingerprint)
       when is_integer(milliseconds) and milliseconds >= 0 do
    normalize_timer(now_ms + milliseconds, index, require_finite)
  end

  defp normalize_branch({:timer_at, timeout_at}, index, _now_ms, require_finite, _fingerprint),
    do: normalize_timer(timeout_at, index, require_finite)

  defp normalize_branch({:external, wait}, index, _now_ms, require_finite, _fingerprint),
    do: normalize_external(wait, [], index, require_finite)

  defp normalize_branch({:external, wait, opts}, index, _now_ms, require_finite, _fingerprint)
       when is_list(opts),
       do: normalize_external(wait, opts, index, require_finite)

  defp normalize_branch(branch, index, _now_ms, _require_finite, _fingerprint),
    do: {:error, {:invalid_race_branch, index, branch}}

  defp normalize_run(fn_name, args, opts, index, now_ms, require_finite, fingerprint) do
    cond do
      not is_binary(fn_name) or fn_name == "" ->
        {:error, {:invalid_race_branch, index, {:run, fn_name, args, opts}}}

      not is_list(args) ->
        {:error, {:invalid_race_branch, index, {:run, fn_name, args, opts}}}

      Registry.reserved?(fn_name) ->
        {:error, {:reserved_function_name, fn_name}}

      true ->
        with {:ok, timeout_at} <-
               branch_timeout(opts, now_ms, @default_run_timeout_ms, index, require_finite),
             {:ok, version} <- branch_version(opts, index) do
          {:ok,
           %{
             kind: :run,
             index: index,
             fn_name: fn_name,
             args: args,
             digest: fingerprint.(args),
             timeout_at: timeout_at,
             version: version
           }}
        end
    end
  end

  defp branch_version(opts, index) do
    case Keyword.fetch(opts, :version) do
      :error ->
        {:ok, nil}

      {:ok, nil} ->
        {:ok, nil}

      {:ok, version} ->
        case Wire.validate_function_version(version) do
          :ok ->
            {:ok, version}

          {:error, :invalid_function_version} ->
            {:error, {:invalid_race_branch_version, index, version}}
        end
    end
  end

  defp normalize_timer(timeout_at, index, require_finite) do
    if valid_timeout_at?(timeout_at) and (not require_finite or finite?(timeout_at)) do
      {:ok, %{kind: :timer, index: index, timeout_at: timeout_at}}
    else
      {:error, {:race_branch_without_finite_timeout, index}}
    end
  end

  defp normalize_external(wait, opts, index, require_finite) do
    with {:ok, %ExternalWait{} = wait} <- external_wait(wait, opts),
         :ok <- require_finite_timeout(wait.timeout_at, index, require_finite) do
      {:ok, %{kind: :external, index: index, wait: wait}}
    end
  end

  defp external_wait(%ExternalWait{} = wait, []), do: {:ok, wait}
  defp external_wait(%ExternalWait{}, _opts), do: {:error, :external_wait_options_conflict}

  defp external_wait(id, opts) do
    case ExternalWait.new(id, opts) do
      {:ok, wait} -> {:ok, wait}
      {:error, reason} -> {:error, reason}
    end
  end

  defp require_finite_timeout(_timeout_at, _index, false), do: :ok

  defp require_finite_timeout(timeout_at, index, true) do
    if finite?(timeout_at), do: :ok, else: {:error, {:race_branch_without_finite_timeout, index}}
  end

  defp branch_timeout(opts, now_ms, default_ms, index, require_finite) do
    timeout_at =
      case {Keyword.fetch(opts, :timeout_at), Keyword.fetch(opts, :timeout_ms)} do
        {{:ok, _}, {:ok, _}} ->
          :conflict

        {{:ok, at}, :error} when is_integer(at) and at >= 0 ->
          at

        {{:ok, _}, :error} ->
          :invalid

        {:error, {:ok, :infinity}} ->
          @max_timeout_at

        {:error, {:ok, ms}} when is_integer(ms) and ms >= 0 ->
          now_ms + ms

        {:error, {:ok, _}} ->
          :invalid

        {:error, :error} ->
          now_ms + default_ms
      end

    cond do
      timeout_at == :conflict ->
        {:error, {:invalid_race_branch_timeout, index}}

      timeout_at == :invalid ->
        {:error, {:invalid_race_branch_timeout, index}}

      require_finite and not finite?(timeout_at) ->
        {:error, {:race_branch_without_finite_timeout, index}}

      true ->
        {:ok, timeout_at}
    end
  end

  defp valid_timeout_at?(timeout_at),
    do: is_integer(timeout_at) and timeout_at >= 0 and timeout_at <= @max_timeout_at

  defp finite?(timeout_at), do: valid_timeout_at?(timeout_at) and timeout_at < @max_timeout_at
end
