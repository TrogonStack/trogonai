defmodule DurableNats.TaskDelivery do
  @moduledoc false

  @enforce_keys [:task_id, :version]
  defstruct [:task_id, :version]

  @type t :: %__MODULE__{task_id: String.t(), version: non_neg_integer()}

  @spec new(String.t(), non_neg_integer()) :: t()
  def new(task_id, version), do: %__MODULE__{task_id: task_id, version: version}
end
