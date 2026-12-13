defmodule DurableNats.LeaseLostError do
  @moduledoc """
  Raised when the server refuses a task-scoped write with a conflict because
  this worker no longer holds the task version, so another worker owns the
  task now. The worker abandons the attempt without releasing or settling the
  task and without spending an attempt.
  """

  defexception [:child_id, :reason]

  @impl true
  def message(%{child_id: child_id, reason: reason}),
    do: "lease lost while writing #{child_id}: #{inspect(reason)}"
end
