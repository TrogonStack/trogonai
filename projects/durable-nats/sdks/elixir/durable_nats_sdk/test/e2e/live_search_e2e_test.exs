defmodule DurableNats.LiveSearchE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.{Client, Codec, Context, Replay}

  @moduletag :e2e

  @never 9_000_000_000_000_000

  setup_all %{nats_url: nats_url, http_url: http_url} do
    {:ok, client} = Client.connect(nats_url, http_url, group: "live-search")

    on_exit(fn ->
      try do
        Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    {:ok, client: client}
  end

  test "filters by state and tag, pages by cursor, and replays pending runs", %{client: client} do
    for {id, fn_name, tenant} <- [
          {"run-0", "wf", "x"},
          {"run-1", "wf", "y"},
          {"run-2", "wf", "x"},
          {"run-3", "wf", "y"},
          {"run-4", "wf", "x"},
          {"quiet-0", "quiet", "x"}
        ] do
      create(client, id, %{"workflow:fn" => fn_name, "tenant" => tenant})
    end

    create(client, "run-0/0", %{"workflow:fn" => "wf", "tenant" => "x"})

    assert {:ok, _} =
             Client.raw_request(client, "promise.settle", %{
               "id" => "run-4",
               "state" => "resolved",
               "value" => stringify(Codec.encode("done"))
             })

    pending = search(client, %{"state" => "pending", "tags" => %{"workflow:fn" => "wf"}})
    assert ids(pending) == ["run-0", "run-0/0", "run-1", "run-2", "run-3"]
    refute Map.has_key?(pending, :cursor)

    assert ids(search(client, %{"state" => "resolved"})) == ["run-4"]

    by_tag =
      search(client, %{
        "state" => "pending",
        "tags" => %{"workflow:fn" => "wf", "tenant" => "y"}
      })

    assert ids(by_tag) == ["run-1", "run-3"]

    {seen, pages} = page_through(client, nil, [], 0)
    assert seen == ["run-0", "run-0/0", "run-1", "run-2", "run-3"]
    assert pages == 3

    noop = fn _ctx, _args -> "done" end
    registry = %{"wf" => noop, "quiet" => noop}

    assert {:ok, with_child} = Replay.replay_pending(client, registry, "wf", page_size: 2)
    assert Enum.map(with_child.reports, & &1.root_id) == ["run-0", "run-1", "run-2", "run-3"]
    assert with_child.counts.diverged == 1
    assert with_child.counts.completed == 3
    refute with_child.safe_to_deploy

    assert {:ok, quiet} = Replay.replay_pending(client, registry, "quiet")
    assert quiet.counts.completed == 1
    assert quiet.safe_to_deploy

    effectful = %{"wf" => fn ctx, _ -> Context.run(ctx, "x", []) end}
    assert {:ok, adding} = Replay.replay_pending(client, effectful, "wf")
    assert adding.counts.new_effect == 3
    refute adding.safe_to_deploy
  end

  defp create(client, id, tags) do
    assert {:ok, _} =
             Client.raw_request(client, "promise.create", %{
               "id" => id,
               "timeoutAt" => @never,
               "param" => stringify(Codec.encode([])),
               "tags" => tags
             })
  end

  defp search(client, data) do
    assert {:ok, resp} = Client.raw_request(client, "promise.search", data)
    resp.data
  end

  defp ids(page), do: Enum.map(page.promises, & &1.id)

  defp page_through(client, cursor, seen, pages) do
    data = %{"state" => "pending", "tags" => %{"workflow:fn" => "wf"}, "limit" => 2}
    data = if cursor, do: Map.put(data, "cursor", cursor), else: data
    page = search(client, data)
    assert length(page.promises) <= 2
    seen = seen ++ ids(page)

    case Map.get(page, :cursor) do
      nil -> {seen, pages + 1}
      next -> page_through(client, next, seen, pages + 1)
    end
  end

  defp stringify(map), do: Map.new(map, fn {k, v} -> {to_string(k), v} end)
end
