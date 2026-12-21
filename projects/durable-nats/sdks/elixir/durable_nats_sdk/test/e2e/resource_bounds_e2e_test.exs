defmodule DurableNats.ResourceBoundsE2ETest do
  use DurableNats.LiveCase

  alias DurableNats.ResourceBoundsSupport
  alias DurableNats.{Client, Codec, Context, Handle, LazyNats, Worker}

  @cycles 4
  @fixture_path Path.expand("../fixtures/resource_bounds/plateau.json", __DIR__)

  test "live suspend and resume returns SDK resource counts to their start",
       %{nats_url: nats_url, http_url: http_url} do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    group = "e2e-resource-bounds-#{suffix}"

    {:ok, client} = Client.connect(nats_url, http_url, group: group)

    on_exit(fn ->
      try do
        Client.stop(client)
      catch
        :exit, _ -> :ok
      end
    end)

    parent = fn ctx, [value] ->
      {:ok, child} = Context.run(ctx, "child", [value])
      child
    end

    child = fn _ctx, [value] -> value * 2 end

    {:ok, worker} =
      Worker.start_link(client, %{"parent" => parent, "child" => child},
        group: group,
        pid: "resource-bounds-#{suffix}",
        ttl: 60_000
      )

    on_exit(fn -> stop_worker(worker) end)

    assert 2 = run_cycle(client, group, "warmup", 1)
    assert ResourceBoundsSupport.wait_until(fn -> quiescent?(client, worker) end, 30_000)
    baseline = snapshot(client, worker)

    for index <- 1..@cycles do
      assert 2 * index == run_cycle(client, group, "n-#{index}", index)
    end

    assert ResourceBoundsSupport.wait_until(fn -> quiescent?(client, worker) end, 30_000)
    at_n = snapshot(client, worker)

    for index <- (@cycles + 1)..(2 * @cycles) do
      assert 2 * index == run_cycle(client, group, "n-#{index}", index)
    end

    assert ResourceBoundsSupport.wait_until(fn -> quiescent?(client, worker) end, 30_000)
    at_double_n = snapshot(client, worker)

    IO.puts("MEASURED live_baseline " <> Jason.encode!(baseline))
    IO.puts("MEASURED live_n " <> Jason.encode!(at_n))
    IO.puts("MEASURED live_double_n " <> Jason.encode!(at_double_n))

    assert at_n == baseline
    assert at_double_n == baseline

    assert_fixture("live.start", baseline)
    assert_fixture("live.n", at_n)
    assert_fixture("live.double_n", at_double_n)
  end

  defp run_cycle(client, group, label, value) do
    suffix = :crypto.strong_rand_bytes(8) |> Base.encode16(case: :lower)
    id = "#{group}-#{label}-#{suffix}"

    assert {:ok, promise} =
             Client.start_workflow(client, id, "parent", param: Codec.encode([value]))

    assert {:ok, %{state: "resolved", value: encoded}} =
             Handle.result(Handle.new(promise.id, client), 60_000)

    Codec.decode(encoded)
  end

  defp snapshot(client, worker) do
    %{
      worker: Worker.resource_counts_for_test(worker),
      lazy_nats: LazyNats.resource_counts_for_test(client.lazy_nats),
      direct_children: ResourceBoundsSupport.direct_children(self()),
      registered_names: ResourceBoundsSupport.registered_names([worker, client.lazy_nats])
    }
  end

  defp quiescent?(client, worker) do
    counts = Worker.resource_counts_for_test(worker)
    connection = LazyNats.resource_counts_for_test(client.lazy_nats)

    counts.monitors == 0 and counts.task_children == 0 and counts.held == 0 and
      counts.pending == 0 and counts.running == 0 and counts.event_pending == 0 and
      counts.probe_child == false and connection.connection.request_receivers == 0 and
      ResourceBoundsSupport.direct_children(self()) == 2
  end

  defp stop_worker(worker) do
    if Process.alive?(worker) do
      try do
        Worker.stop(worker, 5_000)
      catch
        :exit, _ -> :ok
      end
    end

    :ok
  end

  defp assert_fixture(path, actual) do
    if System.get_env("DURABLE_RESOURCE_BOUNDS_MEASURE") != "1" do
      expected =
        @fixture_path
        |> File.read!()
        |> Jason.decode!()
        |> fetch_path!(path)

      assert json_roundtrip(actual) == expected, "fixture mismatch at #{path}"
    end

    :ok
  end

  defp fetch_path!(fixture, path) do
    Enum.reduce(String.split(path, "."), fixture, fn key, value ->
      Map.fetch!(value, key)
    end)
  end

  defp json_roundtrip(value), do: value |> Jason.encode!() |> Jason.decode!()
end
