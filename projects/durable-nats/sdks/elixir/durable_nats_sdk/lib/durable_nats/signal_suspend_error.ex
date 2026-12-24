defmodule DurableNats.SignalSuspendError do
  @moduledoc """
  Raised when a waiting signal receive has already suspended its task.

  The engine registers the waiter and suspends the task as part of
  `signal.receive`, so the worker must not send `task.suspend` again.
  """

  defexception [:task_id, :inbox, :signal]

  @impl true
  def message(%{task_id: task_id, signal: signal}) do
    "task #{task_id} suspended waiting for signal #{signal}"
  end
end
