defmodule DurableNats.RecoveryCaseDefinitions do
  @moduledoc false

  import ExUnit.Assertions

  alias DurableNats.{Client, Codec, Context, Replay}

  @fixture_path Path.expand("../../../../../conformance/recovery/cases.json", __DIR__)
  @external_resource @fixture_path
  @fixture @fixture_path |> File.read!() |> Jason.decode!()
  @cases @fixture["cases"]
  @supported_shapes [
    "step-then-external-wait",
    "external-wait",
    "step",
    "nested-step-then-external-wait"
  ]
  @wait_timeout 15_000

  def cases, do: @cases

  def skip_reason(test_case) do
    shape = get_in(test_case, ["workflow", "shape"])

    cond do
      @fixture["schema"] != 1 ->
        "unsupported recovery fixture schema #{inspect(@fixture["schema"])}"

      shape not in @supported_shapes ->
        "Elixir recovery runner does not implement workflow shape #{inspect(shape)}"

      true ->
        nil
    end
  end

  def run(test_case, backend) do
    if reason = skip_reason(test_case) do
      raise reason
    end

    root_id = "recovery-#{test_case["id"]}-root"
    steps = workflow_steps(test_case)
    {step_counts, provider_counts} = initial_counts(steps)

    {:ok, counter} =
      Agent.start_link(fn ->
        %{
          step_executions: step_counts,
          provider_calls: provider_counts,
          root_executions: 0
        }
      end)

    try do
      functions = build_functions(test_case, counter, root_id)
      assert {:ok, worker} = backend.start_worker.(functions)

      for settlement <- get_in(test_case, ["injection", "preSettle"]) || [] do
        assert {:ok, _promise} =
                 Client.resolve_external(
                   backend.client,
                   wait_id(root_id, settlement["wait"]),
                   settlement["value"]
                 )
      end

      start_root!(test_case, backend, root_id)
      run!(backend, functions)
      drive_case(test_case, backend, functions, worker, root_id)

      observed = observe(backend.client, root_id, counter)
      assert_expectations!(test_case, observed)
      assert_replay!(test_case, backend, functions, root_id, counter, observed["result"])
      assert_task_stable!(test_case, backend, root_id)
      :ok
    after
      Agent.stop(counter)
    end
  end

  defp workflow_steps(test_case), do: get_in(test_case, ["workflow", "steps"]) || []

  defp initial_counts(steps) do
    flattened = flatten_steps(steps)

    step_counts =
      for step <- flattened,
          step["kind"] == "step",
          into: %{} do
        {step["id"], 0}
      end

    provider_counts =
      for step <- flattened,
          provider = step["provider"],
          not is_nil(provider),
          into: %{} do
        {provider, 0}
      end

    {step_counts, provider_counts}
  end

  defp flatten_steps(steps) do
    Enum.flat_map(steps, fn step ->
      [step | flatten_steps(step["childSteps"] || [])]
    end)
  end

  defp build_functions(test_case, counter, root_id) do
    steps = workflow_steps(test_case)
    workflow_name = get_in(test_case, ["workflow", "name"])

    root_function = fn ctx, _args ->
      Agent.update(counter, &%{&1 | root_executions: &1.root_executions + 1})

      results =
        for step <- steps, into: %{} do
          {step["id"], run_step(ctx, step, root_id)}
        end

      case steps do
        [only] -> Map.fetch!(results, only["id"])
        _ -> results
      end
    end

    step_functions = Enum.flat_map(steps, &step_functions(&1, counter, root_id))

    Map.new([{workflow_name, root_function} | step_functions])
  end

  defp step_functions(step, counter, root_id) do
    case step["kind"] do
      "external" ->
        []

      "step" ->
        children = step["childSteps"] || []

        if children == [] do
          provider = step["provider"] || raise "step #{step["id"]} has no provider"
          name = provider_name(root_id, step["id"])
          result = step["result"]

          function = fn _ctx, _args ->
            bump_step(counter, step["id"])
            bump_provider(counter, provider)
            result
          end

          [{name, function}]
        else
          name = child_name(root_id, step["id"])

          function = fn ctx, _args ->
            result =
              for child <- children, into: %{} do
                {child["id"], run_step(ctx, child, root_id)}
              end

            bump_step(counter, step["id"])
            result
          end

          [{name, function} | Enum.flat_map(children, &step_functions(&1, counter, root_id))]
        end

      other ->
        raise "unsupported recovery step kind #{inspect(other)}"
    end
  end

  defp run_step(ctx, step, root_id) do
    result =
      case step["kind"] do
        "external" ->
          Context.external(ctx, wait_id(root_id, step["wait"]))

        "step" ->
          children = step["childSteps"] || []

          name =
            if children == [] do
              provider_name(root_id, step["id"])
            else
              child_name(root_id, step["id"])
            end

          Context.run(ctx, name, [])
      end

    case result do
      {:ok, value} -> value
      {:error, error} -> raise error
    end
  end

  defp provider_name(root_id, step_id), do: "#{root_id}.provider.#{step_id}"
  defp child_name(root_id, step_id), do: "#{root_id}.child.#{step_id}"
  defp wait_id(root_id, wait), do: "#{root_id}.wait.#{wait}"

  defp bump_step(counter, id) do
    Agent.update(counter, fn state ->
      update_in(state.step_executions[id], &((&1 || 0) + 1))
    end)
  end

  defp bump_provider(counter, provider) do
    Agent.update(counter, fn state ->
      update_in(state.provider_calls[provider], &((&1 || 0) + 1))
    end)
  end

  defp start_root!(test_case, backend, root_id) do
    workflow_name = get_in(test_case, ["workflow", "name"])
    input = get_in(test_case, ["workflow", "input", "param"])

    result =
      if is_nil(input) do
        backend.start_workflow.(root_id, workflow_name, [])
      else
        backend.start_workflow_param.(root_id, workflow_name, input)
      end

    assert {:ok, _promise} = result
  end

  defp run!(backend, functions) do
    case backend.run.(functions) do
      :ok -> :ok
      {:ok, :idle} -> :ok
      other -> flunk("local run did not become idle: #{inspect(other)}")
    end
  end

  defp drive_case(test_case, backend, functions, worker, root_id) do
    case get_in(test_case, ["workflow", "shape"]) do
      "step" ->
        wait_terminal!(backend.client, root_id, "root")
        worker = maybe_restart(test_case, backend, functions, worker)

        if get_in(test_case, ["injection", "redeliverAfterRestart"]) == true do
          assert :ok = backend.redeliver.(root_id)
          run!(backend, functions)
          wait_terminal!(backend.client, root_id, "root after redelivery")
        end

        worker

      "external-wait" ->
        wait_terminal!(backend.client, root_id, "root")
        worker

      shape when shape in ["step-then-external-wait", "nested-step-then-external-wait"] ->
        steps = workflow_steps(test_case)
        external_index = Enum.find_index(steps, &(&1["kind"] == "external"))

        if is_nil(external_index) do
          flunk("recovery case #{test_case["id"]} has no external wait")
        end

        for {step, index} <- Enum.with_index(steps),
            index < external_index,
            step["kind"] == "step" do
          wait_terminal!(backend.client, "#{root_id}/#{index}", "step #{step["id"]}")
        end

        external = Enum.at(steps, external_index)

        wait_pending!(
          backend.client,
          wait_id(root_id, external["wait"]),
          "external wait #{external["wait"]}"
        )

        worker = maybe_restart(test_case, backend, functions, worker)
        settlement = get_in(test_case, ["injection", "settleAfterRestart"])

        if is_nil(settlement) do
          flunk("recovery case #{test_case["id"]} has no settlement after restart")
        end

        assert {:ok, _promise} =
                 Client.resolve_external(
                   backend.client,
                   wait_id(root_id, settlement["wait"]),
                   settlement["value"]
                 )

        run!(backend, functions)
        wait_terminal!(backend.client, root_id, "root")
        worker
    end
  end

  defp maybe_restart(test_case, backend, functions, worker) do
    case get_in(test_case, ["injection", "restart"]) do
      restart when restart in [nil, "none"] ->
        worker

      _ ->
        assert :ok = backend.stop_worker.(worker)
        assert {:ok, replacement} = backend.start_worker.(functions)
        replacement
    end
  end

  defp wait_terminal!(client, id, label) do
    wait_for!(client, id, label, &(&1.state != "pending"))
  end

  defp wait_pending!(client, id, label) do
    wait_for!(client, id, label, &(&1.state == "pending"))
  end

  defp wait_for!(client, id, label, predicate) do
    case wait_for(client, id, predicate, @wait_timeout) do
      {:ok, promise} ->
        promise

      {:error, reason} ->
        flunk("#{label} #{id} did not reach the expected state: #{inspect(reason)}")
    end
  end

  defp wait_for(client, id, predicate, timeout) do
    deadline = System.monotonic_time(:millisecond) + timeout
    do_wait_for(client, id, predicate, deadline)
  end

  defp do_wait_for(client, id, predicate, deadline) do
    case Client.get_promise(client, id) do
      {:ok, promise} ->
        if predicate.(promise) do
          {:ok, promise}
        else
          retry_wait(client, id, predicate, deadline)
        end

      {:error, {404, _kind, _data}} ->
        retry_wait(client, id, predicate, deadline)

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp retry_wait(client, id, predicate, deadline) do
    if System.monotonic_time(:millisecond) >= deadline do
      {:error, :timeout}
    else
      Process.sleep(10)
      do_wait_for(client, id, predicate, deadline)
    end
  end

  defp observe(client, root_id, counter) do
    assert {:ok, root} = Client.get_promise(client, root_id)
    decoded = Codec.decode(root.value)
    {error, raw_error} = observed_error(root.state, decoded)
    counts = Agent.get(counter, &Map.take(&1, [:step_executions, :provider_calls]))

    %{
      "rootState" => root.state,
      "result" => if(root.state == "resolved", do: decoded),
      "error" => error,
      "rawError" => raw_error,
      "stepExecutions" => counts.step_executions,
      "providerCalls" => counts.provider_calls
    }
  end

  defp observed_error("rejected", decoded) do
    if is_binary(decoded) and String.contains?(decoded, "failed to decode function arguments") do
      {%{"workflowError" => "decode_failed", "field" => "param"}, decoded}
    else
      {%{"workflowError" => "unexpected", "field" => "unknown"}, decoded}
    end
  end

  defp observed_error(_state, _decoded), do: {nil, nil}

  defp assert_expectations!(test_case, observed) do
    expected = test_case["expect"]
    id = test_case["id"]

    assert observed["rootState"] == expected["rootState"], "case #{id} root state"

    if Map.has_key?(expected, "result") do
      assert observed["result"] == expected["result"], "case #{id} result"
    end

    if Map.has_key?(expected, "error") do
      assert observed["error"] == expected["error"], "case #{id} error"

      if expected["error"]["workflowError"] == "decode_failed" do
        assert observed["rawError"] =~ "failed to decode function arguments"
      end
    end

    assert observed["stepExecutions"] == expected["stepExecutions"],
           "case #{id} step executions"

    assert observed["providerCalls"] == expected["providerCalls"],
           "case #{id} provider calls"
  end

  defp assert_replay!(test_case, backend, functions, root_id, counter, observed_result) do
    expected = test_case["expect"]
    counts_before = snapshot_counts(counter)
    root_before = Agent.get(counter, & &1.root_executions)

    if Map.has_key?(expected, "error") do
      assert {:error, {:decode_error, exception}} =
               Replay.replay(backend.client, functions, root_id)

      assert is_exception(exception)
    else
      assert {:ok, report} = Replay.replay(backend.client, functions, root_id)
      assert report.outcome == {:completed, observed_result, true}
      assert Agent.get(counter, & &1.root_executions) == root_before + 1
    end

    assert snapshot_counts(counter) == counts_before
  end

  defp assert_task_stable!(test_case, backend, root_id) do
    if Map.has_key?(test_case["expect"], "error") do
      assert backend.task_state.(root_id) == "fulfilled"
    end
  end

  defp snapshot_counts(counter) do
    Agent.get(counter, &Map.take(&1, [:step_executions, :provider_calls]))
  end
end
