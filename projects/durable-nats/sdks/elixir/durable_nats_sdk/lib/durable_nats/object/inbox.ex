defmodule DurableNats.Object.Inbox do
  @moduledoc false

  alias DurableNats.Object.Inbox.Steering
  alias DurableNats.Object.Wire
  alias DurableNats.Protection.Envelope

  @kind "object.invoke"
  @max_u32 4_294_967_295
  @required_fields %{
    "submit" => ~w(key invocationId method input maxAttempts),
    "get" => ~w(key invocationId),
    "cancel" => ~w(key invocationId),
    "suspend" => ~w(key invocationId waitId),
    "resume" => ~w(key invocationId),
    "steer" => ~w(key invocationId instruction),
    "inspect" => ~w(key),
    "waitchild" => ~w(key invocationId targetName targetKey childInvocationId turnToken),
    "enqueueinstruction" => ~w(key invocationId instructionId instruction),
    "readsteering" => ~w(key invocationId turnToken),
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
    "enqueueinstruction" => ~w(turnToken),
    "inspect" => ~w(afterSequence limit),
    "send" => ~w(turnToken),
    "checkpoint" => ~w(messages ackSteeringThrough),
    "complete" => ~w(messages ackSteeringThrough)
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

      code = recipient_conflict(state, origin, request) ->
        error(state, 409, code)

      true ->
        key = Jason.encode!([origin, request["name"], request["key"]])

        inbox =
          Map.get(state.actor_inboxes, key, %{
            origin: origin,
            name: request["name"],
            last: 0,
            order: [],
            records: %{},
            sequences: %{},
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
    |> Enum.sort_by(fn {_, intent} -> {intent["origin"], intent["messageId"]} end)
    |> Enum.reduce(state, fn {key, intent}, current -> dispatch_message(current, key, intent) end)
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
              "childInvocationId",
              "instructionId",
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

  defp valid_field?(field, value)
       when field in ~w(checkpointIndex ackSteeringThrough afterSequence),
       do: value in 0..@max_u32

  defp valid_field?("limit", value), do: value in 1..100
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

  def protected?(%{"headers" => headers}) when is_map(headers),
    do: Map.has_key?(headers, Envelope.alias_header())

  def protected?(_), do: false

  # The queue head reserves the state format before the first checkpoint.
  # Local.advance/2 removes expired ordinary turns and waiter tickets.
  def incompatible?(state, key, sealed) do
    stored = state.objects[key][:state]
    pending = head(state.actor_inboxes[key])["input"]

    (stored != nil and protected?(stored) != sealed) or
      (pending != nil and protected?(pending) != sealed) or
      (sealed and (state.object_turns[key] != nil or state.object_waiters[key] != nil))
  end

  defp recipient_conflict(state, origin, %{"action" => "send"} = message),
    do: recipient_conflict(state, origin, [message], %{})

  defp recipient_conflict(state, origin, %{"messages" => messages}),
    do: recipient_conflict(state, origin, messages, %{})

  defp recipient_conflict(_, _, _), do: nil
  defp recipient_conflict(_, _, [], _), do: nil

  defp recipient_conflict(state, origin, [message | rest], modes) do
    key = Jason.encode!([origin, message["targetName"], message["targetKey"]])
    payload = message["payload"]
    sealed = protected?(payload)
    existing = state.actor_inboxes[key][:records][message["messageId"]]

    cond do
      existing &&
          (existing["method"] != "message" or not same_payload?(existing["input"], payload)) ->
        "recipient_conflict"

      existing ->
        recipient_conflict(state, origin, rest, modes)

      incompatible?(state, key, sealed) or Map.get(modes, key, sealed) != sealed ->
        "state_protection_conflict"

      true ->
        recipient_conflict(state, origin, rest, Map.put(modes, key, sealed))
    end
  end

  defp same_payload?(left, right) do
    left["data"] == right["data"] and
      Map.get(left, "headers", %{}) == Map.get(right, "headers", %{})
  end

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
          record = Map.update(head(inbox), :expirations, 1, &(&1 + 1))
          {key, fail(inbox, record, true)}

        entry ->
          entry
      end)

    # Expire all child leases before projecting their terminal states onto waiting heads.
    refreshed =
      Map.new(inboxes, fn {key, inbox} ->
        parent = head(inbox)
        child = parent["child"]

        if child && terminal?(lookup(inboxes, inbox.origin, child)) do
          queued = parent |> Map.delete("child") |> Map.put("status", "queued")
          {key, save(inbox, queued)}
        else
          {key, inbox}
        end
      end)

    %{state | actor_inboxes: refreshed}
  end

  defp head(%{order: [%{id: id} | _], records: records}), do: records[id]
  defp head(_), do: nil

  defp public(record),
    do:
      Map.drop(record, [:continue_attempt, :resume_value, :expirations, :pending, :accepted, :ack])

  defp terminal?(record), do: record["status"] in ["failed", "succeeded", "cancelled"]
  defp inbox_key(origin, child), do: Jason.encode!([origin, child["name"], child["key"]])

  defp lookup(inboxes, origin, child),
    do: inboxes[inbox_key(origin, child)][:records][child["invocationId"]]

  # A queued follower also depends on the head of its key.
  defp cycle?(_, _, nil, _), do: false

  defp cycle?(inboxes, origin, child, seen) do
    key = inbox_key(origin, child)

    MapSet.member?(seen, key) or
      cycle?(inboxes, origin, head(inboxes[key])["child"], MapSet.put(seen, key))
  end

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
        owner = %{token: token, until: state.now + request["leaseMs"], read_through: 0}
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

      incompatible?(state, key, protected?(intent["input"])) ->
        error(state, 409, "state_protection_conflict")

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

  defp apply_request(state, _, inbox, _, %{"action" => "inspect"} = request) do
    after_sequence = Map.get(request, "afterSequence", 0)
    last = min(inbox.last, after_sequence + Map.get(request, "limit", 50))

    entries =
      for n <- (after_sequence + 1)..last//1 do
        record = inbox.records[inbox.sequences[n]]

        record
        |> Map.take(
          ~w(invocationId method status attempt sequence maxAttempts checkpointIndex waitId child)
        )
        |> Map.put("leaseExpirations", Map.get(record, :expirations, 0))
        |> Map.put("pendingInstructions", length(Steering.pending(record)))
      end

    page = %{
      "name" => request["name"],
      "key" => request["key"],
      "status" => "inspected",
      "entries" => entries
    }

    page = if last < inbox.last, do: Map.put(page, "nextSequence", last), else: page
    {:ok, page, state}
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

      Map.has_key?(request, "turnToken") and
          (record["status"] != "running" or inbox.owner[:token] != request["turnToken"]) ->
        error(state, 409, "turn_lost")

      request["action"] == "waitchild" ->
        wait_child(state, key, inbox, record, request)

      request["action"] == "enqueueinstruction" ->
        case Steering.enqueue(record, request["instructionId"], request["instruction"]) do
          {:ok, updated} -> reply(state, key, save(inbox, updated), id)
          {:error, code} -> error(state, 409, code)
        end

      request["action"] == "readsteering" ->
        {inbox, response} = Steering.read(inbox, record)
        {:ok, response, put_in(state, [:actor_inboxes, key], inbox)}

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

      protected?(request["state"]) != protected?(record["input"]) or
          incompatible?(state, key, protected?(request["state"])) ->
        error(state, 409, "state_protection_conflict")

      true ->
        case Steering.prepare(inbox, record, request) do
          {:ok, updated} -> publish(state, key, inbox, updated, request)
          {:error, code} -> error(state, 409, code)
          :requeue -> release(state, key, inbox, record, "queued")
        end
    end
  end

  defp wait_child(state, key, inbox, record, request) do
    child = %{
      "name" => request["targetName"],
      "key" => request["targetKey"],
      "invocationId" => request["childInvocationId"]
    }

    target = lookup(state.actor_inboxes, inbox.origin, child)
    record = Map.delete(record, :resume_value)

    cond do
      is_nil(target) ->
        error(state, 404, "invocation_not_found")

      terminal?(target) ->
        release(state, key, inbox, record, "queued")

      cycle?(state.actor_inboxes, inbox.origin, child, MapSet.new([key])) ->
        error(state, 409, "child_cycle")

      true ->
        release(state, key, inbox, Map.put(record, "child", child), "suspended")
    end
  end

  defp release(state, key, inbox, record, status) do
    updated = record |> Map.put(:continue_attempt, true) |> Map.put("status", status)
    reply(state, key, save(%{inbox | owner: nil}, updated), record["invocationId"])
  end

  defp resume(state, key, inbox, record, request) do
    cond do
      record["status"] != "suspended" or is_nil(request["waitId"]) or
          request["waitId"] != record["waitId"] ->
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
      record
      |> Map.drop([:resume_value, :continue_attempt, "child", "waitId"])
      |> Map.put("status", status)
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

      message_key = Jason.encode!([origin, actor_intent["messageId"]])

      case current.actor_messages[message_key] do
        nil ->
          {:cont, {:ok, put_in(current.actor_messages[message_key], actor_intent)}}

        existing ->
          if existing["sourceName"] == actor_intent["sourceName"] and
               existing["sourceKey"] == actor_intent["sourceKey"] and
               existing["targetName"] == actor_intent["targetName"] and
               existing["targetKey"] == actor_intent["targetKey"] and
               same_payload?(existing["payload"], actor_intent["payload"]) do
            {:cont, {:ok, current}}
          else
            {:halt, {:error, "message_conflict"}}
          end
      end
    end)
  end

  defp dispatch_message(state, message_key, intent) do
    id = intent["messageId"]
    key = Jason.encode!([intent["origin"], intent["targetName"], intent["targetKey"]])

    inbox =
      Map.get(state.actor_inboxes, key, %{
        origin: intent["origin"],
        name: intent["targetName"],
        last: 0,
        order: [],
        records: %{},
        sequences: %{},
        owner: nil
      })

    existing = inbox.records[id]

    cond do
      is_map(existing) and existing["method"] == "message" and
          same_payload?(existing["input"], intent["payload"]) ->
        put_in(state.actor_messages[message_key]["delivered"], true)

      is_nil(existing) and inbox.last < @max_u32 and
          not incompatible?(state, key, protected?(intent["payload"])) ->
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
        |> put_in([:actor_messages, message_key, "delivered"], true)

      true ->
        state
    end
  end

  defp save(inbox, record) do
    inbox
    |> put_in([:records, record["invocationId"]], record)
    |> put_in([:sequences, record["sequence"]], record["invocationId"])
  end

  defp reply(state, key, inbox, id),
    do: {:ok, inbox.records[id], put_in(state, [:actor_inboxes, key], inbox)}

  defp error(state, status, code),
    do: {:error, {status, @kind, %{"code" => code, "message" => code}}, state}
end
