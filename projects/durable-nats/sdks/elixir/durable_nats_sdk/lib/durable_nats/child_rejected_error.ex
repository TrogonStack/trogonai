defmodule DurableNats.ChildRejectedError do
  @moduledoc """
  A child workflow settled without resolving successfully.

  `DurableNats.Context.run/3` returns this error when the child promise state
  is `"rejected"`, `"rejected_timedout"`, or `"rejected_canceled"` and the child
  is not an interrupted effect. `child_id` is the durable child promise ID,
  `state` is the settled promise state, and `reason` is the decoded rejection
  value.
  """

  defexception [:child_id, :state, :reason, :summary]

  @type t :: %__MODULE__{
          child_id: String.t(),
          state: String.t(),
          reason: term(),
          summary: String.t() | nil
        }

  @doc false
  @spec summary(term()) :: String.t()
  def summary(%{"name" => name, "message" => message})
      when is_binary(name) and is_binary(message),
      do: "#{name}: #{message}"

  def summary(%{name: name, message: message})
      when is_binary(name) and is_binary(message),
      do: "#{name}: #{message}"

  def summary(_reason), do: "protected failure"

  @impl true
  def message(%{child_id: child_id, state: state, reason: reason, summary: summary}) do
    rendered = if is_binary(summary), do: summary, else: inspect(reason)
    "child #{inspect(child_id)} settled as #{state} with reason: #{rendered}"
  end
end

defimpl Inspect, for: DurableNats.ChildRejectedError do
  def inspect(error, _opts) do
    "#DurableNats.ChildRejectedError<#{Exception.message(error)}>"
  end
end
