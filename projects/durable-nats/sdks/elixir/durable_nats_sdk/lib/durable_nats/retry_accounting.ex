defmodule DurableNats.RetryAccounting do
  @moduledoc false

  alias DurableNats.{ChildRejectedError, ExternalWait, InterruptedError, RetryPolicy}

  @capability "task.retry_accounting.v1"
  @failure_classes ~w(
    business
    infrastructure
    lease_loss
    cancellation
    timeout
    unknown_provider_outcome
  )
  @retry_after_max_ms 31_536_000_000

  @spec capability() :: String.t()
  def capability, do: @capability

  @spec failure_classes() :: [String.t()]
  def failure_classes, do: @failure_classes

  @spec retry_after_max_ms() :: pos_integer()
  def retry_after_max_ms, do: @retry_after_max_ms

  @spec failure_class(term()) :: String.t()
  def failure_class(%InterruptedError{}), do: "unknown_provider_outcome"

  def failure_class(%ChildRejectedError{state: "rejected_timedout"}), do: "timeout"
  def failure_class(%ChildRejectedError{state: "rejected_canceled"}), do: "cancellation"

  def failure_class(%ExternalWait.RejectedError{state: "rejected_timedout"}), do: "timeout"
  def failure_class(%ExternalWait.RejectedError{state: "rejected_canceled"}), do: "cancellation"

  def failure_class(_exception), do: "business"

  @spec decision(RetryPolicy.t(), term(), integer()) :: map()
  def decision(policy, exception, delay_ms) do
    %{
      "policyId" => RetryPolicy.policy_id(policy),
      "failureClass" => failure_class(exception),
      "retryAfter" => retry_after_ms(delay_ms)
    }
  end

  @spec retry_after_ms(integer()) :: non_neg_integer()
  def retry_after_ms(delay_ms) when is_integer(delay_ms) and delay_ms > 0,
    do: min(delay_ms, @retry_after_max_ms)

  def retry_after_ms(_delay_ms), do: 0
end
