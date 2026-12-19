defmodule DurableNats.ObjectTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Client, Local, Object, PayloadTooLargeError}
  alias DurableNats.Object.Wire

  @vectors Path.expand("../../../../../conformance/object_fingerprints.json", __DIR__)
           |> File.read!()
           |> Jason.decode!()

  defp counter(initial \\ 0, name \\ "counter") do
    Object.new(
      name: name,
      initial_state: initial,
      handlers: %{
        "add" => fn %{state: n}, amount -> {n + amount, n + amount} end,
        "set" => fn _, value -> {value, value} end,
        "reset" => fn _ctx -> {initial, nil} end
      },
      views: %{
        "state" => & &1.state,
        "label" => fn %{key: key, state: n}, label -> {label, key, n} end
      }
    )
  end

  setup do
    {:ok, local} = Local.start_link()
    on_exit(fn -> Local.stop(local) end)
    client = Local.client(local)
    %{local: local, client: client, handle: Client.object(client, counter(), "alice")}
  end

  test "fingerprints agree across SDKs and distinguish absent from null" do
    for v <- @vectors do
      assert Wire.fingerprint(v["name"], v["key"], v["method"], Map.get(v, "input", :no_input)) ==
               v["fingerprint"]
    end
  end

  test "reads are snapshots and a binding supplies the initial value only to unwritten keys",
       %{local: local, client: client, handle: alice} do
    assert Local.capability?("object.state.v1")
    assert {:ok, {"balance", "alice", 0}} = Object.view(alice, "label", "balance")
    assert Local.snapshot(local).objects == %{}
    assert {:ok, 10} = Object.call(alice, "add", 10, command_id: "payment-1")
    assert {:ok, 15} = Object.call(alice, "add", 5)
    assert {:ok, 10} = Object.call(alice, "add", 10, command_id: "payment-1")
    assert {:error, :command_conflict} = Object.call(alice, "add", 9, command_id: "payment-1")
    assert {:error, :command_conflict} = Object.call(alice, "set", 10, command_id: "payment-1")
    other = Local.client(local, group: "other")
    assert {:ok, 0} = Object.view(Client.object(other, counter(), "alice"), "state")
    assert {:ok, 0} = Object.view(Client.object(client, counter(0, "other"), "alice"), "state")
    assert {:ok, 0} = Object.view(Client.object(client, counter(), "bob"), "state")
    assert {:ok, 15} = Object.view(Client.object(client, counter(99), "alice"), "state")
    assert Local.snapshot(local).promises == %{}
    assert Local.snapshot(local).tasks == %{}
  end

  test "nil and URL-safe JSON round trip through the published envelope", %{
    client: client,
    handle: handle
  } do
    for value <- [nil, false, 0, %{"memo" => ">>>???"}] do
      id = Jason.encode!(value)
      assert {:ok, ^value} = Object.call(handle, "set", value, command_id: id)
      assert {:ok, ^value} = Object.call(handle, "set", value, command_id: id)
      data = %{"name" => "counter", "key" => "alice", "commandId" => id}
      assert {:ok, %{data: snapshot}} = Client.raw_request(client, "object.get", data)
      assert snapshot["state"] == %{"data" => Base.url_encode64(id, padding: false)}
      assert snapshot["receipt"]["result"] == snapshot["state"]
    end
  end

  test "a lost reply is returned immediately and a caller retry finds the retained result",
       %{client: client, handle: handle, local: local} do
    lost = %{
      client
      | transport: fn kind, data ->
          reply = client.transport.(kind, data)
          if kind == "object.commit", do: {:error, :timeout}, else: reply
        end
    }

    assert {:error, :timeout} =
             Object.call(Client.object(lost, counter(), "alice"), "add", 2, command_id: "c")

    assert length(Local.operation_log(local)) == 2
    assert {:ok, 5} = Object.call(handle, "add", 3)
    assert {:ok, 2} = Object.call(handle, "add", 2, command_id: "c")
    assert {:ok, 5} = Object.view(handle, "state")
  end

  test "reloads a fresh value after a competing writer wins", %{client: client, handle: alice} do
    transport = fn kind, data ->
      if kind == "object.commit" and data["expectedVersion"] == 0 do
        assert {:ok, 7} = Object.call(alice, "add", 7)
      end

      client.transport.(kind, data)
    end

    contender = Client.object(%{client | transport: transport}, counter(), "alice")
    assert {:ok, 9} = Object.call(contender, "add", 2)
    assert {:ok, 9} = Object.view(alice, "state")
  end

  test "concurrent identical commands return the recorded result without overwriting state",
       %{client: client, handle: alice} do
    transport = fn
      "object.commit" = kind, data ->
        assert {:ok, 9} = Object.call(alice, "add", 9)
        assert {:ok, 11} = Object.call(alice, "add", 2, command_id: "c")
        client.transport.(kind, data)

      kind, data ->
        client.transport.(kind, data)
    end

    contender = Client.object(%{client | transport: transport}, counter(), "alice")
    assert {:ok, 11} = Object.call(contender, "add", 2, command_id: "c")
    assert {:ok, 11} = Object.view(alice, "state")
  end

  test "retries only an explicit version loss and stops after eight attempts", %{client: client} do
    attempts = :counters.new(1, [])

    transport = fn
      "object.get", _ ->
        {:ok, %{data: %{"version" => 0}}}

      "object.commit", _ ->
        :counters.add(attempts, 1, 1)
        {:ok, %{data: %{"version" => "1", "committed" => false, "duplicate" => false}}}
    end

    handle = Client.object(%{client | transport: transport}, counter(), "alice")
    assert {:error, :object_contention} = Object.call(handle, "add", 1)
    assert :counters.get(attempts, 1) == 8
  end

  test "malformed replies and a missing receipt cannot be mistaken for a successful write", %{
    client: client
  } do
    for invalid <- [
          %{},
          %{"version" => 0, "committed" => false, "duplicate" => false},
          %{"version" => "2", "committed" => true, "duplicate" => false},
          %{"version" => "1", "committed" => true, "duplicate" => false},
          %{"version" => 1, "committed" => true, "duplicate" => true, "receipt" => %{}},
          %{"version" => 9_007_199_254_740_992, "committed" => false, "duplicate" => false}
        ] do
      transport = fn
        "object.get", _ -> {:ok, %{data: %{"version" => 0}}}
        "object.commit", _ -> {:ok, %{data: invalid}}
      end

      handle = Client.object(%{client | transport: transport}, counter(), "alice")
      assert {:error, :invalid_object_reply} = Object.call(handle, "add", 2, command_id: "a")
    end

    for snapshot <- [
          %{},
          %{"version" => "1"},
          %{"version" => 1, "state" => %{"data" => "***"}},
          %{"version" => "0", "state" => %{}}
        ] do
      transport = fn "object.get", _ -> {:ok, %{data: snapshot}} end
      handle = Client.object(%{client | transport: transport}, counter(), "alice")
      assert {:error, :invalid_object_reply} = Object.view(handle, "state")
    end
  end

  test "invalid definitions, protected clients and unserializable state are refused", %{
    client: client,
    handle: alice
  } do
    assert_raise ArgumentError, fn -> counter(0, "") end
    assert_raise ArgumentError, fn -> counter(%{balance: 1}) end
    assert_raise ArgumentError, fn -> Client.object(client, counter(), "null\0key") end

    assert_raise ArgumentError, fn ->
      Client.object(%{client | payload_protection: :configured}, counter(), "key")
    end

    assert_raise ArgumentError, fn -> Object.call(alice, "add", 1, command_id: "") end
    assert_raise ArgumentError, fn -> Object.call(alice, "set", 9_007_199_254_740_992) end
    assert {:error, :unknown_object_method} = Object.call(alice, "absent")
    assert {:error, :unexpected_object_input} = Object.view(alice, "state", nil)

    bad =
      Object.new(
        name: "counter",
        initial_state: 0,
        handlers: %{"bad" => fn _ -> {self(), nil} end}
      )

    assert_raise ArgumentError, fn -> Object.call(Client.object(client, bad, "alice"), "bad") end
    assert {:ok, 0} = Object.view(alice, "state")
  end

  test "local payload limits reject the entire change including its receipt" do
    {:ok, local} = Local.start_link(payload_limit: 256)
    on_exit(fn -> Local.stop(local) end)
    handle = Client.object(Local.client(local), counter(), "alice")

    assert {:error, %PayloadTooLargeError{}} =
             Object.call(handle, "set", String.duplicate("a", 260), command_id: "x")

    assert Local.snapshot(local).objects == %{}
  end
end
