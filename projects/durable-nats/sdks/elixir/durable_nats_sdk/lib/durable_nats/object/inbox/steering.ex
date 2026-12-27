defmodule DurableNats.Object.Inbox.Steering do
  @moduledoc false

  @max_u32 4_294_967_295

  def pending(record), do: Map.get(record, :pending, [])

  def enqueue(record, id, instruction) do
    accepted = Map.get(record, :accepted, %{})
    headers = Map.get(instruction, "headers", %{}) |> Enum.sort()

    fingerprint =
      :crypto.hash(:sha256, :erlang.term_to_binary({headers, instruction["data"]}))
      |> Base.encode64()

    pending = pending(record)
    sequence = Map.get(record, :ack, 0) + length(pending) + 1

    cond do
      accepted[id] == fingerprint ->
        {:ok, record}

      Map.has_key?(accepted, id) ->
        {:error, "instruction_conflict"}

      record["status"] not in ["queued", "running", "suspended"] ->
        {:error, "invocation_finished"}

      length(pending) >= 100 ->
        {:error, "instruction_limit"}

      sequence > @max_u32 ->
        {:error, "sequence_exhausted"}

      true ->
        item = %{"sequence" => sequence, "instructionId" => id, "instruction" => instruction}

        updated =
          record
          |> Map.put(:pending, pending ++ [item])
          |> Map.put(:accepted, Map.put(accepted, id, fingerprint))

        {:ok, updated}
    end
  end

  def read(inbox, record) do
    items = pending(record)
    through = Map.get(record, :ack, 0) + length(items)
    {put_in(inbox.owner.read_through, through), Map.put(record, "instructions", items)}
  end

  # The caller publishes the updated record only if state and outgoing messages commit.
  def prepare(inbox, record, request) do
    previous = Map.get(record, :ack, 0)
    through = request["ackSteeringThrough"]
    count = if through in [nil, 0], do: 0, else: through - previous
    pending = pending(record)

    cond do
      count < 0 or (through || 0) > inbox.owner.read_through ->
        {:error, "invalid_ack"}

      request["action"] == "complete" and count < length(pending) ->
        if is_nil(through), do: {:error, "steering_pending"}, else: :requeue

      count == 0 ->
        {:ok, record}

      true ->
        {:ok, record |> Map.put(:ack, through) |> Map.put(:pending, Enum.drop(pending, count))}
    end
  end
end
