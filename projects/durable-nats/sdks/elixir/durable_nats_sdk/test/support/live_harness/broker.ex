defmodule DurableNats.LiveHarness.Broker.Credentials do
  @moduledoc false
  @derive {Inspect, only: [:user]}
  defstruct [:user, :password, :token]
end

defmodule DurableNats.LiveHarness.Broker do
  @moduledoc false

  alias DurableNats.LiveHarness.Broker.Credentials
  alias DurableNats.LiveHarness.IsolationError
  alias DurableNats.LiveHarness.PrerequisiteError
  alias DurableNats.LiveHarness.Runtime

  @engine_streams ["WORKFLOW", "KV_WORKFLOW_STATE"]
  @engine_subject_prefixes ["workflow.requests.", "workflow.timeouts."]
  @engine_consumer_prefix "workflow-consumer-"
  @snapshot_stream_limit 64
  @snapshot_consumer_limit 256
  @snapshot_message_limit 10_000
  @state_fields [
    "messages",
    "bytes",
    "first_seq",
    "last_seq",
    "consumer_count",
    "num_subjects",
    "num_deleted"
  ]

  defstruct [:socket, :buffer, :inbox]

  def engine_streams, do: @engine_streams
  def engine_consumer_prefix, do: @engine_consumer_prefix
  def snapshot_stream_limit, do: @snapshot_stream_limit
  def snapshot_consumer_limit, do: @snapshot_consumer_limit
  def snapshot_message_limit, do: @snapshot_message_limit

  def load_credentials(url, path) when path in [nil, ""] do
    case URI.parse(url).userinfo do
      nil ->
        {nil, "anonymous"}

      userinfo ->
        {user, password} = split_userinfo(userinfo)
        {%Credentials{user: user, password: password}, "url"}
    end
  end

  def load_credentials(_url, path) do
    contents =
      case File.read(path) do
        {:ok, contents} ->
          contents

        {:error, _} ->
          raise PrerequisiteError,
            reason: "credentials file unreadable: DURABLE_NATS_LIVE_NATS_CREDS"
      end

    data =
      case Jason.decode(contents) do
        {:ok, data} when is_map(data) ->
          data

        _ ->
          raise PrerequisiteError,
            reason: "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS"
      end

    token = data["token"]
    user = data["user"]
    password = data["password"]

    valid_string_or_nil = fn value -> is_nil(value) or is_binary(value) end

    if not valid_string_or_nil.(token) or not valid_string_or_nil.(user) or
         not valid_string_or_nil.(password) or (is_nil(token) and is_nil(user)) do
      raise PrerequisiteError,
        reason: "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS"
    end

    {%Credentials{user: user, password: password, token: token}, "file"}
  end

  defp split_userinfo(userinfo) do
    case String.split(userinfo, ":", parts: 2) do
      [user, password] -> {URI.decode(user), URI.decode(password)}
      [user] -> {URI.decode(user), ""}
    end
  end

  def redact_url(url) do
    uri = URI.parse(url)

    if uri.userinfo do
      URI.to_string(%{uri | userinfo: nil})
    else
      url
    end
  end

  def connect(url, credentials, %Runtime{} = runtime) do
    uri = URI.parse(url)
    host = uri.host || "127.0.0.1"
    port = uri.port || 4222

    case :gen_tcp.connect(
           String.to_charlist(host),
           port,
           [
             :binary,
             packet: :raw,
             active: false,
             nodelay: true
           ],
           3_000
         ) do
      {:ok, socket} ->
        conn = %__MODULE__{socket: socket, buffer: "", inbox: inbox(runtime)}

        with {:ok, conn} <- expect_info(conn),
             :ok <- send_connect(conn, credentials),
             {:ok, conn} <- await_pong(conn),
             :ok <- send_subscribe(conn),
             {:ok, conn} <- await_pong(conn) do
          {:ok, conn}
        else
          {:error, reason} ->
            :gen_tcp.close(socket)
            {:error, reason}
        end

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp inbox(%Runtime{} = runtime) do
    suffix = runtime |> Runtime.random_bytes(12) |> Base.encode16(case: :lower)
    "_INBOX.durable_elixir_#{suffix}"
  end

  defp expect_info(conn) do
    case read_line(conn, 5_000) do
      {:ok, "INFO " <> _info, conn} -> {:ok, conn}
      {:ok, _line, conn} -> {:ok, conn}
      {:error, reason} -> {:error, reason}
    end
  end

  defp send_connect(conn, credentials) do
    connect = connect_options(credentials)
    :gen_tcp.send(conn.socket, ["CONNECT ", Jason.encode!(connect), "\r\nPING\r\n"])
  end

  def connect_options(credentials) do
    %{
      "verbose" => false,
      "pedantic" => false,
      "tls_required" => false,
      "name" => "durable-elixir-live-harness",
      "lang" => "elixir",
      "version" => "1",
      "protocol" => 1,
      "echo" => false
    }
    |> put_credentials(credentials)
  end

  defp put_credentials(connect, nil), do: connect

  defp put_credentials(connect, %Credentials{token: token}) when is_binary(token) do
    Map.put(connect, "auth_token", token)
  end

  defp put_credentials(connect, %Credentials{} = credentials) do
    connect
    |> Map.put("user", credentials.user || "")
    |> Map.put("pass", credentials.password || "")
  end

  defp send_subscribe(conn) do
    :gen_tcp.send(conn.socket, ["SUB ", conn.inbox, " 1\r\nPING\r\n"])
  end

  defp await_pong(conn) do
    case read_event(conn, 5_000) do
      {:ok, :pong, conn} -> {:ok, conn}
      {:ok, {:msg, _payload}, conn} -> await_pong(conn)
      {:error, reason} -> {:error, reason}
    end
  end

  defp read_event(conn, timeout) do
    case read_line(conn, timeout) do
      {:ok, line, conn} ->
        parts = String.split(line, " ", trim: true)
        handle_event(conn, parts, timeout)

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp handle_event(conn, ["PING"], timeout) do
    with :ok <- :gen_tcp.send(conn.socket, "PONG\r\n") do
      read_event(conn, timeout)
    end
  end

  defp handle_event(conn, ["PONG"], _timeout), do: {:ok, :pong, conn}
  defp handle_event(conn, ["+OK"], timeout), do: read_event(conn, timeout)
  defp handle_event(conn, ["INFO" | _], timeout), do: read_event(conn, timeout)
  defp handle_event(conn, [], timeout), do: read_event(conn, timeout)

  defp handle_event(_conn, ["-ERR" | reason], _timeout) do
    {:error, {:nats_error, Enum.join(reason, " ")}}
  end

  defp handle_event(conn, ["MSG" | _] = parts, timeout) do
    with {:ok, size} <- parse_size(List.last(parts)),
         {:ok, payload, conn} <- read_payload(conn, size, timeout) do
      {:ok, {:msg, payload}, conn}
    else
      :error -> {:error, :malformed_message}
      {:error, reason} -> {:error, reason}
    end
  end

  defp handle_event(conn, ["HMSG" | _] = parts, timeout) do
    with [total_text, headers_text] <- Enum.take(parts, -2),
         {:ok, total} <- parse_size(total_text),
         {:ok, header_bytes} <- parse_size(headers_text),
         true <- total >= header_bytes,
         {:ok, data, conn} <- read_payload(conn, total, timeout) do
      headers = binary_part(data, 0, header_bytes)
      payload = binary_part(data, header_bytes, total - header_bytes)

      case header_value(headers, "Status") do
        status when is_binary(status) and status >= "400" ->
          {:error, {:nats_status, status, header_value(headers, "Description")}}

        _ ->
          {:ok, {:msg, payload}, conn}
      end
    else
      _ -> {:error, :malformed_message}
    end
  end

  defp handle_event(_conn, _parts, _timeout), do: {:error, :unknown_protocol_line}

  defp parse_size(text) do
    case Integer.parse(text || "") do
      {size, ""} when size >= 0 -> {:ok, size}
      _ -> :error
    end
  end

  defp header_value(headers, name) do
    prefix = String.downcase(name) <> ":"

    headers
    |> String.split("\r\n")
    |> Enum.find_value(fn line ->
      case String.split(line, ":", parts: 2) do
        [key, value] ->
          if String.downcase(String.trim(key)) == String.trim_trailing(prefix, ":") do
            String.trim(value)
          end

        _ ->
          nil
      end
    end)
  end

  defp read_payload(conn, size, timeout) do
    case read_bytes(conn, size + 2, timeout) do
      {:ok, data, conn} -> {:ok, binary_part(data, 0, size), conn}
      {:error, reason} -> {:error, reason}
    end
  end

  defp read_line(conn, timeout) do
    case :binary.match(conn.buffer, "\r\n") do
      {position, 2} ->
        line = binary_part(conn.buffer, 0, position)
        rest_start = position + 2
        rest = binary_part(conn.buffer, rest_start, byte_size(conn.buffer) - rest_start)
        {:ok, line, %{conn | buffer: rest}}

      :nomatch ->
        case :gen_tcp.recv(conn.socket, 0, timeout) do
          {:ok, data} -> read_line(%{conn | buffer: conn.buffer <> data}, timeout)
          {:error, reason} -> {:error, reason}
        end
    end
  end

  defp read_bytes(conn, count, timeout) do
    if byte_size(conn.buffer) >= count do
      data = binary_part(conn.buffer, 0, count)
      rest = binary_part(conn.buffer, count, byte_size(conn.buffer) - count)
      {:ok, data, %{conn | buffer: rest}}
    else
      case :gen_tcp.recv(conn.socket, 0, timeout) do
        {:ok, data} -> read_bytes(%{conn | buffer: conn.buffer <> data}, count, timeout)
        {:error, reason} -> {:error, reason}
      end
    end
  end

  def with_connection(url, credentials, %Runtime{} = runtime, fun) do
    case connect(url, credentials, runtime) do
      {:ok, conn} ->
        try do
          {result, _conn} = fun.(conn)
          {:ok, result}
        after
          :gen_tcp.close(conn.socket)
        end

      {:error, reason} ->
        {:error, reason}
    end
  end

  def request_json!(conn, subject, payload) do
    body = Jason.encode!(payload)

    case :gen_tcp.send(conn.socket, [
           "PUB ",
           subject,
           " ",
           conn.inbox,
           " ",
           Integer.to_string(byte_size(body)),
           "\r\n",
           body,
           "\r\n"
         ]) do
      :ok ->
        case read_event(conn, 5_000) do
          {:ok, {:msg, response}, conn} ->
            case Jason.decode(response) do
              {:ok, decoded} when is_map(decoded) -> {decoded, conn}
              _ -> raise IsolationError, reason: "broker returned an invalid response"
            end

          {:error, reason} ->
            raise IsolationError,
              reason: "broker request failed: #{inspect(reason)}"
        end

      {:error, reason} ->
        raise IsolationError,
          reason: "broker request failed: #{inspect(reason)}"
    end
  end

  def snapshot_result(url, credentials, %Runtime{} = runtime) do
    case connect(url, credentials, runtime) do
      {:ok, conn} ->
        try do
          {snapshot, _conn} = snapshot_conn(conn)
          {:ok, snapshot}
        rescue
          error -> {:error, {:inspect, Exception.message(error)}}
        after
          :gen_tcp.close(conn.socket)
        end

      {:error, reason} ->
        {:error, {:connect, reason}}
    end
  end

  def snapshot!(url, credentials, %Runtime{} = runtime) do
    case snapshot_result(url, credentials, runtime) do
      {:ok, snapshot} -> snapshot
      {:error, {:connect, _reason}} -> raise IsolationError, reason: "broker snapshot failed"
      {:error, {:inspect, reason}} -> raise IsolationError, reason: reason
    end
  end

  defp snapshot_conn(conn) do
    {streams, conn} = list_stream_names(conn)

    {entries, _consumer_total, _message_total, conn} =
      Enum.reduce(streams, {%{}, 0, 0, conn}, fn name,
                                                 {entries, consumer_total, message_total, conn} ->
        {info, conn} = request_json!(conn, "$JS.API.STREAM.INFO.#{name}", %{})

        if info["error"] do
          raise IsolationError, reason: "broker stream inspection failed"
        end

        config = info["config"] || %{}
        state = info["state"] || %{}
        {consumers, consumer_total, conn} = consumer_entries(conn, name, consumer_total)
        {messages, message_total} = stream_messages(conn, name, state, message_total)

        entry = %{
          "config" => config,
          "state" => Map.new(@state_fields, fn field -> {field, state[field]} end),
          "consumers" => consumers,
          "messages" => messages
        }

        {Map.put(entries, name, entry), consumer_total, message_total, conn}
      end)

    {%{"streams" => entries}, conn}
  end

  defp consumer_entries(conn, stream, consumer_total) do
    {names, conn} = list_consumer_names(conn, stream)
    new_total = consumer_total + length(names)

    if new_total > @snapshot_consumer_limit do
      raise IsolationError, reason: "broker state too large to snapshot"
    end

    {entries, conn} =
      Enum.reduce(names, {%{}, conn}, fn name, {entries, conn} ->
        {info, conn} = request_json!(conn, "$JS.API.CONSUMER.INFO.#{stream}.#{name}", %{})

        if info["error"] do
          raise IsolationError, reason: "broker consumer inspection failed"
        end

        {Map.put(entries, name, %{"config" => info["config"] || %{}}), conn}
      end)

    {entries, new_total, conn}
  end

  defp stream_messages(conn, stream, state, message_total) do
    first = state["first_seq"] || 0
    last = state["last_seq"] || 0
    span = message_span!(state, message_total)

    {messages, _conn} =
      if span == 0 do
        {[], conn}
      else
        Enum.reduce(first..last//1, {[], conn}, fn seq, {messages, conn} ->
          {response, conn} =
            request_json!(conn, "$JS.API.STREAM.MSG.GET.#{stream}", %{"seq" => seq})

          case response do
            %{"error" => _} -> {messages, conn}
            %{"message" => message} when is_map(message) -> {[message | messages], conn}
            _ -> {messages, conn}
          end
        end)
      end

    {Enum.reverse(messages), message_total + span}
  end

  defp list_stream_names(conn, offset \\ 0, names \\ []) do
    payload = if offset == 0, do: %{}, else: %{"offset" => offset}
    {response, conn} = request_json!(conn, "$JS.API.STREAM.NAMES", payload)

    if response["error"] do
      raise IsolationError, reason: "broker stream inventory failed"
    end

    batch = response["streams"] || []
    total = response["total"] || length(names) + length(batch)
    combined = names ++ batch

    :ok = ensure_stream_bound!(total, length(combined))

    if batch == [] or length(combined) >= total do
      {Enum.sort(combined), conn}
    else
      list_stream_names(conn, length(combined), combined)
    end
  end

  defp list_consumer_names(conn, stream) do
    {response, conn} = request_json!(conn, "$JS.API.CONSUMER.NAMES.#{stream}", %{})

    if response["error"] do
      raise IsolationError, reason: "broker consumer inventory failed"
    end

    names = response["consumers"] || []
    total = response["total"] || length(names)

    :ok = ensure_consumer_bound!(max(total, length(names)))

    {Enum.sort(names), conn}
  end

  def ready?(url, credentials, %Runtime{} = runtime) do
    case with_connection(url, credentials, runtime, fn conn ->
           {names, conn} = list_stream_names(conn)
           {names, conn}
         end) do
      {:ok, _names} -> true
      {:error, _reason} -> false
    end
  rescue
    _ -> false
  end

  def wait_until_ready(url, credentials, %Runtime{} = runtime, timeout_ms) do
    case Runtime.wait_until(runtime, timeout_ms, fn -> ready?(url, credentials, runtime) end) do
      :ok -> :ok
      :timeout -> {:error, :timeout}
    end
  end

  def engine_resources(snapshot) do
    snapshot
    |> Map.get("streams", %{})
    |> Enum.sort()
    |> Enum.flat_map(fn {name, stream} ->
      found =
        if name in @engine_streams do
          ["stream #{name}"]
        else
          []
        end

      subjects = get_in(stream, ["config", "subjects"]) || []

      found =
        if Enum.any?(subjects, &String.starts_with?(&1, @engine_subject_prefixes)) do
          ["subjects on stream #{name}" | found]
        else
          found
        end

      consumers = stream |> Map.get("consumers", %{}) |> Map.keys() |> Enum.sort()

      found ++
        for consumer <- consumers,
            String.starts_with?(consumer, @engine_consumer_prefix),
            do: "consumer #{consumer} on stream #{name}"
    end)
  end

  def ensure_stream_bound!(total, count) do
    if total > @snapshot_stream_limit or count > @snapshot_stream_limit do
      raise IsolationError, reason: "broker state too large to snapshot"
    end

    :ok
  end

  def ensure_consumer_bound!(total) do
    if total > @snapshot_consumer_limit do
      raise IsolationError, reason: "broker state too large to snapshot"
    end

    :ok
  end

  def message_span!(state, message_total) do
    count = state["messages"] || 0
    first = state["first_seq"] || 0
    last = state["last_seq"] || 0
    span = if count > 0 and last >= first, do: last - first + 1, else: 0

    if span > @snapshot_message_limit or message_total + span > @snapshot_message_limit do
      raise IsolationError, reason: "broker state too large to snapshot"
    end

    span
  end

  def snapshot_diff(before_snapshot, after_snapshot) do
    before_names = before_snapshot |> Map.get("streams", %{}) |> Map.keys() |> MapSet.new()
    after_names = after_snapshot |> Map.get("streams", %{}) |> Map.keys() |> MapSet.new()

    added = after_names |> MapSet.difference(before_names) |> Enum.sort()
    removed = before_names |> MapSet.difference(after_names) |> Enum.sort()

    changes =
      if before_names != after_names do
        ["streams added=" <> Enum.join(added, ",") <> " removed=" <> Enum.join(removed, ",")]
      else
        []
      end

    changed =
      before_names
      |> MapSet.intersection(after_names)
      |> Enum.sort()
      |> Enum.filter(fn name ->
        get_in(before_snapshot, ["streams", name]) != get_in(after_snapshot, ["streams", name])
      end)
      |> Enum.map(fn name -> "stream #{name} changed" end)

    case changes ++ changed do
      [] -> "unknown change"
      parts -> Enum.join(parts, "; ")
    end
  end

  def created_resources(before_snapshot, after_snapshot) do
    before_streams = before_snapshot |> Map.get("streams", %{}) |> Map.keys()
    before_consumers = Map.get(before_snapshot, "streams", %{})

    streams =
      after_snapshot
      |> Map.get("streams", %{})
      |> Map.keys()
      |> Enum.filter(fn name -> name in @engine_streams and name not in before_streams end)
      |> Enum.sort()

    consumers =
      after_snapshot
      |> Map.get("streams", %{})
      |> Enum.sort()
      |> Enum.flat_map(fn {stream_name, stream} ->
        existing =
          before_consumers
          |> get_in([stream_name, "consumers"])
          |> case do
            nil -> []
            consumers -> Map.keys(consumers)
          end

        stream
        |> Map.get("consumers", %{})
        |> Map.keys()
        |> Enum.filter(fn consumer ->
          String.starts_with?(consumer, @engine_consumer_prefix) and consumer not in existing
        end)
        |> Enum.map(fn consumer -> %{"stream" => stream_name, "name" => consumer} end)
      end)
      |> Enum.sort_by(fn entry -> {entry["stream"], entry["name"]} end)

    {streams, consumers}
  end

  def stream_delete_owned?(name, before_streams) do
    name in @engine_streams and name not in before_streams
  end

  def consumer_delete_owned?(stream, consumer, before_streams, before_consumers) do
    is_binary(stream) and is_binary(consumer) and stream in before_streams and
      String.starts_with?(consumer, @engine_consumer_prefix) and
      not Map.has_key?(before_consumers, consumer)
  end

  def verify_engine_streams(snapshot) do
    names = snapshot |> Map.get("streams", %{}) |> Map.keys()
    missing = Enum.filter(@engine_streams, fn name -> name not in names end)
    {missing, names}
  end

  def probe_account!(url, credentials, marker, %Runtime{} = runtime) do
    case with_connection(url, credentials, runtime, fn conn ->
           created = %{
             "name" => marker,
             "subjects" => ["#{marker}.probe"],
             "storage" => "memory"
           }

           {response, conn} = request_json!(conn, "$JS.API.STREAM.CREATE.#{marker}", created)

           if response["error"] do
             raise PrerequisiteError,
               reason: "isolation not satisfiable: cannot create account probe"
           end

           try do
             anonymous_url = redact_url(url)

             case with_connection(anonymous_url, nil, runtime, fn anonymous ->
                    list_stream_names(anonymous)
                  end) do
               {:ok, names} ->
                 if marker not in names do
                   raise PrerequisiteError,
                     reason:
                       "isolation not satisfiable: engine would use a different broker account; map the broker's no_auth_user to the dedicated account"
                 end

               {:error, _reason} ->
                 raise PrerequisiteError,
                   reason:
                     "isolation not satisfiable: engine cannot connect without broker credentials; configure the broker's no_auth_user to map anonymous clients to the dedicated account"
             end
           after
             delete_stream!(url, credentials, marker, runtime)
           end

           {:ok, conn}
         end) do
      {:ok, :ok} ->
        :ok

      {:error, _reason} ->
        raise PrerequisiteError,
          reason: "isolation not satisfiable: cannot inspect broker account"
    end
  end

  def create_stream!(url, credentials, name, subjects, %Runtime{} = runtime) do
    payload = %{"name" => name, "subjects" => subjects}

    case with_connection(url, credentials, runtime, fn conn ->
           {response, conn} = request_json!(conn, "$JS.API.STREAM.CREATE.#{name}", payload)

           if response["error"] do
             raise IsolationError, reason: "failed to create stream #{name}"
           end

           {:ok, conn}
         end) do
      {:ok, :ok} -> :ok
      {:error, _reason} -> raise IsolationError, reason: "failed to create stream #{name}"
    end
  end

  def delete_stream!(url, credentials, name, %Runtime{} = runtime) do
    case with_connection(url, credentials, runtime, fn conn ->
           {response, conn} = request_json!(conn, "$JS.API.STREAM.DELETE.#{name}", %{})

           if request_failed?(response) do
             raise IsolationError, reason: "failed to remove run-created stream #{name}"
           end

           {:ok, conn}
         end) do
      {:ok, :ok} ->
        :ok

      {:error, _reason} ->
        raise IsolationError, reason: "failed to remove run-created stream #{name}"
    end
  end

  def delete_consumer!(url, credentials, stream, consumer, %Runtime{} = runtime) do
    case with_connection(url, credentials, runtime, fn conn ->
           {response, conn} =
             request_json!(conn, "$JS.API.CONSUMER.DELETE.#{stream}.#{consumer}", %{})

           if request_failed?(response) do
             raise IsolationError,
               reason: "failed to remove run-created consumer #{consumer}"
           end

           {:ok, conn}
         end) do
      {:ok, :ok} ->
        :ok

      {:error, _reason} ->
        raise IsolationError, reason: "failed to remove run-created consumer #{consumer}"
    end
  end

  def cleanup_created!(
        url,
        credentials,
        before_snapshot,
        created_streams,
        created_consumers,
        %Runtime{} = runtime
      ) do
    before_streams = before_snapshot |> Map.get("streams", %{}) |> Map.keys()
    before_consumers = Map.get(before_snapshot, "streams", %{})

    case with_connection(url, credentials, runtime, fn conn ->
           conn =
             Enum.reduce(created_streams, conn, fn name, conn ->
               if stream_delete_owned?(name, before_streams) do
                 {response, conn} = request_json!(conn, "$JS.API.STREAM.DELETE.#{name}", %{})

                 if request_failed?(response) and not not_found?(response, [10059]) do
                   raise IsolationError,
                     reason: "failed to remove run-created stream #{name}"
                 end

                 conn
               else
                 conn
               end
             end)

           conn =
             Enum.reduce(created_consumers, conn, fn entry, conn ->
               stream = entry["stream"]
               consumer = entry["name"]
               existing = get_in(before_consumers, [stream, "consumers"]) || %{}

               if consumer_delete_owned?(stream, consumer, before_streams, existing) do
                 {response, conn} =
                   request_json!(conn, "$JS.API.CONSUMER.DELETE.#{stream}.#{consumer}", %{})

                 if request_failed?(response) and not not_found?(response, [10014]) do
                   raise IsolationError,
                     reason: "failed to remove run-created consumer #{consumer}"
                 end

                 conn
               else
                 conn
               end
             end)

           snapshot_conn(conn)
         end) do
      {:ok, final_snapshot} -> final_snapshot
      {:error, _reason} -> raise IsolationError, reason: "broker cleanup failed"
    end
  end

  def request_failed?(response) do
    response["error"] != nil and response["success"] != true
  end

  def not_found?(response, codes) do
    case response["error"] do
      %{"err_code" => code} when is_integer(code) -> code in codes
      %{"code" => 404} -> true
      _ -> false
    end
  end
end
