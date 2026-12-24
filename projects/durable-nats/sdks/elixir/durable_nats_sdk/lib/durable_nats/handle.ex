defmodule DurableNats.Handle do
  @moduledoc false

  alias DurableNats.{
    ChildRejectedError,
    Client,
    Codec,
    InterruptedError,
    Journal,
    LazyNats,
    Wire
  }

  @poll_initial_ms 500
  @poll_max_ms 8_000
  @poll_backoff_factor 2.0
  @default_timeout_ms 60_000

  @typedoc "A pending handle to a durable promise"
  @type t :: %__MODULE__{
          promise_id: String.t(),
          client: Client.t()
        }

  defstruct [:promise_id, :client]

  @doc "Build a Handle for an existing promise."
  @spec new(String.t(), Client.t()) :: t()
  def new(promise_id, %Client{} = client) do
    %__MODULE__{promise_id: promise_id, client: client}
  end

  @doc """
  Wait for the promise to settle and return `{:ok, promise}` or `{:error, reason}`.

  Uses a hybrid strategy: a best-effort push listener (subscribe an inbox via
  LazyNats, then `promise.register_listener`) races an always-running poll
  backstop with exponential backoff. First settled result wins.

  Subscribe failure is non-fatal: if NATS is unavailable, only the poll path
  runs. A lost push can never cause a hang.

  `timeout` is in milliseconds; defaults to #{@default_timeout_ms} ms.
  """
  @spec result(t(), non_neg_integer()) ::
          {:ok, Wire.durable_promise()} | {:error, term()}
  def result(%__MODULE__{} = handle, timeout \\ @default_timeout_ms) do
    parent = self()
    ref = make_ref()

    poll_pid =
      spawn_link(fn ->
        outcome = poll_loop(handle.client, handle.promise_id, @poll_initial_ms)
        send(parent, {ref, :poll, outcome})
      end)

    listener_pid =
      spawn_link(fn ->
        outcome = listener_path(handle.client, handle.promise_id)
        send(parent, {ref, :listener, outcome})
      end)

    deadline = System.monotonic_time(:millisecond) + timeout
    result = await_result(ref, deadline, nil)

    Process.unlink(poll_pid)
    Process.unlink(listener_pid)
    Process.exit(poll_pid, :kill)
    Process.exit(listener_pid, :kill)
    flush_ref(ref)

    result
  end

  defp await_result(ref, deadline, first_error) do
    remaining = max(deadline - System.monotonic_time(:millisecond), 0)

    receive do
      {^ref, _source, {:ok, promise}} ->
        {:ok, promise}

      {^ref, :listener, {:error, _reason}} ->
        await_result(ref, deadline, first_error)

      {^ref, _source, {:error, _reason} = error} ->
        await_result(ref, deadline, first_error || error)
    after
      remaining ->
        first_error || {:error, :timeout}
    end
  end

  @doc """
  Wait for a promise and return a machine-readable application outcome.

  Resolved values are decoded with the SDK codec. Interrupted effects return
  `InterruptedError` with the promise ID. An ordinary rejected promise returns
  `ChildRejectedError` with the promise ID, state `"rejected"`, and decoded
  reason. Server expiry, cancellation, and unknown states remain
  distinguishable tagged tuples. The local wait timeout is `{:error, :timeout}`
  and does not describe the server state.
  """
  @spec result_value(t(), non_neg_integer()) ::
          {:ok, term()}
          | {:error, %InterruptedError{}}
          | {:error, %ChildRejectedError{}}
          | {:error, {:timed_out, String.t(), term()}}
          | {:error, {:canceled, term()}}
          | {:error, {:rejected, term()}}
          | {:error, :timeout}
  def result_value(%__MODULE__{} = handle, timeout \\ @default_timeout_ms) do
    case result(handle, timeout) do
      {:error, :timeout} ->
        {:error, :timeout}

      {:ok, %{state: "resolved", value: value}} ->
        {:ok, decode_value(handle, handle.promise_id, value, "resolved")}

      {:ok, %{state: "rejected", id: id, value: value} = promise} ->
        if Journal.interrupted?(promise) do
          {:error, %InterruptedError{child_id: id}}
        else
          reason = decode_value(handle, id, value, "rejected")

          {:error,
           %ChildRejectedError{
             child_id: id,
             state: "rejected",
             reason: reason,
             summary: child_error_summary(handle, reason)
           }}
        end

      {:ok, %{state: "rejected_timedout", id: id, value: value}} ->
        {:error, {:timed_out, id, decode_value(handle, id, value, "rejected_timedout")}}

      {:ok, %{state: "rejected_canceled", value: value}} ->
        {:error, {:canceled, decode_value(handle, handle.promise_id, value, "rejected_canceled")}}

      {:ok, promise} ->
        {:error, {:rejected, promise}}
    end
  end

  defp decode_value(handle, id, value, outcome) do
    if not is_nil(handle.client.payload_protection) and
         Wire.lifecycle_settlement?(outcome, value) do
      nil
    else
      Codec.decode(
        value,
        Codec.context_opts(handle.client,
          promise_id: id,
          field: :value,
          outcome: outcome
        )
      )
    end
  end

  defp child_error_summary(%__MODULE__{client: client}, reason) do
    if client.payload_protection, do: ChildRejectedError.summary(reason), else: nil
  end

  defp flush_ref(ref) do
    receive do
      {^ref, _, _} -> flush_ref(ref)
    after
      0 -> :ok
    end
  end

  defp poll_loop(client, promise_id, delay) do
    case Client.get_promise(client, promise_id) do
      {:ok, promise} ->
        if Wire.settled?(promise) do
          {:ok, promise}
        else
          Process.sleep(delay)
          next_delay = min(round(delay * @poll_backoff_factor), @poll_max_ms)
          poll_loop(client, promise_id, next_delay)
        end

      {:error, _} = err ->
        err
    end
  end

  defp listener_path(%{lazy_nats: nil}, _promise_id), do: :never_settle

  defp listener_path(client, promise_id) do
    inbox = listener_inbox(client, promise_id)
    nats_inbox = "nats://" <> inbox

    subscribe_result = LazyNats.subscribe(client.lazy_nats, inbox)

    case subscribe_result do
      {:error, _} ->
        :never_settle

      {:ok, _sid} ->
        case Client.register_listener(client, promise_id, nats_inbox) do
          {:ok, promise} when promise != nil ->
            if Wire.settled?(promise) do
              {:ok, promise}
            else
              wait_for_push(inbox)
            end

          {:ok, _} ->
            wait_for_push(inbox)

          {:error, _} = err ->
            err
        end
    end
  end

  defp listener_inbox(client, promise_id) do
    digest =
      :crypto.hash(
        :sha256,
        :erlang.term_to_binary({client.origin, client.lazy_nats, promise_id})
      )
      |> Base.url_encode64(padding: false)

    "_INBOX.durable_nats.#{digest}"
  end

  defp wait_for_push(inbox) do
    receive do
      {:msg, %{subject: ^inbox, body: body}} ->
        case Jason.decode(body) do
          {:ok, msg} ->
            promise_raw = get_in(msg, ["data", "promise"])

            case Wire.normalize_promise(promise_raw) do
              nil ->
                wait_for_push(inbox)

              promise ->
                if Wire.settled?(promise) do
                  {:ok, promise}
                else
                  wait_for_push(inbox)
                end
            end

          {:error, _} ->
            wait_for_push(inbox)
        end
    after
      30_000 ->
        :never_settle
    end
  end
end
