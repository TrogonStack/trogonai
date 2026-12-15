defmodule DurableNats.TransientError do
  @moduledoc """
  Raised when the SDK cannot read or write journal state because of a
  transport failure. The worker releases the task instead of settling it, so
  the run is retried and never failed by a transient error.
  """

  defexception [:reason]

  @impl true
  def message(%{reason: reason}), do: "transient failure: #{inspect(reason)}"
end
