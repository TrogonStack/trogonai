defmodule DurableNats.Object.Turn do
  @moduledoc false

  alias DurableNats.Object.Wire

  def run(identity, opts, request, prepare) do
    lease = opts[:lease_ms]
    wait = opts[:wait_timeout_ms]

    unless is_integer(lease) and lease in 1_000..300_000,
      do: raise(ArgumentError, "lease_ms must be an integer between 1000 and 300000")

    unless is_integer(wait) and wait >= 0,
      do: raise(ArgumentError, "wait_timeout_ms must be a non-negative integer")

    caller = self()
    deadline = now() + wait
    waiter_id = :crypto.strong_rand_bytes(16) |> Base.encode16(case: :lower)
    ticket = Map.put(identity, "waiterId", waiter_id)

    # Monitor the caller throughout admission and execution. A hard kill must
    # withdraw the ticket or release the lease even while the handler blocks.
    {pid, monitor} =
      spawn_monitor(fn ->
        Process.flag(:trap_exit, true)
        turn = %{request: request, watch: Process.monitor(caller), lease: lease}
        enqueue = Map.merge(ticket, %{"action" => "enqueue", "leaseMs" => lease})

        reply =
          case capture(fn -> acquire(turn, enqueue, deadline) end) do
            {:ok, token, started} ->
              owner = Map.put(identity, "turnToken", token)
              execute(Map.put(turn, :owner, owner), caller, started, prepare)

            failure ->
              capture(fn -> request.("object.turn", Map.put(ticket, "action", "withdraw")) end)
              failure
          end

        send(caller, {self(), reply})
      end)

    receive do
      {^pid, reply} ->
        Process.demonitor(monitor, [:flush])

        case reply do
          {:raised, kind, reason, stacktrace} -> :erlang.raise(kind, reason, stacktrace)
          result -> result
        end

      {:DOWN, ^monitor, :process, ^pid, reason} ->
        {:error, {:turn_stopped, reason}}
    end
  end

  defp acquire(turn, %{"action" => action} = data, deadline) do
    started = now()

    case turn.request.("object.turn", data) do
      {:ok, %{"granted" => true, "turnToken" => token} = reply}
      when not is_map_key(reply, "position") ->
        if Wire.identifier?(token),
          do: {:ok, token, started},
          else: {:error, :invalid_object_reply}

      {:ok, %{"granted" => false, "position" => position} = reply}
      when not is_map_key(reply, "turnToken") and position in 1..4_294_967_295 ->
        wait_for_turn(turn, data, deadline, min(now() + 50, deadline))

      {:ok, %{"granted" => false} = reply}
      when not is_map_key(reply, "turnToken") and not is_map_key(reply, "position") and
             action == "poll" ->
        {:error, :turn_lost}

      {:ok, _} ->
        {:error, :invalid_object_reply}

      {:error, _} = error ->
        error
    end
  end

  defp wait_for_turn(%{watch: watch} = turn, data, deadline, next_poll) do
    receive do
      {:DOWN, ^watch, :process, _, _} ->
        {:error, :turn_lost}

      # Connect uses a linked task per request. Drain its exit message on
      # each poll so long waits keep a bounded mailbox.
      {:EXIT, _, _} ->
        wait_for_turn(turn, data, deadline, next_poll)
    after
      max(0, next_poll - now()) ->
        if now() < deadline,
          do: acquire(turn, %{data | "action" => "poll"}, deadline),
          else: {:error, :turn_busy}
    end
  end

  defp execute(turn, caller, started, prepare) do
    result =
      capture(fn ->
        with true <- Process.alive?(caller) and now() < started + turn.lease,
             {:commit, data, value} <- evaluate(turn, started, prepare),
             true <- Process.alive?(caller) do
          commit(turn, data, value)
        else
          false -> {:error, :turn_lost}
          reply -> reply
        end
      end)

    case result do
      {:committed, reply} ->
        reply

      reply ->
        capture(fn -> turn.request.("object.turn", Map.put(turn.owner, "action", "release")) end)
        reply
    end
  end

  defp evaluate(turn, started, prepare) do
    task = Task.async(fn -> capture(prepare) end)

    try do
      await(turn, started, task)
    after
      if Process.alive?(task.pid), do: Task.shutdown(task, :brutal_kill)
    end
  end

  defp await(%{watch: watch} = turn, started, %Task{ref: ref} = task) do
    receive do
      {^ref, result} ->
        Process.demonitor(ref, [:flush])
        result

      {:DOWN, ^watch, :process, _, _} ->
        {:error, :turn_lost}

      {:DOWN, ^ref, :process, _, reason} ->
        {:error, {:handler_stopped, reason}}

      {:EXIT, _, _} ->
        await(turn, started, task)
    after
      max(0, started + div(turn.lease, 3) - now()) ->
        renew(turn, task)
    end
  end

  defp renew(turn, task) do
    %{"turnToken" => token} = turn.owner
    data = Map.merge(turn.owner, %{"action" => "renew", "leaseMs" => turn.lease})
    started = now()

    case turn.request.("object.turn", data) do
      {:ok, %{"granted" => true, "turnToken" => ^token}} ->
        if now() < started + turn.lease,
          do: await(turn, started, task),
          else: {:error, :turn_lost}

      {:ok, %{"granted" => false} = reply} when not is_map_key(reply, "turnToken") ->
        {:error, :turn_lost}

      {:ok, _} ->
        {:error, :invalid_object_reply}

      {:error, _} = error ->
        error
    end
  end

  defp commit(turn, data, value) do
    with {:ok, outcome} <- turn.request.("object.turn.commit", Map.merge(data, turn.owner)) do
      case Wire.outcome(outcome, data["expectedVersion"], data["fingerprint"], value) do
        :stale -> {:error, :turn_lost}
        {:ok, _} = reply -> if outcome["duplicate"], do: reply, else: {:committed, reply}
        reply -> reply
      end
    end
  end

  defp capture(fun) do
    fun.()
  catch
    kind, reason -> {:raised, kind, reason, __STACKTRACE__}
  end

  defp now, do: System.monotonic_time(:millisecond)
end
