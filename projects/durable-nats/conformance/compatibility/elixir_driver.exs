# Run one compatibility operation against an Elixir SDK build.

defmodule CompatDriver do
  @moduledoc false

  alias DurableNats.{Client, Codec, Context, EngineIncompatibleError, Handle, Worker}

  def main(argv) do
    {opts, _rest, invalid} = OptionParser.parse(argv, strict: [
      role: :string,
      nats_url: :string,
      http_url: :string,
      group: :string,
      pid: :string,
      mode: :string,
      worker_label: :string,
      invocation_log: :string,
      root_id: :string,
      wait_id: :string,
      timer_id: :string,
      sleep_ms: :integer,
      value_json: :string,
      fn_name: :string,
      args_json: :string
    ])

    if invalid != [] do
      raise "invalid arguments: #{inspect(invalid)}"
    end

    opts = Map.new(opts)

    case required(opts, :role) do
      "worker" -> run_worker(opts)
      "run-simple" -> run_simple(opts)
      "run-mixed" -> run_mixed(opts)
      "start-retained" -> start_retained(opts, :external)
      "start-timer" -> start_retained(opts, :timer)
      "inspect-retained" -> inspect_retained(opts, :external)
      "inspect-timer" -> inspect_retained(opts, :timer)
      "settle-wait" -> settle_wait(opts)
      "await-result" -> await_result(opts)
      other -> raise "unknown role: #{other}"
    end
  end

  defp required(opts, key) do
    case Map.fetch(opts, key) do
      {:ok, value} when value not in [nil, ""] -> value
      _ -> raise "--#{String.replace(to_string(key), "_", "-")} is required"
    end
  end

  defp emit(payload) do
    IO.puts(Jason.encode!(payload))
  end

  defp note_invocation(path, event, function, detail \\ nil) do
    if path do
      suffix = if detail == nil, do: "", else: ":#{detail}"
      File.write!(path, "#{event}:#{function}#{suffix}\n", [:append])
    else
      :ok
    end
  end

  defp connect(opts) do
    {:ok, client} =
      Client.connect(required(opts, :nats_url), required(opts, :http_url),
        group: required(opts, :group)
      )

    client
  end

  defp task_record(client, task_id) do
    case Client.raw_request(client, "task.get", %{"id" => task_id}) do
      {:ok, response} -> Map.get(response.data, :task, %{})
      {:error, _reason} -> %{}
    end
  end

  defp wait_for_task_state(client, task_id, expected, timeout_ms) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_for_task_state(client, task_id, expected, deadline)
  end

  defp do_wait_for_task_state(client, task_id, expected, deadline) do
    task = task_record(client, task_id)

    cond do
      task[:state] == expected ->
        task

      System.monotonic_time(:millisecond) >= deadline ->
        raise "task #{task_id} did not reach #{expected}"

      true ->
        Process.sleep(100)
        do_wait_for_task_state(client, task_id, expected, deadline)
    end
  end

  defp run_worker(opts) do
    mode = required(opts, :mode)
    label = required(opts, :worker_label)
    log = Map.get(opts, :invocation_log)
    client = connect(opts)

    functions = %{
      "compat_step" => fn _ctx, [value] -> value * 2 end,
      "compat_child" => fn _ctx, [value] -> %{"child" => value} end,
      "compat_mixed" => fn _ctx, [value] ->
        note_invocation(log, "complete", "compat_mixed", value)
        %{"worker" => label, "value" => value}
      end,
      "compat_gated" => fn _ctx, _args ->
        note_invocation(log, "user-code", "compat_gated")
        "gated"
      end,
      "compat_simple" => fn ctx, [value] ->
        note_invocation(log, "start", "compat_simple")
        {:ok, stepped} = Context.run(ctx, "compat_step", [value])
        {:ok, child} = Context.run(ctx, "compat_child", [stepped])
        note_invocation(log, "complete", "compat_simple")
        %{"worker" => label, "value" => value, "stepped" => stepped, "child" => child}
      end,
      "compat_external" => fn ctx, [wait_id] ->
        note_invocation(log, "start", "compat_external")

        decision =
          case Context.external(ctx, wait_id) do
            {:ok, value} -> value
            {:error, error} -> raise error
          end

        note_invocation(log, "complete", "compat_external")
        %{"decision" => decision, "completedBy" => label}
      end,
      "compat_timer" => fn ctx, [milliseconds] ->
        note_invocation(log, "start", "compat_timer")
        {:ok, nil} = Context.sleep(ctx, milliseconds)
        note_invocation(log, "complete", "compat_timer")
        %{"timer" => "fired", "completedBy" => label}
      end
    }

    required_capabilities =
      if mode in ["gated", "mixed-gated"],
        do: [DurableNats.EngineInfo.capability()],
        else: []

    worker_opts =
      [
        group: required(opts, :group),
        pid: required(opts, :pid),
        required_capabilities: required_capabilities
      ]

    case Worker.start_link(client, functions, worker_opts) do
      {:ok, worker} ->
        engine_info = Worker.engine_info(worker)

        worker_discovery =
          case engine_info do
            nil ->
              nil

            info ->
              %{
                protocolVersion: info.protocol_version,
                capabilities: info.capabilities |> MapSet.to_list() |> Enum.sort()
              }
          end

        emit(%{
          event: "ready",
          role: "worker",
          mode: mode,
          workerDiscoveryProbe: engine_info != nil,
          workerDiscovery: worker_discovery,
          workerSubscribed: true
        })

        Process.sleep(:infinity)

      {:error, %EngineIncompatibleError{} = error} ->
        emit(%{
          event: "startup-error",
          role: "worker",
          mode: mode,
          type: "EngineIncompatibleError",
          message: Exception.message(error),
          status: error.status,
          missingCapabilities: error.missing_capabilities |> MapSet.to_list() |> Enum.sort(),
          userCodeCalls: 0
        })

      {:error, reason} ->
        emit(%{
          event: "startup-error",
          role: "worker",
          mode: mode,
          type: "WorkerStartError",
          message: inspect(reason),
          status: nil,
          missingCapabilities: [],
          userCodeCalls: 0
        })
    end
  end

  defp run_simple(opts) do
    client = connect(opts)
    root_id = required(opts, :root_id)
    value = opts |> required(:value_json) |> Jason.decode!()

    {:ok, promise} =
      Client.start_workflow(client, root_id, "compat_simple",
        param: Codec.encode([value])
      )

    {:ok, settled} = Handle.result(Handle.new(promise.id, client), 30_000)
    task = task_record(client, root_id)

    emit(%{
      role: "run-simple",
      result: Codec.decode(settled.value),
      finalState: settled.state,
      taskState: task[:state]
    })

    Client.stop(client)
  end

  defp run_mixed(opts) do
    client = connect(opts)
    root_id = required(opts, :root_id)
    value = opts |> required(:value_json) |> Jason.decode!()

    {:ok, promise} =
      Client.start_workflow(client, root_id, "compat_mixed",
        param: Codec.encode([value])
      )

    {:ok, settled} = Handle.result(Handle.new(promise.id, client), 30_000)
    task = task_record(client, root_id)

    emit(%{
      role: "run-mixed",
      result: Codec.decode(settled.value),
      finalState: settled.state,
      taskState: task[:state]
    })

    Client.stop(client)
  end

  defp start_retained(opts, kind) do
    client = connect(opts)
    root_id = required(opts, :root_id)

    {function, function_arg} =
      if kind == :timer do
        {"compat_timer", required(opts, :sleep_ms)}
      else
        {"compat_external", required(opts, :wait_id)}
      end

    {:ok, _promise} =
      Client.start_workflow(client, root_id, function,
        param: Codec.encode([function_arg])
      )

    task = wait_for_task_state(client, root_id, "suspended", 20_000)
    {:ok, workflow} = Client.get_workflow(client, root_id)

    payload =
      if kind == :timer do
        {:ok, timer} = Client.get_promise(client, required(opts, :timer_id))

        %{role: "start-timer", taskState: task[:state], timerState: timer.state,
          workflowState: workflow.state}
      else
        {:ok, wait} = Client.get_promise(client, required(opts, :wait_id))

        %{role: "start-retained", taskState: task[:state], waitState: wait.state,
          workflowState: workflow.state}
      end

    emit(payload)
    Client.stop(client)
  end

  defp inspect_retained(opts, kind) do
    client = connect(opts)
    root_id = required(opts, :root_id)
    task = task_record(client, root_id)
    {:ok, workflow} = Client.get_workflow(client, root_id)

    payload =
      if kind == :timer do
        {:ok, timer} = Client.get_promise(client, required(opts, :timer_id))

        %{
          role: "inspect-retained",
          taskState: task[:state],
          taskResumes: task[:resumes],
          timerState: timer.state,
          timerSettledAt: Map.get(timer, :settledAt),
          workflowState: workflow.state
        }
      else
        {:ok, wait} = Client.get_promise(client, required(opts, :wait_id))

        %{
          role: "inspect-retained",
          taskState: task[:state],
          taskResumes: task[:resumes],
          waitState: wait.state,
          workflowState: workflow.state
        }
      end

    emit(payload)
    Client.stop(client)
  end

  defp settle_wait(opts) do
    client = connect(opts)
    value = opts |> required(:value_json) |> Jason.decode!()

    {:ok, wait} =
      Client.resolve_external(client, required(opts, :wait_id), value)

    emit(%{role: "settle-wait", waitState: wait.state})
    Client.stop(client)
  end

  defp await_result(opts) do
    client = connect(opts)
    root_id = required(opts, :root_id)

    {:ok, settled} =
      Handle.result(Handle.new(root_id, client), 45_000)

    task = task_record(client, root_id)

    emit(%{
      role: "await-result",
      result: Codec.decode(settled.value),
      finalState: settled.state,
      taskState: task[:state]
    })

    Client.stop(client)
  end
end

CompatDriver.main(System.argv())
