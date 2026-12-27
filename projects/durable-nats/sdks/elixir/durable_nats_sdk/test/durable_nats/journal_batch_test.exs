defmodule DurableNats.JournalBatchTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Client, ConnectTransport, Journal, Local}

  defp promise(id), do: %{id: id, state: "pending", param: %{}, value: %{}, tags: %{}}

  defp ids(count), do: for(n <- 0..(count - 1), do: "root/#{n}")

  # Serves `count` journal entries, at most `page` per reply.
  defp engine(count, page, opts \\ []) do
    test = self()
    all = ids(count)

    fn "promise.get", %{"id" => id} = data ->
      send(test, {:get, id, data["journalLimit"]})

      cond do
        data["journalLimit"] && opts[:reject_limit] ->
          {:error, {400, "promise.get", "unknown field"}}

        index = Enum.find_index(all, &(&1 == id)) ->
          [first | tail] =
            all |> Enum.slice(index, min(page, data["journalLimit"] || 1)) |> Enum.map(&promise/1)

          reply = %{promise: first}
          reply = if tail == [], do: reply, else: Map.put(reply, :journal_tail, tail)
          {:ok, %{data: reply}}

        true ->
          {:error, {404, "promise.get", "not found"}}
      end
    end
  end

  defp load(transport), do: Journal.load(%Client{transport: transport}, "root")

  defp requests(acc \\ []) do
    receive do
      {:get, id, limit} -> requests([{id, limit} | acc])
    after
      0 -> Enum.reverse(acc)
    end
  end

  test "only a 404 ends the journal" do
    for {page, starts} <- [
          {32, [0, 32, 40]},
          {7, [0, 7, 14, 21, 28, 35, 40]},
          {1, Enum.to_list(0..40)}
        ] do
      assert {:ok, journal} = load(engine(40, page))
      assert Enum.map(journal, & &1.id) == ids(40)
      assert requests() == Enum.map(starts, &{"root/#{&1}", 32})
    end
  end

  test "an engine that rejects the limit is read one child at a time" do
    assert {:ok, journal} = load(engine(3, 32, reject_limit: true))
    assert length(journal) == 3

    assert requests() == [
             {"root/0", 32},
             {"root/0", nil},
             {"root/1", nil},
             {"root/2", nil},
             {"root/3", nil}
           ]
  end

  test "a malformed page is not a gap" do
    first = promise("root/0")

    replies = [
      %{promise: first, journal_tail: %{}},
      %{promise: first, journal_tail: nil},
      %{promise: first, journal_tail: [nil]},
      %{promise: first, journal_tail: [%{id: "root/1"}]},
      %{promise: first, journal_tail: [promise("root/2")]},
      %{promise: first, journal_tail: [promise("root/0")]},
      %{promise: first, journal_tail: [promise("root/01")]},
      %{promise: first, journal_tail: Enum.map(1..32, &promise("root/#{&1}"))},
      %{promise: promise("other/0")},
      %{}
    ]

    for reply <- replies do
      assert {:error, {:malformed_reply, _}} =
               load(fn "promise.get", _ -> {:ok, %{data: reply}} end),
             inspect(reply)
    end
  end

  test "Connect sends the limit and keeps every tail entry" do
    assert {:ok, body} =
             ConnectTransport.build_http_body_safe("promise.get", "o", %{
               "id" => "root/0",
               "journalLimit" => 32
             })

    assert body["journalLimit"] == 32

    wire = %{"id" => "root/0", "state" => "pending"}
    child = %{"id" => "root/1", "state" => "resolved", "createdAt" => "5"}
    reconstruct = &ConnectTransport.reconstruct_response("promise.get", "c", 200, &1)

    data = reconstruct.(%{"promise" => wire, "journalTail" => [child, nil]}).data
    assert [%{id: "root/1", createdAt: 5}, nil] = data.journal_tail

    assert reconstruct.(%{"promise" => wire, "journalTail" => "bad"}).data.journal_tail == "bad"
    refute Map.has_key?(reconstruct.(%{"promise" => wire}).data, :journal_tail)
  end

  test "reads pages over the Connect HTTP transport" do
    bodies = [
      {200,
       %{
         "promise" => %{"id" => "root/0", "state" => "pending"},
         "journalTail" => [%{"id" => "root/1", "state" => "pending"}]
       }},
      {404, %{"code" => "not_found", "message" => "not found"}}
    ]

    port = serve(bodies)
    client = %Client{http_url: "http://127.0.0.1:#{port}", origin: "o"}

    assert {:ok, [%{id: "root/0"}, %{id: "root/1"}]} = Journal.load(client, "root")
    assert_receive {:request, first}
    assert first =~ ~s("journalLimit":32)
    assert_receive {:request, second}
    assert second =~ ~s("id":"root/2")
  end

  test "the local backend bounds the page by count and gap" do
    {:ok, local} = Local.start_link()
    client = Local.client(local)

    for id <- ids(40) ++ ["gap/0", "gap/1", "gap/3"] do
      {:ok, _} =
        Local.request(local, "promise.create", %{
          "id" => id,
          "timeoutAt" => 9_000_000_000_000,
          "param" => %{},
          "tags" => %{}
        })
    end

    assert {:ok, page} = Client.get_journal_page(client, "root/0", 32)
    assert Enum.map(page, & &1.id) == ids(32)
    assert {:ok, [_, _]} = Client.get_journal_page(client, "gap/0", 32)
    assert {:ok, journal} = Journal.load(client, "root")
    assert length(journal) == 40
  end

  defp serve(replies) do
    test = self()
    {:ok, listener} = :gen_tcp.listen(0, [:binary, active: false, reuseaddr: true])
    {:ok, port} = :inet.port(listener)

    spawn_link(fn ->
      for {status, body} <- replies do
        {:ok, socket} = :gen_tcp.accept(listener)
        send(test, {:request, read_request(socket, "")})
        json = Jason.encode!(body)

        :gen_tcp.send(socket, [
          "HTTP/1.1 #{status} OK\r\ncontent-type: application/json\r\n",
          "content-length: #{byte_size(json)}\r\nconnection: close\r\n\r\n",
          json
        ])

        :gen_tcp.close(socket)
      end
    end)

    port
  end

  defp read_request(socket, acc) do
    with [headers, body] <- String.split(acc, "\r\n\r\n", parts: 2),
         [_, length] <- Regex.run(~r/content-length: (\d+)/i, headers),
         true <- byte_size(body) >= String.to_integer(length) do
      acc
    else
      _ ->
        {:ok, chunk} = :gen_tcp.recv(socket, 0, 5_000)
        read_request(socket, acc <> chunk)
    end
  end
end
