defmodule DurableNats.InterruptedError do
  @moduledoc """
  A non idempotent function started on a previous attempt and left no recorded
  outcome, so it may or may not have taken effect.
  """

  defexception [:child_id]

  @impl true
  def message(%{child_id: child_id}), do: "effect interrupted at #{child_id}"
end
