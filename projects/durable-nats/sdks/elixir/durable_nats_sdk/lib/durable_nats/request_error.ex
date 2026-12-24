defmodule DurableNats.RequestError do
  @moduledoc """
  Raised when the server refuses a request made while a function runs with a
  client error (4xx), for example a `task.fence` for a task this worker no
  longer holds. It is an application failure: the worker applies the
  function's retry policy instead of releasing the task.
  """

  defexception [:child_id, :reason]

  @impl true
  def message(%{child_id: child_id, reason: {status, kind, data}}),
    do: "#{kind} for #{child_id} refused with status #{status}: #{inspect(data)}"

  def message(%{child_id: child_id, reason: reason}),
    do: "request for #{child_id} refused: #{inspect(reason)}"
end
