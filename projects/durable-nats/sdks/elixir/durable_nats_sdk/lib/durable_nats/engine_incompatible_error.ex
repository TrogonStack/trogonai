defmodule DurableNats.EngineIncompatibleError do
  @moduledoc """
  The responding engine cannot satisfy the requested discovery contract.

  For a successful discovery response that lacks required capabilities,
  `missing_capabilities` contains the missing names and `engine_info` contains
  the response. For an engine without discovery support, `status` preserves
  the transport status that established the incompatibility.
  """

  defexception [:message, :missing_capabilities, :engine_info, :status]

  @type t :: %__MODULE__{
          message: String.t() | nil,
          missing_capabilities: MapSet.t(String.t()),
          engine_info: DurableNats.EngineInfo.t() | nil,
          status: integer() | nil
        }

  @impl true
  def message(%{message: message}) when is_binary(message), do: message
  def message(_error), do: "engine is incompatible"
end
