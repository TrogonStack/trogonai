defmodule DurableNats.SuspendError do
  defexception [:child_id, :child_ids]

  @impl true
  def message(%{child_id: child_id}), do: "suspend awaiting #{child_id}"

  @doc false
  @spec awaited(Exception.t()) :: [String.t()]
  def awaited(%{child_ids: child_ids}) when is_list(child_ids) and child_ids != [],
    do: child_ids

  def awaited(%{child_id: child_id}), do: [child_id]
end
