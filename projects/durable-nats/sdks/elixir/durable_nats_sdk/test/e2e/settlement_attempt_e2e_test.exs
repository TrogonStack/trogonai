defmodule DurableNats.SettlementAttemptE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.Client

  @moduletag :e2e

  @capabilities MapSet.new([
                  "promise.settlement_sequence.v1",
                  "task.attempt.v1"
                ])

  setup_all %{nats_url: nats_url, http_url: http_url} do
    {:ok, client} = Client.connect(nats_url, http_url, group: "live-settlement-attempt")

    on_exit(fn ->
      try do
        Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    {:ok, client: client}
  end

  test "the public client exposes settlement sequences, attempts, and capabilities", %{
    client: client
  } do
    assert {:ok, info} = Client.engine_info(client)
    assert MapSet.subset?(@capabilities, info.capabilities)

    assert {:ok, nats_info} = Client.engine_info(client, transport: :nats)
    assert MapSet.subset?(@capabilities, nats_info.capabilities)

    assert {:ok, _} = Client.create_promise(client, "first", timeout_ms: 60_000)
    assert {:ok, _} = Client.create_promise(client, "second", timeout_ms: 60_000)

    assert {:ok, second} = Client.resolve_promise(client, "second", %{})
    assert {:ok, first} = Client.resolve_promise(client, "first", %{})

    assert second.settlementSeq == 1
    assert first.settlementSeq == 2

    assert {:ok, _root} =
             Client.start_workflow(client, "workflow", "noop", timeout_ms: 60_000)

    assert {:ok, acquired} =
             Client.raw_request(client, "task.acquire", %{
               "id" => "workflow",
               "version" => 0,
               "pid" => "live-test",
               "ttl" => 30_000
             })

    assert acquired.data.task.attempt == 1
    version = acquired.data.task.version

    assert {:ok, task} = Client.raw_request(client, "task.get", %{"id" => "workflow"})
    assert task.data.task.attempt == 1

    assert {:ok, _} =
             Client.raw_request(client, "task.release", %{
               "id" => "workflow",
               "version" => version
             })

    assert {:ok, reacquired} =
             Client.raw_request(client, "task.acquire", %{
               "id" => "workflow",
               "version" => version,
               "pid" => "live-test",
               "ttl" => 30_000
             })

    assert reacquired.data.task.attempt == 2
  end
end
