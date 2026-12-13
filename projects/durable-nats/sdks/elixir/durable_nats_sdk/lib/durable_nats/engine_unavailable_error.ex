defmodule DurableNats.EngineUnavailableError do
  @moduledoc """
  Engine discovery did not complete because of a transient transport or
  server condition. A later attempt can succeed.
  """

  defexception [:message, :reason, :status]

  @type t :: %__MODULE__{
          message: String.t() | nil,
          reason: term(),
          status: integer() | nil
        }

  @impl true
  def message(%{message: message}) when is_binary(message), do: message
  def message(_error), do: "engine discovery is unavailable"
end
