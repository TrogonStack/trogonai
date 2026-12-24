defmodule DurableNats.RecoveryCasesTest do
  use ExUnit.Case, async: false

  alias DurableNats.{Client, Codec, Local, RecoveryCaseDefinitions}

  @cases RecoveryCaseDefinitions.cases()

  setup do
    {:ok, local} = Local.start_link(now_ms: 1_000)
    client = Local.client(local)

    backend = %{
      client: client,
      start_worker: fn _functions -> {:ok, :local} end,
      run: fn functions -> Local.run_until_idle(local, functions) end,
      start_workflow: fn id, function, args ->
        Client.start_workflow(client, id, function, param: Codec.encode(args))
      end,
      start_workflow_param: fn id, function, param ->
        Client.start_workflow(client, id, function, param: param)
      end,
      task_state: fn id -> task_state(client, id) end,
      stop_worker: fn :local -> :ok end,
      redeliver: fn id ->
        case Client.raw_request(client, "task.get", %{"id" => id}) do
          {:ok, response} ->
            version = get_in(response.data, [:task, :version]) || 0

            _ =
              Local.request(local, "task.acquire", %{
                "id" => id,
                "version" => version,
                "pid" => "recovery-redelivery",
                "ttl" => 1_000
              })

            :ok

          {:error, _reason} ->
            :ok
        end
      end
    }

    on_exit(fn ->
      Local.stop(local)
    end)

    %{backend: backend}
  end

  for test_case <- @cases do
    if reason = RecoveryCaseDefinitions.skip_reason(test_case) do
      @tag skip: reason
    end

    test "#{test_case["id"]}: #{test_case["title"]}", %{backend: backend} do
      RecoveryCaseDefinitions.run(unquote(Macro.escape(test_case)), backend)
    end
  end

  defp task_state(client, id) do
    case Client.raw_request(client, "task.get", %{"id" => id}) do
      {:ok, response} -> get_in(response.data, [:task, :state])
      {:error, _reason} -> nil
    end
  end
end
