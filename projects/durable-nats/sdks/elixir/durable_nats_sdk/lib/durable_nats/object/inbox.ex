defmodule DurableNats.Object.Inbox do
  @moduledoc false

  alias DurableNats.Object.Wire

  @kind "object.invoke"
  @max_u32 4_294_967_295
  @required_fields %{
    "submit" => ~w(key invocationId method input maxAttempts),
    "get" => ~w(key invocationId),
    "cancel" => ~w(key invocationId),
    "suspend" => ~w(key invocationId waitId),
    "resume" => ~w(key invocationId),
    "steer" => ~w(key invocationId instruction),
    "send" => ~w(key invocationId messageId targetName targetKey payload),
    "claim" => ~w(method leaseMs),
    "renew" => ~w(key invocationId turnToken leaseMs),
    "checkpoint" => ~w(key invocationId turnToken checkpointIndex state progress),
    "complete" => ~w(key invocationId turnToken checkpointIndex state result),
    "fail" => ~w(key invocationId turnToken retryable)
  }
  @optional_fields %{
    "suspend" => ~w(turnToken),
    "resume" => ~w(waitId value),
    "steer" => ~w(turnToken),
    "send" => ~w(turnToken),
    "checkpoint" => ~w(messages),
    "complete" => ~w(messages)
  }

  def dispatch(state, data) do
    {origin, request} = Map.pop(data, :object_origin, "local")

    request =
      if request["action"] == "submit", do: Map.put_new(request, "maxAttempts", 3), else: request

    cond do
      not Wire.identifier?(origin) or not valid?(request) ->
        error(state, 400, "invalid_invocation")

      request["action"] == "claim" ->
        claim(state, origin, request)

      true ->
        key = Jason.encode!([origin, request["name"], request["key"]])

        inbox =
          Map.get(state.actor_inboxes, key, %{
            origin: origin,
            name: request["name"],
            last: 0,
            order: [],
            records: %{},
            owner: nil
          })

        record = inbox.records[request["invocationId"]]

        case apply_request(state, key, inbox, record, request) do
          {:ok, reply, next} -> {:ok, public(reply), next}
          error -> error
        end
    end
  end

  @doc false
  def dispatch_messages(state) do
    state = expire(state)

    state.actor_messages
    |> Enum.filter(fn {_id, intent} -> not intent["delivered"] end)
    |> Enum.sort_by(fn {id, _intent} -> id end)
    |> Enum.reduce(state, fn {id, intent}, current -> dispatch_message(current, id, intent) end)
  end

  defp valid?(%{"action" => action, "name" => name} = request)
       when is_map_key(@required_fields, action) do
    required = @required_fields[action]
    optional = Map.get(@optional_fields, action, [])
    fields = ["name", "action" | required]

    Wire.identifier?(name) and
      Enum.all?(Map.keys(request), &(&1 in (fields ++ optional))) and
      Enum.all?(required, &Map.has_key?(request, &1)) and
      Enum.all?(Map.keys(request) -- fields, &(&1 in optional)) and
      Enum.all?(request, fn {field, value} -> valid_field?(field, value) end)
  end

  defp valid?(_), do: false

  defp valid_field?(field, value)
       when field in [
              "name",
              "key",
              "invocationId",
              "method",
              "turnToken",
              "waitId",
              "messageId",
              "targetName",
              "targetKey",
              "signalId"
            ],
       do: Wire.identifier?(value)

  defp valid_field?(field, value)
       when field in ["input", "progress", "result", "state", "value", "instruction", "payload"],
       do: Wire.value?(value) and Wire.identifier?(value["data"])

  defp valid_field?("messages", messages) when is_list(messages),
    do: Enum.all?(messages, &valid_message?/1)

  defp valid_field?("leaseMs", value), do: is_integer(value) and value in 1_000..300_000
  defp valid_field?("checkpointIndex", value), do: is_integer(value) and value in 0..@max_u32
  defp valid_field?("maxAttempts", value), do: is_integer(value) and value in 1..100
  defp valid_field?("retryable", value), do: is_boolean(value)
  defp valid_field?("action", value), do: is_binary(value)
  defp valid_field?(_, _), do: false

  defp valid_message?(%{
         "messageId" => id,
         "targetName" => name,
         "targetKey" => key,
         "payload" => payload
       }),
       do:
         Wire.identifier?(id) and Wire.identifier?(name) and Wire.identifier?(key) and
           Wire.value?(payload) and Wire.identifier?(payload["data"])

  defp valid_message?(_), do: false

  def last_sequence(state, key), do: state.actor_inboxes[key][:last] || 0

  def blocks?(state, key, sequence \\ @max_u32) do
    case head(state.actor_inboxes[key]) do
      nil -> false
      record -> record["sequence"] <= sequence
    end
  end

  def expire(state) do
    inboxes =
      Map.new(state.actor_inboxes, fn
        {key, %{owner: %{until: until}} = inbox} when until <= state.now ->
          {key, fail(inbox, head(inbox), true)}

        entry ->
          entry
      end)

    %{state | actor_inboxes: inboxes}
  end

  defp head(%{order: [%{id: id} | _], records: records}), do: records[id]
  defp head(_), do: nil

  defp public(record), do: Map.drop(record, [:continue_attempt, :resume_value])

  defp claim(state, origin, request) do
    eligible =
      state.actor_inboxes
      |> Stream.filter(fn {key, inbox} ->
        record = head(inbox)

        inbox.origin == origin and inbox.name == request["name"] and
          record != nil and record["status"] == "queued" and
          record["method"] == request["method"] and
          is_nil(inbox.owner) and is_nil(state.object_turns[key]) and
          not earlier?(state.object_waiters[key], record["sequence"])
      end)
      |> Enum.min_by(fn {_, inbox} -> {hd(inbox.order).at, head(inbox)["key"]} end, fn -> nil end)

    case eligible do
      nil ->
        {:ok, %{"status" => "idle"}, state}

      {key, inbox} ->
        token = Integer.to_string(System.unique_integer([:positive, :monotonic]))
        owner = %{token: token, until: state.now + request["leaseMs"]}
        {continuing, record} = Map.pop(head(inbox), :continue_attempt, false)
        attempt = if continuing, do: record["attempt"], else: record["attempt"] + 1
        record = %{record | "status" => "running", "attempt" => attempt}
        updated = save(%{inbox | owner: owner}, Map.delete(record, "steering"))
        response = Map.put(public(record), "turnToken", token)

        response =
          case Map.fetch(record, :resume_value) do
            {:ok, value} -> Map.put(response, "resumeValue", value)
            :error -> response
          end

        response =
          case state.objects[key] do
            nil -> response
            object -> Map.put(response, "state", object.state)
          end

        {:ok, response, put_in(state, [:actor_inboxes, key], updated)}
    end
  end

  defp earlier?([first | _], sequence), do: Map.get(first, :sequence, 0) < sequence
  defp earlier?(_, _), do: false

  defp apply_request(state, key, inbox, record, %{"action" => "submit"} = request) do
    intent = Map.take(request, ~w(name key invocationId method maxAttempts input))

    intent =
      if intent["input"]["headers"] == %{},
        do: update_in(intent["input"], &Map.delete(&1, "headers")),
        else: intent

    cond do
      record && Map.take(record, Map.keys(intent)) != intent ->
        error(state, 409, "invocation_conflict")

      record ->
        {:ok, record, state}

      inbox.last == @max_u32 ->
        error(state, 409, "sequence_exhausted")

      true ->
        id = intent["invocationId"]
        sequence = inbox.last + 1

        record =
          Map.merge(intent, %{
            "status" => "queued",
            "sequence" => sequence,
            "attempt" => 0,
            "checkpointIndex" => 0
          })

        updated =
          save(
            %{inbox | last: sequence, order: inbox.order ++ [%{id: id, at: state.now}]},
            record
          )

        reply(state, key, updated, id)
    end
  end

  defp apply_request(state, _, _, nil, _), do: error(state, 404, "invocation_not_found")
  defp apply_request(state, _, _, record, %{"action" => "get"}), do: {:ok, record, state}

  defp apply_request(state, key, inbox, record, %{"action" => "cancel"}) do
    updated =
      if record["status"] in ["queued", "running", "suspended"],
        do: finish(inbox, record, "cancelled"),
        else: inbox

    reply(state, key, updated, record["invocationId"])
  end

  defp apply_request(state, key, inbox, record, request) do
    id = record["invocationId"]

    cond do
      request["action"] == "resume" ->
        resume(state, key, inbox, record, request)

      request["action"] == "steer" ->
        steer(state, key, inbox, record, request)

      request["action"] == "send" ->
        send_intent(state, key, inbox, record, request)

      request["action"] == "suspend" ->
        suspend(state, key, inbox, record, request)

      request["action"] in ["renew", "fail", "checkpoint", "complete"] and
          (record["status"] != "running" or inbox.owner[:token] != request["turnToken"]) ->
        error(state, 409, "turn_lost")

      request["action"] == "renew" ->
        updated = put_in(inbox.owner.until, state.now + request["leaseMs"])
        reply(state, key, updated, id)

      request["action"] == "fail" ->
        reply(
          state,
          key,
          fail(inbox, Map.delete(record, :resume_value), request["retryable"]),
          id
        )

      request["checkpointIndex"] != record["checkpointIndex"] ->
        error(state, 409, "turn_lost")

      true ->
        publish(state, key, inbox, record, request)
    end
  end

  defp resume(state, key, inbox, record, request) do
    cond do
      record["status"] != "suspended" or request["waitId"] != record["waitId"] ->
        error(state, 409, "not_suspended")

      Map.has_key?(record, :resume_value) and Map.has_key?(request, "value") ->
        error(state, 409, "resume_pending")

      true ->
        resumed = record |> Map.put("status", "queued") |> Map.delete("waitId")

        resumed =
          if Map.has_key?(request, "value"),
            do: Map.put(resumed, :resume_value, request["value"]),
            else: resumed

        reply(state, key, save(inbox, resumed), record["invocationId"])
    end
  end

  defp steer(state, key, inbox, record, request) do
    token_ok =
      case Map.fetch(request, "turnToken") do
        :error -> true
        {:ok, token} -> record["status"] == "running" and inbox.owner[:token] == token
      end

    if record["status"] in ["queued", "running", "suspended"] and token_ok do
      updated = Map.put(record, "steering", [request["instruction"]])
      reply(state, key, save(inbox, updated), record["invocationId"])
    else
      if record["status"] in ["queued", "running", "suspended"],
        do: error(state, 409, "turn_lost"),
        else: error(state, 409, "invocation_finished")
    end
  end

  defp suspend(state, key, inbox, record, request) do
    owned =
      case Map.fetch(request, "turnToken") do
        :error -> record["status"] == "queued"
        {:ok, token} -> record["status"] == "running" and inbox.owner[:token] == token
      end

    if owned do
      {inbox, record} =
        if Map.has_key?(request, "turnToken") do
          {%{inbox | owner: nil},
           record |> Map.delete(:resume_value) |> Map.put(:continue_attempt, true)}
        else
          {inbox, record}
        end

      updated =
        record
        |> Map.put("status", "suspended")
        |> Map.put("waitId", request["waitId"])

      reply(state, key, save(inbox, updated), record["invocationId"])
    else
      error(state, 409, "turn_lost")
    end
  end

  defp send_intent(state, key, inbox, record, request) do
    owned =
      case Map.fetch(request, "turnToken") do
        :error -> true
        {:ok, token} -> record["status"] == "running" and inbox.owner[:token] == token
      end

    cond do
      not owned ->
        error(state, 409, "turn_lost")

      true ->
        intent = Map.take(request, ["messageId", "targetName", "targetKey", "payload"])

        case append_messages(record, [intent]) do
          {:ok, updated} ->
            case register_messages(state, inbox.origin, record, [intent]) do
              {:ok, registered} ->
                reply(registered, key, save(inbox, updated), record["invocationId"])

              {:error, code} ->
                error(state, 409, code)
            end

          {:error, code} ->
            error(state, 409, code)
        end
    end
  end

  defp publish(state, key, inbox, record, request) do
    object = Map.get(state.objects, key, %{version: 0, receipts: %{}})

    cond do
      not Wire.version?(object.version + 1) ->
        error(state, 409, "version_exhausted")

      request["action"] == "checkpoint" and record["checkpointIndex"] == @max_u32 ->
        error(state, 409, "checkpoint_exhausted")

      true ->
        messages = request["messages"] || []

        with {:ok, with_messages} <- append_messages(record, messages),
             {:ok, registered} <- register_messages(state, inbox.origin, record, messages) do
          updated =
            if request["action"] == "checkpoint" do
              changed =
                with_messages
                |> Map.delete(:resume_value)
                |> Map.put("progress", request["progress"])
                |> Map.update!("checkpointIndex", &(&1 + 1))

              save(inbox, changed)
            else
              finish(inbox, Map.put(with_messages, "result", request["result"]), "succeeded")
            end

          object = Map.merge(object, %{state: request["state"], version: object.version + 1})
          reply(put_in(registered, [:objects, key], object), key, updated, record["invocationId"])
        else
          {:error, code} -> error(state, 409, code)
        end
    end
  end

  defp fail(inbox, record, retryable) do
    if retryable and record["attempt"] < record["maxAttempts"],
      do: save(%{inbox | owner: nil}, Map.put(record, "status", "queued")),
      else: finish(inbox, record, "failed")
  end

  defp finish(inbox, record, status) do
    id = record["invocationId"]
    owner = if record["status"] == "running", do: nil, else: inbox.owner

    save(
      %{inbox | owner: owner, order: Enum.reject(inbox.order, &(&1.id == id))},
      record |> public() |> Map.delete("waitId") |> Map.put("status", status)
    )
  end

  defp append_messages(record, messages) do
    Enum.reduce_while(messages, {:ok, record}, fn intent, {:ok, current} ->
      outbox = Map.get(current, "outbox", [])

      case Enum.find(outbox, fn encoded ->
             case Wire.decode(encoded) do
               {:ok, %{"messageId" => message_id}} -> message_id == intent["messageId"]
               _ -> false
             end
           end) do
        nil ->
          {:cont, {:ok, Map.put(current, "outbox", outbox ++ [Wire.encode(intent)])}}

        encoded ->
          case Wire.decode(encoded) do
            {:ok, ^intent} -> {:cont, {:ok, current}}
            _ -> {:halt, {:error, "message_conflict"}}
          end
      end
    end)
  end

  defp register_messages(state, origin, record, messages) do
    Enum.reduce_while(messages, {:ok, state}, fn intent, {:ok, current} ->
      actor_intent = %{
        "messageId" => intent["messageId"],
        "sourceName" => record["name"],
        "sourceKey" => record["key"],
        "targetName" => intent["targetName"],
        "targetKey" => intent["targetKey"],
        "payload" => intent["payload"],
        "origin" => origin,
        "delivered" => false
      }

      case current.actor_messages[actor_intent["messageId"]] do
        nil ->
          {:cont, {:ok, put_in(current.actor_messages[actor_intent["messageId"]], actor_intent)}}

        existing ->
          if existing["targetName"] == actor_intent["targetName"] and
               existing["targetKey"] == actor_intent["targetKey"] and
               existing["payload"] == actor_intent["payload"] do
            {:cont, {:ok, current}}
          else
            {:halt, {:error, "message_conflict"}}
          end
      end
    end)
  end

  defp dispatch_message(state, id, intent) do
    key = Jason.encode!([intent["origin"], intent["targetName"], intent["targetKey"]])

    inbox =
      Map.get(state.actor_inboxes, key, %{
        origin: intent["origin"],
        name: intent["targetName"],
        last: 0,
        order: [],
        records: %{},
        owner: nil
      })

    existing = inbox.records[id]

    cond do
      is_map(existing) and existing["method"] == "message" and
          existing["input"] == intent["payload"] ->
        put_in(state.actor_messages[id]["delivered"], true)

      is_nil(existing) and inbox.last < @max_u32 ->
        sequence = inbox.last + 1

        record = %{
          "name" => intent["targetName"],
          "key" => intent["targetKey"],
          "invocationId" => id,
          "method" => "message",
          "input" => intent["payload"],
          "maxAttempts" => 3,
          "status" => "queued",
          "sequence" => sequence,
          "attempt" => 0,
          "checkpointIndex" => 0
        }

        updated =
          save(
            %{inbox | last: sequence, order: inbox.order ++ [%{id: id, at: state.now}]},
            record
          )

        state
        |> put_in([:actor_inboxes, key], updated)
        |> put_in([:actor_messages, id, "delivered"], true)

      true ->
        state
    end
  end

  defp save(inbox, record), do: put_in(inbox, [:records, record["invocationId"]], record)

  defp reply(state, key, inbox, id),
    do: {:ok, inbox.records[id], put_in(state, [:actor_inboxes, key], inbox)}

  defp error(state, status, code),
    do: {:error, {status, @kind, %{"code" => code, "message" => code}}, state}
end
