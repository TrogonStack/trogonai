# Interoperability harness for the Elixir SDK.
#
# mix run elixir_harness.exs -- worker --nats URL --http URL --group GROUP
# mix run elixir_harness.exs -- client --nats URL --http URL --group GROUP \
#   --worker-sdk SDK --scenario SCENARIO --id ID [--codec native|standard]
# mix run elixir_harness.exs -- replay --nats URL --http URL --root-id ID
# mix run elixir_harness.exs -- signal --nats URL --http URL --group GROUP --steps JSON
# mix run elixir_harness.exs -- object|turn|actor --nats URL --http URL --group GROUP --steps JSON [--request-transport nats|connect]

defmodule InteropElixirHarness do
  alias DurableNats.{ActorClient, ActorWorker, Client, Codec, Handle, Object, Replay, Signals}

  def emit(payload), do: IO.puts(Jason.encode!(payload))

  def functions do
    gate = fn _ctx, _args ->
      Process.sleep(120_000)
      "late"
    end

    wait = fn ctx, _args ->
      {:ok, _} = DurableNats.Context.run(ctx, "gate", [])
      "awake"
    end

    slow = fn _ctx, _args ->
      Process.sleep(120_000)
      "late"
    end

    fail = fn _ctx, _args ->
      raise "interop-boom"
    end

    echo = fn _ctx, args ->
      List.first(args)
    end

    %{
      "echo" => echo,
      "fail" => fail,
      "gate" => gate,
      "slow" => slow,
      "wait" => wait
    }
  end

  def worker(opts) do
    {:ok, client} = Client.connect(opts[:nats], opts[:http], group: opts[:group])
    {:ok, _worker} = DurableNats.Worker.start_link(client, functions(), group: opts[:group])
    emit(%{event: "ready", sdk: "elixir", group: opts[:group]})
    Process.sleep(:infinity)
  end

  defp standard_value(value) do
    %{"data" => Base.encode64(Jason.encode!(value))}
  end

  defp param_for("python", fn_name, value), do: Codec.encode(%{"func" => fn_name, "args" => [value], "kwargs" => %{}})
  defp param_for("rust", _fn_name, value), do: %{"data" => Base.encode64(Jason.encode!([standard_value(value)]))}
  defp param_for(_worker, _fn_name, value), do: Codec.encode([value])

  defp child_id(root_id, "typescript"), do: "#{root_id}.0"
  defp child_id(root_id, _worker), do: "#{root_id}/0"

  defp start_workflow(client, "elixir", fn_name, value, _codec_mode) do
    Client.start_workflow(client, client_id(client), fn_name, param: Codec.encode([value]))
  end

  defp start_workflow(client, worker, fn_name, value, codec_mode) do
    param =
      case {worker, codec_mode} do
        {"rust", "native"} -> Codec.encode([value])
        _ -> param_for(worker, fn_name, value)
      end

    tags = %{
      "workflow:fn" => fn_name,
      "workflow:target" => Client.worker_address(client.group)
    }

    Client.create_promise(client, client_id(client), param: param, tags: tags)
  end

  defp client_id(%Client{}), do: Process.get(:interop_root_id)

  defp wait_for_child(client, child_id, timeout_ms) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_for_child(client, child_id, deadline)
  end

  defp do_wait_for_child(client, child_id, deadline) do
    case Client.get_promise(client, child_id) do
      {:ok, _promise} ->
        true

      _ ->
        if System.monotonic_time(:millisecond) < deadline do
          Process.sleep(100)
          do_wait_for_child(client, child_id, deadline)
        else
          false
        end
    end
  end

  defp decode_value(_codec_mode, value), do: Codec.decode(value)

  defp decode_standard(value) do
    case value do
      %{"data" => data} when is_binary(data) and data != "" ->
        data |> Base.decode64!() |> Jason.decode!()

      %{data: data} when is_binary(data) and data != "" ->
        data |> Base.decode64!() |> Jason.decode!()

      _ ->
        nil
    end
  end

  def client(opts) do
    started = System.monotonic_time(:millisecond)
    {:ok, client} = Client.connect(opts[:nats], opts[:http], group: opts[:group])
    Process.put(:interop_root_id, opts[:id])
    codec_mode = opts[:codec] || "native"

    fn_name =
      case opts[:scenario] do
        "resolve" -> "echo"
        "reject" -> "fail"
        "unknown" -> "slow"
        "external" -> "wait"
      end

    value = "interop-value"

    result =
      %{client: "elixir", worker: opts[:worker_sdk], scenario: opts[:scenario],
        transport: %{request: "connect", delivery: "nats"}, codec: codec_mode,
        rootId: opts[:id]}

    result =
      try do
        {:ok, promise} = start_workflow(client, opts[:worker_sdk], fn_name, value, codec_mode)

        if opts[:scenario] == "external" do
          child = child_id(opts[:id], opts[:worker_sdk])

          if wait_for_child(client, child, 15_000) do
            Process.sleep(250)
            Client.resolve_promise(client, child, Codec.encode(%{"approved" => true}))
          else
            throw({:child_missing, child})
          end
        end

        timeout = if opts[:scenario] == "unknown", do: 2_000, else: 20_000
        handle = Handle.new(promise.id, client)
        outcome = Handle.result(handle, timeout)

        case outcome do
          {:error, :timeout} ->
            {:ok, current} = Client.get_promise(client, opts[:id])
            Map.merge(result, %{outcome: "unknown", observedState: current.state})

          {:ok, %{state: "resolved", value: settled_value}} ->
            decoded =
              if opts[:worker_sdk] == "rust" and codec_mode == "standard" do
                decode_standard(settled_value)
              else
                decode_value(codec_mode, settled_value)
              end

            Map.merge(result, %{outcome: "resolved", value: decoded})

          {:ok, %{state: state, value: settled_value}} ->
            Map.merge(result, %{outcome: "rejected", observedState: state,
                                error: inspect(settled_value)})

          {:error, reason} ->
            Map.merge(result, %{outcome: "error", error: inspect(reason)})
        end
      rescue
        exception -> Map.merge(result, %{outcome: "error", error: Exception.message(exception)})
      catch
        {:child_missing, child} -> Map.merge(result, %{outcome: "error", error: "wait child #{child} did not appear"})
      end

    result =
      Map.put(result, :durationMs, System.monotonic_time(:millisecond) - started)

    Client.stop(client)
    emit(result)
  end

  def replay(opts) do
    {:ok, client} = Client.connect(opts[:nats], opts[:http], group: opts[:group] || "replay")

    result =
      case Replay.replay(client, functions(), opts[:root_id]) do
        {:ok, report} ->
          type =
            case report.outcome do
              {:completed, _, _} -> "completed"
              {:failed, _, _} -> "failed"
              {:diverged, _} -> "diverged"
              {:new_effect, _} -> "new_effect"
              {:frontier, _} -> "frontier"
              other -> inspect(other)
            end

          %{reader: "elixir", rootId: opts[:root_id], outcome: type,
            detail: inspect(report.outcome), calls: length(report.calls)}

        {:error, reason} ->
          %{reader: "elixir", rootId: opts[:root_id], outcome: "error", detail: inspect(reason)}
      end

    Client.stop(client)
    emit(result)
  end

  defp json_safe(value), do: value |> Jason.encode!() |> Jason.decode!()

  defp signal_value(payload, headers, codec_mode) do
    data =
      case codec_mode do
        "standard" ->
          Base.encode64(Jason.encode!(payload))

        _ ->
          %{data: encoded} = Codec.encode(payload)
          encoded
      end

    value = %{"data" => data}
    if map_size(headers) > 0, do: Map.put(value, "headers", headers), else: value
  end

  defp signal_error(op, {:error, {status, _kind, data}}) when is_integer(status) do
    code = if is_map(data), do: data["code"] || data[:code], else: nil
    %{op: op, ok: false, status: status, code: code, error: inspect(data)}
  end

  defp signal_error(op, {:error, reason}) do
    %{op: op, ok: false, error: inspect(reason)}
  end

  defp put_step_opt(opts, step, key, name) do
    case Map.fetch(step, key) do
      {:ok, value} -> Keyword.put(opts, name, value)
      :error -> opts
    end
  end

  defp signal_step(client, step) do
    op = step["op"]

    case op do
      "send" ->
        headers = step["headers"] || %{}
        value = signal_value(step["payload"] || %{}, headers, step["codec"] || "native")

        opts =
          [
            inbox: step["inbox"],
            signal: step["signal"],
            message_id: step["messageId"],
            payload: value
          ]
          |> put_step_opt(step, "generation", :generation)

        case Signals.send(client, opts) do
          {:ok, sent} ->
            %{
              op: op,
              ok: true,
              receipt: json_safe(sent.receipt),
              duplicate: sent.duplicate,
              activeGeneration: sent.activeGeneration
            }

          error ->
            signal_error(op, error)
        end

      "receive" ->
        opts =
          [inbox: step["inbox"], signal: step["signal"]]
          |> put_step_opt(step, "generation", :generation)
          |> put_step_opt(step, "cursor", :cursor)
          |> put_step_opt(step, "taskId", :task_id)

        case Signals.receive(client, opts) do
          {:ok, received} ->
            message =
              case received.message do
                nil ->
                  nil

                %{receipt: receipt, payload: wire} ->
                  %{
                    receipt: json_safe(receipt),
                    payload: Codec.decode(wire),
                    wirePayload: json_safe(wire)
                  }
              end

            %{
              op: op,
              ok: true,
              message: message,
              replay: received.replay,
              activeGeneration: received.activeGeneration,
              compacted: received.compacted
            }

          error ->
            signal_error(op, error)
        end

      "bind" ->
        opts = [inbox: step["inbox"], generation: step["generation"], task_id: step["taskId"]]

        case Signals.bind(client, opts) do
          {:ok, bound} ->
            %{
              op: op,
              ok: true,
              inbox: bound.inbox,
              activeGeneration: bound.activeGeneration,
              taskId: bound.taskId
            }

          error ->
            signal_error(op, error)
        end

      "receipt" ->
        opts = [inbox: step["inbox"], signal: step["signal"], message_id: step["messageId"]]

        case Signals.receipt(client, opts) do
          {:ok, found} ->
            %{
              op: op,
              ok: true,
              receipt: json_safe(found.receipt),
              activeGeneration: found.activeGeneration
            }

          error ->
            signal_error(op, error)
        end

      "close" ->
        case Signals.close(client, step["inbox"]) do
          {:ok, closed} ->
            %{op: op, ok: true, inbox: closed.inbox, state: closed.state}

          error ->
            signal_error(op, error)
        end

      other ->
        %{op: op, ok: false, error: "unknown op: #{other}"}
    end
  end

  def signal(opts) do
    {:ok, client} = Client.connect(opts[:nats], opts[:http], group: opts[:group])
    steps = Jason.decode!(opts[:steps])
    results = Enum.map(steps, &signal_step(client, &1))
    Client.stop(client)
    emit(%{sdk: "elixir", steps: results})
  end

  defp account(delay) do
    Object.new(
      name: "account",
      initial_state: %{"balance" => 0, "memo" => ""},
      handlers: %{
        "deposit" => fn %{state: state}, %{"amount" => amount, "memo" => memo} ->
          if delay != nil do
            emit(%{entered: true})
            Process.sleep(delay)
          end

          updated = %{"balance" => state["balance"] + amount, "memo" => memo}
          {updated, updated}
        end
      },
      views: %{"balance" => fn %{state: state} -> state end}
    )
  end

  def object(opts, mode) do
    transport =
      case opts[:request_transport] || "connect" do
        "connect" -> :connect
        "nats" -> :nats
      end

    {:ok, client} = Client.connect(opts[:nats], opts[:http], group: opts[:group])

    try do
      steps =
        Enum.map(Jason.decode!(opts[:steps]), fn step ->
          delay = if mode == "turn", do: step["delayMs"]
          handle = Client.object(client, account(delay), step["key"], transport: transport)

          reply =
            case step["op"] do
              "view" ->
                Object.view(handle, "balance")

              "deposit" ->
                options = put_step_opt([], step, "commandId", :command_id)

                if mode == "turn" do
                  options = put_step_opt(options, step, "leaseMs", :lease_ms)
                  Object.call_exclusive(handle, "deposit", step["input"], options)
                else
                  Object.call(handle, "deposit", step["input"], options)
                end
            end

          case reply do
            {:ok, value} -> %{ok: true, value: value}
            {:error, :command_conflict} -> %{ok: false, code: "command_conflict"}
            {:error, reason} -> raise "object request failed: #{inspect(reason)}"
          end
        end)

      emit(%{sdk: "elixir", steps: steps})
    after
      Client.stop(client)
    end
  end

  def actor(opts) do
    transport = if opts[:request_transport] == "nats", do: :nats, else: :connect
    {:ok, client} = Client.connect(opts[:nats], opts[:http], group: opts[:group])

    try do
      steps = Enum.map(Jason.decode!(opts[:steps]), &actor_step(client, transport, &1))
      emit(%{sdk: "elixir", steps: steps})
    after
      Client.stop(client)
    end
  end

  defp actor_step(client, transport, %{"op" => "work"} = step) do
    add = fn ctx, input ->
      next =
        Enum.reduce(((ctx.progress || 0) + 1)..input//1, ctx.state, fn i, value ->
          File.write!(step["ledger"], "#{ctx.invocation_id} #{ctx.attempt} #{i}\n", [:append])
          :ok = ActorWorker.checkpoint(ctx, value + 1, i)

          if step["hold"] && i == 3 do
            emit(%{checkpointed: true})
            Process.sleep(60_000)
          end

          value + 1
        end)

      {next, next}
    end

    worker =
      ActorWorker.new(client,
        name: "counter",
        initial_state: 0,
        handlers: %{"add" => add},
        transport: transport,
        lease_ms: 2_000
      )

    {:ok, result} = ActorWorker.run_once(worker)
    %{worked: result != :idle}
  end

  defp actor_step(client, transport, %{"op" => "delegate"}) do
    delegate = fn ctx, input ->
      {:ok, items} = ActorWorker.read_steering(ctx)
      fresh = Enum.map(items, fn item -> [item.sequence, item.instruction_id, item.instruction] end)
      instructions = (ctx.progress || []) ++ fresh

      if ctx.checkpoint_index == 0 do
        :ok = ActorWorker.checkpoint(ctx, ctx.state, instructions)
      end

      {:ok, child} =
        ActorWorker.call_actor(ctx, "counter", "child", "add", input,
          invocation_id: ctx.invocation_id
        )

      {:ok, settled} = ActorWorker.wait_for_child(ctx, child)
      {ctx.state, %{"child" => settled.result, "instructions" => instructions}}
    end

    worker =
      ActorWorker.new(client,
        name: "counter",
        initial_state: 0,
        handlers: %{"delegate" => delegate},
        transport: transport
      )

    {:ok, result} = ActorWorker.run_once(worker)
    %{worked: result != :idle}
  end

  defp actor_step(client, transport, %{"op" => "inspect", "key" => key}) do
    actor = Client.actor(client, "counter", key, transport: transport)
    {:ok, %{entries: [entry], next_sequence: cursor}} = ActorClient.inspect(actor, limit: 1)
    child = entry.child

    %{
      status: entry.status,
      attempt: entry.attempt,
      checkpointIndex: entry.checkpoint_index,
      pendingInstructions: entry.pending_instructions,
      leaseExpirations: entry.lease_expirations,
      child: child && [child.name, child.key, child.invocation_id],
      nextSequence: cursor
    }
  end

  defp actor_step(client, transport, step) do
    actor = Client.actor(client, "counter", step["key"], transport: transport)

    {:ok, record} =
      case step["op"] do
        "submit" ->
          ActorClient.submit(actor, step["method"] || "add", step["input"], invocation_id: step["id"])

        "steer" ->
          ActorClient.steer(actor, step["id"], step["value"], instruction_id: step["instructionId"])

        "get" ->
          ActorClient.get(actor, step["id"])
      end

    result = %{
      status: record.status,
      sequence: record.sequence,
      attempt: record.attempt,
      checkpointIndex: record.checkpoint_index
    }

    if record.status == :succeeded, do: Map.put(result, :result, record.result), else: result
  end

  def main(argv) do
    argv = case argv do ["--" | rest] -> rest; other -> other end
    [command | rest] = argv

    {opts, _positional, _} = OptionParser.parse(rest, strict: [
      nats: :string,
      http: :string,
      group: :string,
      worker_sdk: :string,
      scenario: :string,
      id: :string,
      codec: :string,
      request_transport: :string,
      root_id: :string,
      steps: :string
    ])

    opts = Keyword.put_new(opts, :group, "default")
    opts = Keyword.put(opts, :"worker-sdk", opts[:worker_sdk])
    opts = Keyword.put(opts, :"root-id", opts[:root_id])

    case command do
      "worker" -> worker(opts)
      "client" -> client(opts)
      "replay" -> replay(opts)
      "signal" -> signal(opts)
      "actor" -> actor(opts)
      mode when mode in ["object", "turn"] -> object(opts, mode)
      other -> raise "unknown command: #{inspect(other)}"
    end
  end
end

InteropElixirHarness.main(System.argv())
