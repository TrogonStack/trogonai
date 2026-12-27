defmodule DurableNats.Object.Local do
  @moduledoc false
  alias DurableNats.Object.{Inbox, Wire}

  def dispatch(state, kind, data) do
    identity = [Map.get(data, :object_origin, "local"), data["name"], data["key"]]
    id = data["commandId"]

    if Enum.all?(identity, &Wire.identifier?/1) and (is_nil(id) or Wire.identifier?(id)) do
      key = Jason.encode!(identity)
      object = Map.get(state.objects, key, %{version: 0, receipts: %{}})
      receipt = object.receipts[id]

      cond do
        kind == "object.turn" and data["action"] in ["release", "withdraw"] ->
          turn(state, key, data)

        Inbox.incompatible?(state, key, false) or
            (kind in ["object.commit", "object.turn.commit"] and Inbox.protected?(data["state"])) ->
          code = "state_protection_conflict"
          {:error, {409, kind, %{"code" => code, "message" => code}}, state}

        kind == "object.get" ->
          reply = %{"version" => object.version}
          reply = if object.version == 0, do: reply, else: Map.put(reply, "state", object.state)
          {:ok, put_receipt(reply, receipt), state}

        kind == "object.turn" ->
          turn(state, key, data)

        true ->
          commit(state, key, object, kind, data, receipt)
      end
    else
      {:error, {400, kind, "invalid object identity"}, state}
    end
  end

  @ticket_ttl 5_000

  # Only Local.advance/2 moves the clock. Prune expired entries there so they
  # no longer count towards the payload limit, even for idle keys.
  def expire(state) do
    leases = Map.reject(state.object_turns, fn {_, turn} -> turn.until <= state.now end)

    queues =
      for {key, queue} <- state.object_waiters,
          live = Enum.reject(queue, &(&1.until <= state.now)),
          live != [],
          into: %{},
          do: {key, live}

    Inbox.expire(%{state | object_turns: leases, object_waiters: queues})
  end

  defp turn(state, key, data) do
    lease = data["leaseMs"]
    token = data["turnToken"]
    waiter = data["waiterId"]
    valid_lease = is_integer(lease) and lease in 1_000..300_000
    valid_waiter = Wire.identifier?(waiter) and length(String.to_charlist(waiter)) <= 128
    active = state.object_turns[key]
    queue = Map.get(state.object_waiters, key, [])

    case data["action"] do
      "acquire" when valid_lease and is_nil(token) and is_nil(waiter) ->
        if active || queue != [] || Inbox.blocks?(state, key),
          do: denied(state),
          else: grant_new(state, key, nil, lease)

      action
      when action in ["enqueue", "poll"] and valid_lease and is_nil(token) and valid_waiter ->
        if active && active.waiter == waiter,
          do: grant(state, key, active, lease),
          else: reserve(state, key, queue, action, waiter, lease)

      "withdraw" when valid_waiter and is_nil(token) and is_nil(lease) ->
        remaining = Enum.reject(queue, &(&1.id == waiter))
        {:ok, %{"granted" => remaining != queue}, put_queue(state, key, remaining)}

      action when action in ["renew", "release"] and is_nil(waiter) ->
        cond do
          not Wire.identifier?(token) or
            (action == "renew" and not valid_lease) or (action == "release" and lease != nil) ->
            invalid_turn(state)

          active == nil or active.token != token ->
            denied(state)

          action == "renew" ->
            grant(state, key, active, lease)

          true ->
            {:ok, %{"granted" => true}, release(state, key)}
        end

      _ ->
        invalid_turn(state)
    end
  end

  defp reserve(state, key, queue, action, waiter, lease) do
    {ahead, rest} = Enum.split_while(queue, &(&1.id != waiter))

    sequence =
      case rest do
        [] -> Inbox.last_sequence(state, key)
        [entry | _] -> Map.get(entry, :sequence, 0)
      end

    cond do
      rest == [] and action == "poll" ->
        denied(state)

      ahead == [] and is_nil(state.object_turns[key]) and not Inbox.blocks?(state, key, sequence) ->
        state = put_queue(state, key, Enum.drop(rest, 1))
        grant_new(state, key, waiter, lease)

      true ->
        ticket = %{id: waiter, until: state.now + @ticket_ttl, sequence: sequence}

        updated =
          case rest do
            [] ->
              queue ++ [ticket]

            [old | tail] when old.until - state.now <= div(@ticket_ttl, 2) ->
              ahead ++ [ticket | tail]

            _ ->
              queue
          end

        reply = %{"granted" => false, "position" => length(ahead) + 1}
        {:ok, reply, put_queue(state, key, updated)}
    end
  end

  defp put_queue(state, key, []),
    do: %{state | object_waiters: Map.delete(state.object_waiters, key)}

  defp put_queue(state, key, queue), do: put_in(state, [:object_waiters, key], queue)

  defp grant_new(state, key, waiter, lease) do
    token = Integer.to_string(System.unique_integer([:positive, :monotonic]))
    grant(state, key, %{token: token, waiter: waiter}, lease)
  end

  defp grant(state, key, owner, lease) do
    updated = put_in(state, [:object_turns, key], Map.put(owner, :until, state.now + lease))
    {:ok, %{"granted" => true, "turnToken" => owner.token}, updated}
  end

  defp release(state, key), do: %{state | object_turns: Map.delete(state.object_turns, key)}
  defp invalid_turn(state), do: {:error, {400, "object.turn", "invalid object turn"}, state}
  defp denied(state), do: {:ok, %{"granted" => false}, state}

  defp commit(state, key, object, kind, data, receipt) do
    cond do
      not valid_commit?(data) or
        (kind == "object.turn.commit" and not Wire.identifier?(data["turnToken"])) or
          (kind == "object.commit" and data["turnToken"] != nil) ->
        {:error, {400, kind, "invalid object commit"}, state}

      receipt != nil and receipt["fingerprint"] != data["fingerprint"] ->
        {:error, {409, kind, %{"code" => "command_conflict"}}, state}

      receipt != nil ->
        {:ok, outcome(receipt["version"], true, true, receipt), state}

      kind == "object.turn.commit" and state.object_turns[key][:token] != data["turnToken"] ->
        {:error, {409, kind, %{"code" => "turn_lost"}}, state}

      kind == "object.commit" and
          (state.object_turns[key] != nil or state.object_waiters[key] != nil or
             Inbox.blocks?(state, key)) ->
        {:error, {409, kind, %{"code" => "turn_busy"}}, state}

      data["expectedVersion"] != object.version ->
        {:ok, outcome(object.version, false, false, nil), state}

      not Wire.version?(object.version + 1) ->
        {:error, {409, kind, %{"code" => "version_exhausted"}}, state}

      true ->
        version = object.version + 1

        {receipts, retained} =
          if id = data["commandId"] do
            retained = Map.take(data, ["fingerprint", "result"]) |> Map.put("version", version)
            {Map.put(object.receipts, id, retained), retained}
          else
            {object.receipts, nil}
          end

        updated = %{state: data["state"], version: version, receipts: receipts}

        {:ok, outcome(version, true, false, retained),
         put_in(release(state, key), [:objects, key], updated)}
    end
  end

  defp valid_commit?(data) do
    command? =
      case data["commandId"] do
        nil ->
          is_nil(data["fingerprint"]) and is_nil(data["result"])

        _ ->
          Wire.fingerprint?(data["fingerprint"]) and
            (is_nil(data["result"]) or Wire.value?(data["result"]))
      end

    command? and Wire.version?(data["expectedVersion"]) and Wire.value?(data["state"])
  end

  defp outcome(version, committed, duplicate, receipt) do
    put_receipt(
      %{"version" => version, "committed" => committed, "duplicate" => duplicate},
      receipt
    )
  end

  defp put_receipt(data, nil), do: data
  defp put_receipt(data, receipt), do: Map.put(data, "receipt", receipt)
end
