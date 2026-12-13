defmodule DurableNats.ChildRejectedError do
  @moduledoc """
  A child workflow settled without resolving successfully.

  `DurableNats.Context.run/3` returns this error when the child promise state
  is `"rejected"`, `"rejected_timedout"`, or `"rejected_canceled"` and the child
  is not an interrupted effect. `child_id` is the durable child promise ID,
  `state` is the settled promise state, and `reason` is the decoded rejection
  value.
  """

  defexception [:child_id, :state, :reason]

  @type t :: %__MODULE__{child_id: String.t(), state: String.t(), reason: term()}

  @impl true
  def message(%{child_id: child_id, state: state, reason: reason}) do
    "child #{inspect(child_id)} settled as #{state} with reason: #{inspect(reason)}"
  end
end
