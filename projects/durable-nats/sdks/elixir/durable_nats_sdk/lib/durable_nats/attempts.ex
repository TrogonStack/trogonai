defmodule DurableNats.Attempts do
  @moduledoc """
  Application failure counts held by one worker process.

  Without the engine retry accounting capability, this table backs the
  application retry budget and a replacement worker starts with an empty
  table and a fresh budget. With the capability, the worker seeds the table
  from the retained task envelope for telemetry; the engine owns the budget.
  Transport recovery, lease loss, suspension, and replay divergence do not
  increment it.

  An entry is removed when its task resolves, is rejected, is abandoned after
  lease loss, or is found already acquired or missing. The table is unbounded
  and has no eviction policy.
  """

  @opaque t :: :ets.tid()

  @spec new() :: t()
  def new, do: :ets.new(__MODULE__, [:set, :public])

  @spec record_failure(t(), String.t()) :: pos_integer()
  def record_failure(table, task_id), do: :ets.update_counter(table, task_id, 1, {task_id, 0})

  @doc "Set the count exposed by telemetry for `task_id`."
  @spec put(t(), String.t(), pos_integer()) :: :ok
  def put(table, task_id, count) when is_integer(count) and count > 0 do
    :ets.insert(table, {task_id, count})
    :ok
  end

  @doc "Return the application failures charged to `task_id` in this worker."
  @spec count(t(), String.t()) :: non_neg_integer()
  def count(table, task_id) do
    case :ets.lookup(table, task_id) do
      [{^task_id, count}] -> count
      [] -> 0
    end
  end

  @spec clear(t(), String.t()) :: :ok
  def clear(table, task_id) do
    :ets.delete(table, task_id)
    :ok
  end
end
