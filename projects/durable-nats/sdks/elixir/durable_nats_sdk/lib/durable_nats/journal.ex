defmodule DurableNats.Journal do
  @moduledoc false

  alias DurableNats.{Client, Wire}

  @type t :: %{String.t() => Wire.durable_promise()}

  @page_limit 32

  @spec load(Client.t(), String.t()) :: {:ok, [Wire.durable_promise()]} | {:error, term()}
  def load(%Client{} = client, parent_id), do: probe(client, parent_id, 0, @page_limit, [])

  @spec probe_markers(Client.t(), String.t()) ::
          {:ok, non_neg_integer(), Wire.durable_promise() | nil} | {:error, term()}
  def probe_markers(%Client{} = client, promise_id) do
    probe_markers(client, "#{promise_id}/inflight", 0, nil)
  end

  @spec index([term()]) :: t()
  def index(promises) do
    Enum.reduce(promises, %{}, fn raw, acc ->
      case Wire.normalize_promise(raw) do
        %{id: id} = p when id != "" -> Map.put(acc, id, p)
        _ -> acc
      end
    end)
  end

  @spec size(t(), String.t()) :: non_neg_integer()
  def size(journal, parent_id), do: count(journal, parent_id, 0)

  @spec fn_identity(String.t()) :: String.t()
  def fn_identity(name), do: "workflow:fn=#{name}"

  @spec timer_identity() :: String.t()
  def timer_identity, do: "workflow:timer=true"

  @spec identity(Wire.durable_promise()) :: String.t() | nil
  def identity(%{tags: tags}) do
    cond do
      tags["workflow:timer"] == "true" -> timer_identity()
      is_binary(tags["workflow:fn"]) -> fn_identity(tags["workflow:fn"])
      true -> nil
    end
  end

  @spec args_digest(Wire.durable_promise()) :: String.t() | nil
  def args_digest(%{tags: tags}) do
    case tags["workflow:args"] do
      digest when is_binary(digest) -> digest
      _ -> nil
    end
  end

  @spec interrupted?(Wire.durable_promise()) :: boolean()
  def interrupted?(%{state: "rejected", value: %{headers: %{"workflow:error" => "interrupted"}}}),
    do: true

  def interrupted?(_), do: false

  defp count(journal, parent_id, n) do
    if Map.has_key?(journal, "#{parent_id}/#{n}"), do: count(journal, parent_id, n + 1), else: n
  end

  # Only a 404 ends the journal: byte limits and older engines can return short
  # pages before the end.
  defp probe(client, parent_id, n, limit, acc) do
    case Client.get_journal_page(client, "#{parent_id}/#{n}", limit) do
      {:ok, page} ->
        case append(page, parent_id, n, acc) do
          {:ok, next, acc} -> probe(client, parent_id, next, limit, acc)
          error -> error
        end

      {:error, {404, _, _}} ->
        {:ok, Enum.reverse(acc)}

      # Older Connect servers may reject the unknown request field.
      {:error, {400, _, _}} when limit != nil ->
        probe(client, parent_id, n, nil, acc)

      {:error, reason} ->
        {:error, reason}
    end
  end

  defp append([], _parent_id, n, acc), do: {:ok, n, acc}

  defp append([%{id: id, state: state} = promise | rest], parent_id, n, acc)
       when is_binary(state) and state != "" do
    if id == "#{parent_id}/#{n}",
      do: append(rest, parent_id, n + 1, [promise | acc]),
      else: {:error, {:malformed_reply, :nonconsecutive_journal}}
  end

  defp append(_page, _parent_id, _n, _acc),
    do: {:error, {:malformed_reply, :invalid_journal_entry}}

  defp probe_markers(client, prefix, n, last) do
    case Client.get_promise(client, "#{prefix}/#{n}") do
      {:ok, p} -> probe_markers(client, prefix, n + 1, p)
      {:error, {404, _, _}} -> {:ok, n, last}
      {:error, reason} -> {:error, reason}
    end
  end
end
