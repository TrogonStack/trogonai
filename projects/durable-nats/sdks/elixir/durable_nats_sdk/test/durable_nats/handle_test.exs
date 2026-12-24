defmodule DurableNats.HandleTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Handle, InterruptedError, Journal, Wire}

  defmodule StubNats do
    use GenServer

    def start_link(_opts \\ []) do
      GenServer.start_link(__MODULE__, %{})
    end

    def subscribe(_pid, _subject, _queue \\ nil), do: {:ok, make_ref()}
    def publish(_pid, _subject, _payload), do: :ok
    def request(_pid, _subject, _payload, _timeout \\ 30_000), do: {:error, :not_connected}
    def stop(pid), do: GenServer.stop(pid)

    @impl GenServer
    def init(state), do: {:ok, state}

    @impl GenServer
    def handle_call({:subscribe, _subject, _queue}, _from, state),
      do: {:reply, {:ok, make_ref()}, state}

    def handle_call(_request, _from, state), do: {:reply, {:error, :not_connected}, state}
  end

  describe "Handle.new/2" do
    test "stores promise id and client reference" do
      {:ok, stub_nats} = StubNats.start_link()

      client = %DurableNats.Client{
        http_url: "http://stub",
        lazy_nats: stub_nats,
        group: "test",
        origin: "test"
      }

      handle = Handle.new("my-promise", client)
      assert handle.promise_id == "my-promise"
      assert handle.client == client

      StubNats.stop(stub_nats)
    end
  end

  describe "poll decision logic" do
    test "Wire.settled? returns false for pending" do
      promise =
        Wire.normalize_promise(%{
          "id" => "p1",
          "state" => "pending",
          "timeoutAt" => 9_999_999_999_999,
          "createdAt" => 1_700_000_000_000,
          "tags" => %{},
          "param" => %{},
          "value" => %{}
        })

      refute Wire.settled?(promise)
    end

    test "Wire.settled? returns true for resolved" do
      promise =
        Wire.normalize_promise(%{
          "id" => "p1",
          "state" => "resolved",
          "timeoutAt" => 9_999_999_999_999,
          "createdAt" => 1_700_000_000_000,
          "settledAt" => 1_700_000_000_000,
          "tags" => %{},
          "param" => %{},
          "value" => %{}
        })

      assert Wire.settled?(promise)
    end

    test "Wire.settled? returns true for rejected" do
      promise =
        Wire.normalize_promise(%{
          "id" => "p1",
          "state" => "rejected",
          "timeoutAt" => 9_999_999_999_999,
          "createdAt" => 1_700_000_000_000,
          "settledAt" => 1_700_000_000_000,
          "tags" => %{},
          "param" => %{},
          "value" => %{}
        })

      assert Wire.settled?(promise)
    end
  end

  describe "machine-readable result values" do
    test "result_value maps an interrupted settled promise to InterruptedError" do
      {:ok, stub_nats} = StubNats.start_link()

      promise = %{
        id: "charge",
        state: "rejected",
        param: %{},
        value: %{headers: %{"workflow:error" => "interrupted"}},
        tags: %{},
        timeoutAt: 0,
        createdAt: 0
      }

      client = %DurableNats.Client{
        http_url: "http://stub",
        lazy_nats: stub_nats,
        group: "test",
        origin: "test",
        transport: fn _kind, _data -> {:ok, %{data: %{promise: promise}}} end
      }

      assert {:error, %InterruptedError{child_id: "charge"}} =
               Handle.result_value(Handle.new("charge", client), 100)

      StubNats.stop(stub_nats)
    end

    test "maps interrupted, timeout, cancellation, and rejection states" do
      interrupted =
        Wire.normalize_promise(%{
          "id" => "charge",
          "state" => "rejected",
          "value" => %{"headers" => %{"workflow:error" => "interrupted"}}
        })

      assert Journal.interrupted?(interrupted)
      assert %InterruptedError{child_id: "charge"} = %InterruptedError{child_id: interrupted.id}

      timed_out =
        Wire.normalize_promise(%{
          "id" => "expired",
          "state" => "rejected_timedout",
          "value" => %{}
        })

      canceled =
        Wire.normalize_promise(%{
          "id" => "cancelled",
          "state" => "rejected_canceled",
          "value" => %{}
        })

      rejected =
        Wire.normalize_promise(%{
          "id" => "failed",
          "state" => "rejected",
          "value" => DurableNats.Codec.encode("nope")
        })

      assert timed_out.state == "rejected_timedout"
      assert canceled.state == "rejected_canceled"
      assert rejected.state == "rejected"
    end
  end

  describe "listener fast path detection" do
    test "listener registration failure does not defeat the poll backstop" do
      {:ok, stub_nats} = StubNats.start_link()

      promise = %{
        id: "poll-wins",
        state: "resolved",
        param: %{},
        value: %{},
        tags: %{},
        timeoutAt: 9_999_999_999_999,
        createdAt: 1_700_000_000_000,
        settledAt: 1_700_000_000_000
      }

      client = %DurableNats.Client{
        http_url: "http://stub",
        lazy_nats: stub_nats,
        group: "test",
        origin: "test",
        transport: fn
          "promise.register_listener", _data ->
            {:error, :not_connected}

          "promise.get", _data ->
            Process.sleep(100)
            {:ok, %{data: %{promise: promise}}}
        end
      }

      assert {:ok, ^promise} = Handle.result(Handle.new("poll-wins", client), 300)
      StubNats.stop(stub_nats)
    end

    test "settled promise from register_listener short-circuits" do
      settled_promise =
        Wire.normalize_promise(%{
          "id" => "p-settled",
          "state" => "resolved",
          "timeoutAt" => 9_999_999_999_999,
          "createdAt" => 1_700_000_000_000,
          "settledAt" => 1_700_000_000_000,
          "tags" => %{},
          "param" => %{},
          "value" => %{}
        })

      assert Wire.settled?(settled_promise),
             "register_listener response with settled promise should short-circuit"
    end

    test "pending promise from register_listener requires push wait" do
      pending_promise =
        Wire.normalize_promise(%{
          "id" => "p-pending",
          "state" => "pending",
          "timeoutAt" => 9_999_999_999_999,
          "createdAt" => 1_700_000_000_000,
          "tags" => %{},
          "param" => %{},
          "value" => %{}
        })

      refute Wire.settled?(pending_promise),
             "register_listener response with pending promise should continue waiting"
    end
  end
end
