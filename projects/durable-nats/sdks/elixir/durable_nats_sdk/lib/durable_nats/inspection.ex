defmodule DurableNats.Inspection.Result do
  @moduledoc "The engine's read model for one run."

  defstruct root: nil,
            observed_at: 0,
            reason: nil,
            observations: nil,
            compensation: nil,
            missing_evidence: [],
            truncated: false,
            raw: nil

  @type t :: %__MODULE__{
          root: map() | nil,
          observed_at: integer(),
          reason: map() | nil,
          observations: map() | nil,
          compensation: DurableNats.Compensation.Record.t() | nil,
          missing_evidence: [term()],
          truncated: boolean(),
          raw: map()
        }
end

defmodule DurableNats.Inspection do
  @moduledoc "Read the engine inspection view for a run."

  alias DurableNats.{Cancellation, Compensation}

  @doc "Inspect a run. Pass `transport: :nats` for an engine without Connect inspection."
  @spec get(DurableNats.Client.t(), String.t(), keyword()) ::
          {:ok, DurableNats.Inspection.Result.t()} | {:error, term()}
  def get(client, run_id, opts \\ []) when is_binary(run_id) do
    transport = Keyword.get(opts, :transport, default_transport(client))

    case Cancellation.request_transport(
           client,
           transport,
           "run.inspect",
           %{"id" => run_id},
           opts
         ) do
      {:ok, response} ->
        data = Map.get(response, :data) || Map.get(response, "data") || %{}

        {:ok,
         %DurableNats.Inspection.Result{
           root: value(data, "root", :root),
           observed_at: integer(value(data, "observedAt", :observedAt)),
           reason: value(data, "reason", :reason),
           observations: value(data, "observations", :observations),
           compensation:
             data
             |> value("compensation", :compensation)
             |> Compensation.normalize_record(),
           missing_evidence: list(value(data, "missingEvidence", :missingEvidence)),
           truncated: value(data, "truncated", :truncated) == true,
           raw: data
         }}

      {:error, reason} ->
        {:error, Compensation.Error.from_reason(reason, %{}, "run.inspect") || reason}
    end
  end

  defp default_transport(%{transport: transport}) when is_function(transport, 2), do: :connect
  defp default_transport(_client), do: :nats

  defp value(map, string_key, atom_key) when is_map(map) do
    cond do
      Map.has_key?(map, string_key) -> Map.get(map, string_key)
      Map.has_key?(map, atom_key) -> Map.get(map, atom_key)
      true -> nil
    end
  end

  defp value(_map, _string_key, _atom_key), do: nil

  defp integer(value) when is_integer(value), do: value
  defp integer(value) when is_binary(value), do: DurableNats.Wire.coerce_int64(value)
  defp integer(_value), do: 0

  defp list(value) when is_list(value), do: value
  defp list(_value), do: []
end
