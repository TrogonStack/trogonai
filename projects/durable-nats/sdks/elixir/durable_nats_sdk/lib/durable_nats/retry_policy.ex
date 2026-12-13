defmodule DurableNats.RetryPolicy do
  @moduledoc """
  Application retry budget for a task whose function failed.

  This is one of three separate recovery mechanisms. Transport recovery
  handles an unreachable engine or broker, a lost lease, suspension, and replay
  divergence; worker replacement hands the task to another worker. Neither
  spends this budget.

  When the engine advertises `task.retry_accounting.v1`, the failure count is
  the run-wide envelope retained on the task. Otherwise it is worker-local and
  a replacement worker starts with a fresh budget.

  `next_delay_ms/2` takes the number of application failures so far and returns
  the delay before the next attempt, or `nil` once `max_attempts` failures have
  been reached and the task is rejected. With `max_attempts: 3`, the first and
  second failures return delays and the third rejects, so the task executes at
  most three times in this worker. Calling it with `0` returns `0` because the
  initial execution has no delay.
  """

  @enforce_keys [:max_attempts, :base_delay_ms, :max_delay_ms, :multiplier, :jitter]
  defstruct @enforce_keys

  @max_safe_integer 9_007_199_254_740_991

  @type max_attempts :: 1..9_007_199_254_740_991 | :infinity

  @type t :: %__MODULE__{
          max_attempts: max_attempts(),
          base_delay_ms: non_neg_integer(),
          max_delay_ms: non_neg_integer(),
          multiplier: number(),
          jitter: boolean()
        }

  @doc """
  Exponential back-off.

  Options: `:max_attempts` (default `:infinity`), `:base_delay_ms` (default
  `1_000`), `:max_delay_ms` (default `30_000`), `:multiplier` (default `2`) and
  `:jitter` (default `false`, adds up to `base_delay_ms` of random delay).
  `max_attempts` includes the initial execution and is an integer from 1 to
  2^53 - 1 or `:infinity`. Delays are integers from 0 to 2^53 - 1. The
  policy is run-wide with the engine's retry accounting capability and
  worker-local without it.
  """
  @spec exponential(keyword()) :: t()
  def exponential(opts \\ []) do
    new(
      Keyword.get(opts, :max_attempts, :infinity),
      Keyword.get(opts, :base_delay_ms, 1_000),
      Keyword.get(opts, :max_delay_ms, 30_000),
      Keyword.get(opts, :multiplier, 2),
      Keyword.get(opts, :jitter, false)
    )
  end

  @doc """
  Constant delay. Options: `:max_attempts` (default `:infinity`) and
  `:delay_ms` (default `1_000`).
  """
  @spec constant(keyword()) :: t()
  def constant(opts \\ []) do
    delay = Keyword.get(opts, :delay_ms, 1_000)
    new(Keyword.get(opts, :max_attempts, :infinity), delay, delay, 1, false)
  end

  @doc "A single attempt: the first failure rejects the task."
  @spec never() :: t()
  def never, do: new(1, 0, 0, 1, false)

  @doc """
  The policy of a function registered without `:retry`: exponential back-off
  with 3 attempts.
  """
  @spec default() :: t()
  def default, do: exponential(max_attempts: 3)

  @doc """
  Stable identity of this policy for a run-wide retry budget.

  The id is `retry-policy-v1:` followed by the lowercase SHA-256 hex digest of
  a canonical string containing `max_attempts`, `base_delay_ms`,
  `max_delay_ms`, `multiplier`, and `jitter`. Changing any of those values
  changes the id. The id is at most 80 bytes.
  """
  @spec policy_id(t()) :: String.t()
  def policy_id(%__MODULE__{} = policy) do
    canonical =
      [
        "v1",
        "max_attempts=#{inspect(policy.max_attempts)}",
        "base_delay_ms=#{policy.base_delay_ms}",
        "max_delay_ms=#{policy.max_delay_ms}",
        "multiplier=#{inspect(policy.multiplier)}",
        "jitter=#{if policy.jitter, do: 1, else: 0}"
      ]
      |> Enum.join(";")

    "retry-policy-v1:" <>
      (:sha256 |> :crypto.hash(canonical) |> Base.encode16(case: :lower))
  end

  @spec next_delay_ms(t(), non_neg_integer()) :: non_neg_integer() | nil
  def next_delay_ms(%__MODULE__{} = policy, attempt) when is_integer(attempt) and attempt >= 0 do
    cond do
      exhausted?(policy, attempt) -> nil
      attempt == 0 -> 0
      true -> backoff(policy, attempt)
    end
  end

  defp new(max_attempts, base, max, multiplier, jitter)
       when (max_attempts == :infinity or
               (is_integer(max_attempts) and max_attempts >= 1 and
                  max_attempts <= @max_safe_integer)) and
              is_integer(base) and base >= 0 and base <= @max_safe_integer and
              is_integer(max) and max >= 0 and max <= @max_safe_integer and
              is_number(multiplier) and multiplier >= 1 and is_boolean(jitter) do
    %__MODULE__{
      max_attempts: max_attempts,
      base_delay_ms: base,
      max_delay_ms: max,
      multiplier: multiplier,
      jitter: jitter
    }
  end

  defp exhausted?(%{max_attempts: :infinity}, _attempt), do: false
  defp exhausted?(%{max_attempts: max}, attempt), do: attempt >= max

  defp backoff(policy, attempt) do
    grown =
      Enum.reduce(2..attempt//1, min(policy.base_delay_ms, policy.max_delay_ms), fn _, delay ->
        min(delay * policy.multiplier, policy.max_delay_ms)
      end)

    jitter = if policy.jitter, do: :rand.uniform() * policy.base_delay_ms, else: 0
    round(min(grown + jitter, policy.max_delay_ms))
  end

  @doc false
  @spec to_json(t()) :: String.t()
  def to_json(%__MODULE__{} = policy) do
    Jason.encode!(%{
      "maxAttempts" => encode_attempts(policy.max_attempts),
      "baseDelayMs" => policy.base_delay_ms,
      "maxDelayMs" => policy.max_delay_ms,
      "multiplier" => policy.multiplier,
      "jitter" => policy.jitter
    })
  end

  @doc false
  @spec from_json(String.t()) :: t()
  def from_json(json) when is_binary(json) do
    decoded = Jason.decode!(json)

    new(
      decode_attempts(decoded["maxAttempts"]),
      decoded["baseDelayMs"],
      decoded["maxDelayMs"],
      decoded["multiplier"],
      decoded["jitter"]
    )
  end

  defp encode_attempts(:infinity), do: "infinity"

  defp encode_attempts(attempts)
       when is_integer(attempts) and attempts >= 1 and attempts <= @max_safe_integer,
       do: attempts

  defp decode_attempts("infinity"), do: :infinity
  defp decode_attempts(attempts) when is_integer(attempts), do: attempts
  defp decode_attempts(_attempts), do: :infinity
end
