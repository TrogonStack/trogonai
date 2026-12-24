defmodule DurableNats.LazyNats do
  @moduledoc false

  use GenServer

  @type t :: pid()
  @type ownership :: :owned | :external

  @doc """
  Start a lazy NATS connection holder.

  The Gnat connection is established on first use. A failed attempt is not
  cached: the next call will retry. The `nats_url` is included in error
  messages so callers can identify the bad address.

  An application-owned `connection` is monitored but never closed by this
  process. A connection created from `nats_url` is owned and is closed when
  this process stops.
  """
  @spec start_link(keyword()) :: GenServer.on_start()
  def start_link(opts) do
    case GenServer.start(__MODULE__, opts) do
      {:ok, pid} ->
        try do
          Process.link(pid)
          {:ok, pid}
        catch
          :exit, _reason -> {:error, :connection_closed}
        end

      other ->
        other
    end
  end

  @doc "Subscribe the calling process to a NATS subject, returning `{:ok, subscription_id}` or `{:error, reason}`."
  @spec subscribe(t(), String.t(), String.t() | nil) :: {:ok, term()} | {:error, term()}
  def subscribe(pid, subject, queue_group \\ nil) do
    GenServer.call(pid, {:subscribe, subject, queue_group})
  end

  @doc "Unsubscribe a subscription created by `subscribe/3`."
  @spec unsubscribe(t(), term()) :: :ok | {:error, term()}
  def unsubscribe(pid, subscription_id) do
    GenServer.call(pid, {:unsubscribe, subscription_id})
  end

  @doc false
  @spec resource_counts_for_test(t()) :: map()
  def resource_counts_for_test(pid) do
    GenServer.call(pid, :resource_counts_for_test)
  end

  @doc "Publish bytes to a NATS subject."
  @spec publish(t(), String.t(), binary(), keyword()) :: :ok | {:error, term()}
  def publish(pid, subject, payload, opts \\ []) do
    GenServer.call(pid, {:publish, subject, payload, opts})
  end

  @doc "Return the connected server's advertised `max_payload` in bytes."
  @spec max_payload(t()) :: {:ok, pos_integer()} | {:error, term()}
  def max_payload(pid) do
    case GenServer.call(pid, :max_payload) do
      {:ok, limit} when is_integer(limit) and limit > 0 -> {:ok, limit}
      {:ok, _other} -> {:error, :max_payload_unavailable}
      {:error, _reason} = error -> error
    end
  catch
    :exit, reason -> {:error, {:connection_closed, reason}}
  end

  @doc "Send a NATS request (publish + inbox reply) and return the reply payload."
  @spec request(t(), String.t(), binary(), timeout()) :: {:ok, binary()} | {:error, term()}
  def request(pid, subject, payload, timeout \\ 30_000) do
    GenServer.call(pid, {:request, subject, payload, timeout}, timeout + 1_000)
  end

  @doc "Stop the GenServer and drain the underlying Gnat connection if connected."
  @spec stop(t()) :: :ok
  def stop(pid) do
    try do
      GenServer.stop(pid)
    catch
      :exit, _reason -> :ok
    end
  end

  @impl GenServer
  def init(opts) do
    Process.flag(:trap_exit, true)
    nats_url = Keyword.fetch!(opts, :nats_url)
    connection = Keyword.get(opts, :connection)
    ownership = Keyword.get(opts, :ownership, if(connection, do: :external, else: :owned))

    state = %{
      nats_url: nats_url,
      conn: nil,
      conn_monitor: nil,
      ownership: ownership,
      connect_fun: Keyword.get(opts, :connect_fun, &Gnat.start_link/1),
      connection_pids: MapSet.new()
    }

    case connection do
      nil ->
        {:ok, state}

      pid when is_pid(pid) ->
        if Process.alive?(pid) do
          {:ok, put_connection(state, pid)}
        else
          {:stop, :connection_closed}
        end

      _other ->
        {:stop, {:invalid_connection, connection}}
    end
  end

  @impl GenServer
  def handle_call({:subscribe, subject, queue_group}, {subscriber, _tag}, state) do
    sub_opts =
      if queue_group do
        [queue_group: queue_group]
      else
        []
      end

    case with_connection(state, fn conn -> Gnat.sub(conn, subscriber, subject, sub_opts) end) do
      {:ok, result, new_state} -> {:reply, result, new_state}
      {:error, reason, new_state} -> {:reply, {:error, reason}, new_state}
    end
  end

  def handle_call({:publish, subject, payload, opts}, _from, state) do
    case with_connection(state, fn conn -> Gnat.pub(conn, subject, payload, opts) end) do
      {:ok, result, new_state} -> {:reply, result, new_state}
      {:error, reason, new_state} -> {:reply, {:error, reason}, new_state}
    end
  end

  def handle_call(:max_payload, _from, state) do
    case with_connection(state, fn conn -> Gnat.server_info(conn) end) do
      {:ok, %{max_payload: limit}, new_state} when is_integer(limit) and limit > 0 ->
        {:reply, {:ok, limit}, new_state}

      {:ok, _info, new_state} ->
        {:reply, {:error, :max_payload_unavailable}, new_state}

      {:error, reason, new_state} ->
        {:reply, {:error, reason}, new_state}
    end
  end

  def handle_call({:unsubscribe, subscription_id}, _from, state) do
    case state.conn do
      nil ->
        {:reply, :ok, state}

      conn ->
        result =
          try do
            Gnat.unsub(conn, subscription_id)
          catch
            :exit, _reason -> :ok
          end

        {:reply, result, state}
    end
  end

  def handle_call({:request, subject, payload, timeout}, _from, state) do
    request = fn conn -> Gnat.request(conn, subject, payload, receive_timeout: timeout) end

    case with_connection(state, request) do
      {:ok, {:ok, %{body: body}}, new_state} -> {:reply, {:ok, body}, new_state}
      {:ok, {:error, reason}, new_state} -> {:reply, {:error, reason}, new_state}
      {:error, reason, new_state} -> {:reply, {:error, reason}, new_state}
    end
  end

  def handle_call(:resource_counts_for_test, _from, state) do
    counts = %{
      holder: process_counts(self()),
      connected: is_pid(state.conn),
      connection_pids: MapSet.size(state.connection_pids),
      connection: connection_counts(state.conn)
    }

    {:reply, counts, state}
  end

  @impl GenServer
  def handle_info({:DOWN, ref, :process, pid, _reason}, %{conn_monitor: ref, conn: pid} = state) do
    state = clear_connection(state)

    state =
      if state.ownership == :external do
        forget_connection_pid(state, pid)
      else
        state
      end

    {:noreply, state}
  end

  def handle_info({:EXIT, pid, _reason}, %{conn: pid} = state) when is_pid(pid) do
    {:noreply, state |> clear_connection() |> forget_connection_pid(pid)}
  end

  def handle_info({:EXIT, pid, :normal}, state) do
    {:noreply, forget_connection_pid(state, pid)}
  end

  def handle_info({:EXIT, pid, reason}, state) do
    if MapSet.member?(state.connection_pids, pid) do
      {:noreply, forget_connection_pid(state, pid)}
    else
      {:stop, reason, state}
    end
  end

  def handle_info(_msg, state), do: {:noreply, state}

  defp process_counts(pid) do
    case Process.info(pid, [:monitors, :links, :message_queue_len]) do
      nil ->
        %{alive: false, monitors: 0, links: 0, message_queue_len: 0}

      info ->
        %{
          alive: true,
          monitors: length(info[:monitors]),
          links: length(info[:links]),
          message_queue_len: info[:message_queue_len]
        }
    end
  end

  defp connection_counts(nil) do
    %{receivers: 0, request_receivers: 0, ping_timers: 0}
  end

  defp connection_counts(pid) do
    case :sys.get_state(pid) do
      %{receivers: receivers, request_receivers: request_receivers} ->
        %{
          receivers: map_size(receivers),
          request_receivers: map_size(request_receivers),
          ping_timers: 1
        }

      _ ->
        %{receivers: 0, request_receivers: 0, ping_timers: 0}
    end
  catch
    _, _ -> %{receivers: 0, request_receivers: 0, ping_timers: 0}
  end

  @impl GenServer
  def terminate(_reason, %{conn: conn, ownership: :owned}) when not is_nil(conn) do
    try do
      Gnat.stop(conn)
    catch
      :exit, _reason -> :ok
    end

    :ok
  end

  def terminate(_reason, _state), do: :ok

  defp with_connection(state, fun) do
    case ensure_connected(state) do
      {:ok, conn, new_state} ->
        try do
          {:ok, fun.(conn), new_state}
        catch
          :exit, reason ->
            {:error, {:connection_closed, reason}, clear_connection(new_state)}
        end

      {:error, reason, new_state} ->
        {:error, reason, new_state}
    end
  end

  defp ensure_connected(%{conn: conn} = state) when is_pid(conn) do
    if Process.alive?(conn) do
      {:ok, conn, state}
    else
      state |> clear_connection() |> connect()
    end
  end

  defp ensure_connected(state), do: connect(state)

  defp connect(%{ownership: :external} = state), do: {:error, :connection_closed, state}

  defp connect(%{nats_url: nats_url, connect_fun: connect_fun} = state) do
    settings = parse_nats_url(nats_url)

    case connect_fun.(settings) do
      {:ok, conn} ->
        {:ok, conn, put_connection(state, conn)}

      {:error, reason} ->
        {:error, "NATS connection failed (#{nats_url}): #{inspect(reason)}", state}
    end
  end

  defp put_connection(state, conn) do
    state = clear_connection(state)

    %{
      state
      | conn: conn,
        conn_monitor: Process.monitor(conn),
        connection_pids: MapSet.put(state.connection_pids, conn)
    }
  end

  defp clear_connection(state) do
    if state.conn_monitor do
      Process.demonitor(state.conn_monitor, [:flush])
    end

    %{state | conn: nil, conn_monitor: nil}
  end

  defp forget_connection_pid(state, pid) do
    %{state | connection_pids: MapSet.delete(state.connection_pids, pid)}
  end

  defp parse_nats_url(url) do
    uri = URI.parse(url)
    host = uri.host || "localhost"
    port = uri.port || 4222

    settings = %{host: host, port: port}

    case {uri.userinfo, uri.userinfo && String.split(uri.userinfo, ":")} do
      {nil, _} ->
        settings

      {_, [user, pass]} ->
        Map.merge(settings, %{username: user, password: pass})

      {_, [user]} ->
        Map.put(settings, :username, user)
    end
  end
end
