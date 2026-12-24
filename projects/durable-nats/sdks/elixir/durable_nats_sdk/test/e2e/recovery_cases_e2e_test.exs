defmodule DurableNats.RecoveryCasesE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.{Client, Codec, LazyNats, RecoveryCaseDefinitions, Worker}

  @cases RecoveryCaseDefinitions.cases()

  setup context do
    if context[:live_skip] do
      %{backend: nil}
    else
      suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
      group = "recovery-#{suffix}"
      {:ok, client} = Client.connect(context.nats_url, context.http_url, group: group)
      {:ok, workers} = Agent.start(fn -> [] end)

      backend = %{
        client: client,
        start_worker: fn functions ->
          case Worker.start_link(client, functions, group: group) do
            {:ok, worker} = ok ->
              Agent.update(workers, &[worker | &1])
              ok

            other ->
              other
          end
        end,
        run: fn _functions -> :ok end,
        start_workflow: fn id, function, args ->
          Client.start_workflow(client, id, function, param: Codec.encode(args))
        end,
        start_workflow_param: fn id, function, param ->
          Client.start_workflow(client, id, function, param: param)
        end,
        task_state: fn id -> task_state(client, id) end,
        stop_worker: fn worker ->
          result =
            if Process.alive?(worker) do
              try do
                Worker.stop(worker, 1_000)
              catch
                :exit, _ -> :ok
              end
            else
              :ok
            end

          Agent.update(workers, &List.delete(&1, worker))
          result
        end,
        redeliver: fn id ->
          case Client.raw_request(client, "task.get", %{"id" => id}) do
            {:ok, response} ->
              version = get_in(response.data, [:task, :version]) || 0

              body =
                Jason.encode!(%{
                  kind: "execute",
                  data: %{task: %{id: id, version: version}}
                })

              _ = LazyNats.publish(client.lazy_nats, Client.worker_subject(group), body)
              :ok

            {:error, _reason} ->
              :ok
          end
        end
      }

      on_exit(fn ->
        for worker <- Agent.get(workers, & &1), Process.alive?(worker) do
          try do
            Worker.stop(worker, 1_000)
          catch
            :exit, _ -> :ok
          end
        end

        if Process.alive?(workers), do: Agent.stop(workers)
        Client.stop(client)
      end)

      %{backend: backend}
    end
  end

  for test_case <- @cases do
    if reason = RecoveryCaseDefinitions.skip_reason(test_case) do
      @tag skip: reason
    end

    test "#{test_case["id"]}: #{test_case["title"]}", %{backend: backend} do
      if backend do
        RecoveryCaseDefinitions.run(unquote(Macro.escape(test_case)), backend)
      end
    end
  end

  defp task_state(client, id) do
    case Client.raw_request(client, "task.get", %{"id" => id}) do
      {:ok, response} -> get_in(response.data, [:task, :state])
      {:error, _reason} -> nil
    end
  end
end
