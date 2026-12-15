defmodule DurableNats.EngineInfo do
  @moduledoc """
  Discovery metadata reported by one engine instance.

  `scope` describes the responding process only. It does not establish a
  deployment-wide capability contract.
  """

  @enforce_keys [:protocol_version, :engine_version, :instance_id, :capabilities, :scope]
  defstruct [:protocol_version, :engine_version, :instance_id, :capabilities, :scope]

  @type t :: %__MODULE__{
          protocol_version: String.t(),
          engine_version: String.t(),
          instance_id: String.t(),
          capabilities: MapSet.t(String.t()),
          scope: String.t()
        }

  @kind "engine.info"
  @capability "engine.info.v1"
  @scope "responding_instance"

  @doc "The request kind used for engine discovery."
  @spec kind() :: String.t()
  def kind, do: @kind

  @doc "The initial capability that advertises discovery support."
  @spec capability() :: String.t()
  def capability, do: @capability

  @doc "The scope reported by an engine for its own process."
  @spec scope() :: String.t()
  def scope, do: @scope

  @doc false
  @spec from_wire(term()) :: {:ok, t()} | {:error, term()}
  def from_wire(data) when is_map(data) do
    with {:ok, protocol_version} <- required_string(data, "protocolVersion", :protocol_version),
         {:ok, engine_version} <- required_string(data, "engineVersion", :engine_version),
         {:ok, instance_id} <- required_string(data, "instanceId", :instance_id),
         {:ok, scope} <- required_string(data, "scope", :scope),
         {:ok, capabilities} <- capabilities(data) do
      {:ok,
       %__MODULE__{
         protocol_version: protocol_version,
         engine_version: engine_version,
         instance_id: instance_id,
         capabilities: capabilities,
         scope: scope
       }}
    end
  end

  def from_wire(data), do: {:error, {:invalid_engine_info, data}}

  defp required_string(data, string_key, atom_key) do
    case fetch(data, string_key, atom_key) do
      value when is_binary(value) -> {:ok, value}
      _ -> {:error, {:invalid_engine_info, {atom_key, :expected_string}}}
    end
  end

  defp capabilities(data) do
    case fetch(data, "capabilities", :capabilities) do
      nil ->
        {:ok, MapSet.new()}

      values when is_list(values) ->
        if Enum.all?(values, &is_binary/1) do
          {:ok, MapSet.new(values)}
        else
          {:error, {:invalid_engine_info, {:capabilities, :expected_string_list}}}
        end

      _ ->
        {:error, {:invalid_engine_info, {:capabilities, :expected_string_list}}}
    end
  end

  defp fetch(data, string_key, atom_key) do
    cond do
      Map.has_key?(data, string_key) -> Map.get(data, string_key)
      Map.has_key?(data, atom_key) -> Map.get(data, atom_key)
      true -> nil
    end
  end
end
