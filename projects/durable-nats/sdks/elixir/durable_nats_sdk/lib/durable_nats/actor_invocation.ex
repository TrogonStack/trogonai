defmodule DurableNats.ActorInvocation do
  @moduledoc """
  A retained actor call. `invocation_id` and `sequence` survive retries.
  `attempt` counts the initial claim and retries. Resuming a wait continues
  the same attempt. `checkpoint_index` counts acknowledged progress
  writes and distinguishes a JSON null checkpoint from no checkpoint.
  """

  alias DurableNats.Object.Wire

  @enforce_keys [
    :name,
    :key,
    :invocation_id,
    :method,
    :status,
    :sequence,
    :attempt,
    :max_attempts,
    :checkpoint_index,
    :input
  ]
  defstruct @enforce_keys ++
              [
                :progress,
                :result,
                :wait_id,
                :steering,
                :resume_value,
                :outbox
              ]

  @type t :: %__MODULE__{
          name: String.t(),
          key: String.t(),
          invocation_id: String.t(),
          method: String.t(),
          status: :queued | :running | :suspended | :succeeded | :failed | :cancelled,
          sequence: pos_integer(),
          attempt: non_neg_integer(),
          max_attempts: pos_integer(),
          checkpoint_index: non_neg_integer(),
          input: term(),
          progress: term(),
          result: term(),
          wait_id: String.t() | nil,
          steering: [term()],
          resume_value: term(),
          outbox: [map()]
        }

  @statuses %{
    "queued" => :queued,
    "running" => :running,
    "suspended" => :suspended,
    "succeeded" => :succeeded,
    "failed" => :failed,
    "cancelled" => :cancelled
  }
  @max_u32 4_294_967_295

  @doc false
  def decode(%{"status" => "idle"} = data, %{"action" => "claim"}) when map_size(data) == 1,
    do: {:ok, :idle}

  def decode(data, request) do
    status = @statuses[data["status"]]
    index = data["checkpointIndex"]

    with true <- valid_address?(data, request),
         true <- valid_status?(data, status),
         true <- valid_action?(request, data, status),
         true <- index in 0..@max_u32 and Map.has_key?(data, "progress") == (index != 0),
         true <- index == 0 or data["attempt"] > 0,
         true <- Map.has_key?(data, "result") == (status == :succeeded),
         {:ok, input} <- Wire.decode(data["input"]),
         {:ok, progress} <- optional(data, "progress"),
         {:ok, result} <- optional(data, "result"),
         {:ok, resume_value} <- optional(data, "resumeValue") do
      {:ok,
       %__MODULE__{
         name: data["name"],
         key: data["key"],
         invocation_id: data["invocationId"],
         method: data["method"],
         status: status,
         sequence: data["sequence"],
         attempt: data["attempt"],
         max_attempts: data["maxAttempts"],
         checkpoint_index: index,
         input: input,
         progress: progress,
         result: result,
         wait_id: data["waitId"],
         steering: decode_list(data, "steering"),
         resume_value: resume_value,
         outbox: decode_list(data, "outbox")
       }}
    else
      _ -> {:error, :invalid_object_reply}
    end
  end

  defp valid_address?(data, request) do
    Enum.all?(~w(name key method invocationId), fn field ->
      Wire.identifier?(data[field]) and
        (not Map.has_key?(request, field) or request[field] == data[field])
    end)
  end

  defp valid_status?(data, status) do
    max = data["maxAttempts"]
    attempt = data["attempt"]

    data["sequence"] in 1..@max_u32 and max in 1..100 and is_integer(attempt) and
      attempt >= 0 and attempt <= max and
      case status do
        :queued -> true
        :suspended -> true
        :cancelled -> true
        nil -> false
        _ -> attempt > 0
      end
  end

  defp valid_action?(%{"action" => "claim"}, data, status),
    do:
      status == :running and Wire.identifier?(data["turnToken"]) and
        (data["checkpointIndex"] == 0 or Map.has_key?(data, "state"))

  defp valid_action?(request, data, status) do
    not Map.has_key?(data, "turnToken") and not Map.has_key?(data, "state") and
      case request["action"] do
        "submit" ->
          data["maxAttempts"] == request["maxAttempts"] and
            same_value?(data["input"], request["input"])

        "get" ->
          true

        "cancel" ->
          status in [:cancelled, :failed, :succeeded, :suspended]

        "suspend" ->
          status == :suspended

        "resume" ->
          status == :queued

        "steer" ->
          status in [:queued, :running, :suspended]

        "send" ->
          status in [:queued, :running, :suspended, :succeeded, :failed, :cancelled]

        "renew" ->
          status == :running

        "checkpoint" ->
          status == :running and data["checkpointIndex"] == request["checkpointIndex"] + 1 and
            same_value?(data["progress"], request["progress"])

        "complete" ->
          status == :succeeded and data["checkpointIndex"] == request["checkpointIndex"] and
            same_value?(data["result"], request["result"])

        "fail" ->
          status == :failed or (request["retryable"] and status == :queued)
      end
  end

  defp same_value?(%{"data" => bytes} = value, %{"data" => bytes} = sent),
    do: Map.get(value, "headers", %{}) == Map.get(sent, "headers", %{})

  defp same_value?(_, _), do: false

  defp decode_list(data, field) do
    case Map.get(data, field, []) do
      values when is_list(values) ->
        Enum.flat_map(values, fn value ->
          case decode_item(field, value) do
            {:ok, decoded} -> [decoded]
            _ -> []
          end
        end)

      value when is_map(value) ->
        case decode_item(field, value) do
          {:ok, decoded} -> [decoded]
          _ -> []
        end

      _ ->
        []
    end
  end

  defp decode_item("outbox", value) do
    with {:ok, %{"payload" => payload} = intent} <- Wire.decode(value),
         {:ok, decoded_payload} <- Wire.decode(payload) do
      {:ok, Map.put(intent, "payload", decoded_payload)}
    else
      {:ok, decoded} -> {:ok, decoded}
      error -> error
    end
  end

  defp decode_item(_field, value), do: Wire.decode(value)

  defp optional(data, field) do
    case Map.fetch(data, field) do
      :error -> {:ok, nil}
      {:ok, value} -> Wire.decode(value)
    end
  end
end
