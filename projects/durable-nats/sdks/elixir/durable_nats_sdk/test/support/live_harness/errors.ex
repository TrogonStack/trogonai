defmodule DurableNats.LiveHarness.PrerequisiteError do
  @moduledoc false
  defexception [:reason]

  @impl true
  def message(%{reason: reason}), do: reason
end

defmodule DurableNats.LiveHarness.IsolationError do
  @moduledoc false
  defexception [:reason]

  @impl true
  def message(%{reason: reason}), do: reason
end
