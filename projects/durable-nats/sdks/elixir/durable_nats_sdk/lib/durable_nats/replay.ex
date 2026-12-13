defmodule DurableNats.Replay.WriteAttemptError do
  @moduledoc "A write offered to the replay read-only transport."

  defexception [:operation]

  @type t :: %__MODULE__{operation: String.t()}

  @impl true
  def message(%{operation: operation}) do
    "replay attempted a write through the read-only transport: #{operation}"
  end
end

defmodule DurableNats.Replay.Corrupt do
  @moduledoc "A protected replay Value could not be authenticated or decoded."

  @enforce_keys [:type, :reason]
  defstruct [:type, :reason]

  @type t :: %__MODULE__{
          type: String.t(),
          reason: atom() | String.t()
        }
end

defmodule DurableNats.Replay.ReadOnly do
  @moduledoc """
  Network-level read-only wrapper used by replay.

  Only `promise.get` and `promise.search` reach the wrapped transport. Every
  other operation returns `DurableNats.Replay.WriteAttemptError` before the
  provider is called. An optional `:spy` function receives every request
  offered to the wrapper, including rejected writes.
  """

  alias DurableNats.Replay.WriteAttemptError

  @read_operations MapSet.new(["promise.get", "promise.search"])

  @spec wrap((String.t(), map() -> {:ok, map()} | {:error, term()}), keyword()) ::
          (String.t(), map() -> {:ok, map()} | {:error, term()})
  def wrap(provider, opts \\ []) when is_function(provider, 2) do
    spy = Keyword.get(opts, :spy)

    fn kind, data ->
      notify_spy(spy, kind, data)

      if read_operation?(kind) do
        provider.(kind, data)
      else
        {:error, %WriteAttemptError{operation: kind}}
      end
    end
  end

  @spec read_operation?(String.t()) :: boolean()
  def read_operation?(kind), do: MapSet.member?(@read_operations, kind)

  @spec read_operations() :: [String.t()]
  def read_operations, do: MapSet.to_list(@read_operations)

  defp notify_spy(nil, _kind, _data), do: :ok
  defp notify_spy(spy, kind, data) when is_function(spy, 2), do: spy.(kind, data)
  defp notify_spy(spy, kind, _data) when is_function(spy, 1), do: spy.(kind)
end

defmodule DurableNats.Replay do
  @moduledoc """
  Offline replay debugger.

  `replay/3` re-runs a stored execution with the code currently registered and
  checks every `DurableNats.Context` call against the journal. It only reads
  from the server: a call that would write (create a promise, settle a child,
  suspend) stops the replay.

  The report holds the calls made and exactly one outcome:

    * `{:completed, value, matches}` - the function returned; `matches` is
      whether `value` equals the stored root value, or `nil` when the root is
      not settled
    * `{:failed, exception, matches}` - the function raised; compared against a
      stored rejection
    * `{:diverged, %DurableNats.NondeterminismError{}}` - a call did not match
      the stored child, its arguments changed, or the function returned with
      stored children left unconsumed; the error `kind` tells them apart
    * `{:new_effect, call}` - the code made a call past the end of the journal
    * `{:frontier, child_id}` - the code reached a child that is still pending
    * `{:corrupt, %DurableNats.Replay.Corrupt{}}` - a protected stored Value
      could not be authenticated or decrypted
  """

  alias DurableNats.{
    Client,
    Codec,
    Context,
    Journal,
    NondeterminismError,
    Registry,
    SuspendError,
    Wire
  }

  defmodule Halt do
    @moduledoc false
    defexception [:reason]

    @impl true
    def message(%{reason: reason}), do: "replay stopped: #{inspect(reason)}"
  end

  defmodule PendingSummary do
    @moduledoc """
    Result of `DurableNats.Replay.replay_pending/4`.

    `reports` holds one `DurableNats.Replay.Report` per replayed run, `counts`
    maps each outcome (`:completed`, `:failed`, `:diverged`, `:new_effect`,
    `:frontier`, `:corrupt`) to how many runs ended in it. `truncated` is true
    when the limit stopped the scan before every pending run was seen, and
    `safe_to_deploy` is true only for a complete scan with no divergence, new
    effect, or corrupt protected Value.
    """

    @type t :: %__MODULE__{
            function: String.t(),
            reports: [DurableNats.Replay.Report.t()],
            counts: %{atom() => non_neg_integer()},
            safe_to_deploy: boolean(),
            truncated: boolean(),
            inventory_uncertain: boolean(),
            protected: boolean()
          }

    defstruct [
      :function,
      reports: [],
      counts: %{},
      safe_to_deploy: true,
      truncated: false,
      inventory_uncertain: false,
      protected: false
    ]
  end

  defmodule Report do
    @moduledoc "Result of a replay: the calls made and the single outcome."

    @type outcome ::
            {:completed, term(), boolean() | nil}
            | {:failed, Exception.t(), boolean() | nil}
            | {:diverged, Exception.t()}
            | {:new_effect, map()}
            | {:frontier, String.t()}
            | {:corrupt, DurableNats.Replay.Corrupt.t()}

    @type t :: %__MODULE__{
            root_id: String.t(),
            calls: [map()],
            outcome: outcome(),
            protected: boolean()
          }

    defstruct [:root_id, :outcome, calls: [], protected: false]
  end

  @type source :: Client.t() | (String.t(), map() -> {:ok, map()} | {:error, term()})

  @doc """
  Replays one root with the supplied registry.

  The transport is wrapped in `DurableNats.Replay.ReadOnly` before any read or
  workflow code runs. `:spy` may be a one- or two-arity function that observes
  every request offered to that wrapper.
  """
  @spec replay(source(), Registry.t(), String.t(), keyword()) ::
          {:ok, Report.t()} | {:error, term()}
  def replay(source, registry, root_id, opts \\ []) do
    client = to_client(source, Keyword.get(opts, :spy), opts)
    do_replay(client, registry, root_id)
  end

  defp do_replay(client, registry, root_id) do
    with :ok <- Registry.validate(registry),
         {:ok, root} <- Client.get_promise(client, root_id),
         {:ok, journal} <- Journal.load(client, root_id),
         name = root.tags["workflow:fn"] || root.tags["workflow:target"] || root.id,
         version = root.tags["workflow:fn-version"],
         {:ok, fun, _idempotent} <- fetch_function(registry, name, version) do
      run(client, root, journal, fun)
    end
  end

  @default_page_size 100
  @outcomes [:completed, :failed, :diverged, :new_effect, :frontier, :corrupt]

  @doc """
  Replays every pending root run of `function` against `registry`.

  Runs are listed with `promise.search` (state `pending`, tag `workflow:fn`
  equal to `function`), following cursors. A root is a result whose ID does not
  end in `/<digits>`: children are named `<parent>/<seq>`, and version,
  in-flight and recorded now/random promises are either named under their run
  or carry no matching `workflow:fn`. This SDK writes the same tags on roots and
  children, so the ID shape is the only distinguishing rule; a root whose own ID
  ends in `/<digits>` is skipped.

  Options are `:page_size` (default #{@default_page_size}), `:limit`, the
  maximum number of runs replayed, and `:spy`, a function that observes every
  request offered to the read-only wrapper. Nothing is written: only
  `promise.search` and `promise.get` are used.
  """
  @spec replay_pending(source(), Registry.t(), String.t(), keyword()) ::
          {:ok, PendingSummary.t()} | {:error, term()}
  def replay_pending(source, registry, function, opts \\ []) when is_binary(function) do
    client = to_client(source, Keyword.get(opts, :spy), opts)
    page_size = Keyword.get(opts, :page_size, @default_page_size)
    limit = Keyword.get(opts, :limit)

    with :ok <- Registry.validate(registry),
         {:ok, reports, truncated, inventory_uncertain} <-
           scan(client, registry, function, page_size, limit) do
      counts =
        Enum.reduce(reports, Map.new(@outcomes, &{&1, 0}), fn report, acc ->
          Map.update!(acc, outcome_type(report.outcome), &(&1 + 1))
        end)

      {:ok,
       %PendingSummary{
         function: function,
         reports: reports,
         counts: counts,
         safe_to_deploy:
           not truncated and not inventory_uncertain and counts.diverged == 0 and
             counts.new_effect == 0 and counts.corrupt == 0,
         truncated: truncated,
         inventory_uncertain: inventory_uncertain,
         protected: protected?(client)
       }}
    end
  end

  defp scan(client, registry, function, page_size, limit),
    do:
      scan(
        client,
        registry,
        function,
        page_size,
        limit,
        nil,
        [],
        false,
        MapSet.new(),
        nil,
        nil,
        nil,
        nil
      )

  defp scan(
         client,
         registry,
         function,
         page_size,
         limit,
         cursor,
         acc,
         inventory_uncertain,
         seen_ids,
         last_root_id,
         inventory_token,
         inventory_revision,
         inventory_count
       ) do
    data =
      %{"state" => "pending", "tags" => %{"workflow:fn" => function}, "limit" => page_size}
      |> then(&if cursor, do: Map.put(&1, "cursor", cursor), else: &1)
      |> then(&if inventory_token, do: Map.put(&1, "inventoryToken", inventory_token), else: &1)

    with {:ok, resp} <- Client.raw_request(client, "promise.search", data),
         roots = roots(resp),
         {page_uncertain, seen_ids, last_root_id} <-
           inventory_state(roots, seen_ids, last_root_id),
         {:ok, acc, stop} <- replay_page(client, registry, roots, limit, acc) do
      page_token = inventory_field(resp.data, :inventory_token, "inventoryToken")

      page_revision =
        inventory_integer(inventory_field(resp.data, :inventory_revision, "inventoryRevision"))

      page_count =
        inventory_integer(inventory_field(resp.data, :inventory_count, "inventoryCount"))

      page_complete = inventory_field(resp.data, :inventory_complete, "inventoryComplete")
      next_cursor = resp.data[:cursor]

      metadata_uncertain =
        not is_binary(page_token) or not is_integer(page_revision) or not is_integer(page_count) or
          not is_boolean(page_complete) or page_complete != is_nil(next_cursor) or
          (is_binary(inventory_token) and page_token != inventory_token) or
          (is_integer(inventory_revision) and page_revision != inventory_revision) or
          (is_integer(inventory_count) and page_count != inventory_count)

      inventory_uncertain =
        inventory_uncertain or page_uncertain or metadata_uncertain or
          (page_size > 0 and length(resp.data[:promises] || []) >= page_size and
             is_nil(next_cursor))

      inventory_token = if is_binary(page_token), do: page_token, else: nil
      inventory_revision = if is_integer(page_revision), do: page_revision, else: nil
      inventory_count = if is_integer(page_count), do: page_count, else: nil

      case {stop, next_cursor} do
        {:truncated, _} ->
          {:ok, Enum.reverse(acc), true, inventory_uncertain}

        {:cont, cursor} when is_binary(cursor) and cursor != "" ->
          scan(
            client,
            registry,
            function,
            page_size,
            limit,
            cursor,
            acc,
            inventory_uncertain,
            seen_ids,
            last_root_id,
            inventory_token,
            inventory_revision,
            inventory_count
          )

        _ ->
          {:ok, Enum.reverse(acc), false, inventory_uncertain}
      end
    end
  end

  defp inventory_field(data, atom_key, string_key),
    do: Map.get(data, atom_key, Map.get(data, string_key))

  defp inventory_integer(value) when is_integer(value), do: value

  defp inventory_integer(value) when is_binary(value) do
    case Integer.parse(value) do
      {integer, ""} -> integer
      _ -> nil
    end
  end

  defp inventory_integer(_value), do: nil

  defp inventory_state(roots, seen_ids, last_root_id) do
    Enum.reduce(roots, {false, seen_ids, last_root_id}, fn promise, {uncertain, seen, last} ->
      duplicate = MapSet.member?(seen, promise.id)
      out_of_order = is_binary(last) and promise.id <= last
      {uncertain or duplicate or out_of_order, MapSet.put(seen, promise.id), promise.id}
    end)
  end

  defp roots(resp) do
    (resp.data[:promises] || [])
    |> Enum.map(&Wire.normalize_promise/1)
    |> Enum.reject(&(is_nil(&1) or Regex.match?(~r{/\d+\z}, &1.id)))
  end

  defp replay_page(_client, _registry, [], _limit, acc), do: {:ok, acc, :cont}

  defp replay_page(client, registry, [promise | rest], limit, acc) do
    if limit != nil and length(acc) >= limit do
      {:ok, acc, :truncated}
    else
      case do_replay(client, registry, promise.id) do
        {:ok, report} -> replay_page(client, registry, rest, limit, [report | acc])
        {:error, _} = error -> error
      end
    end
  end

  defp outcome_type({:new_effect, _}), do: :new_effect
  defp outcome_type({type, _}), do: type
  defp outcome_type({type, _, _}), do: type

  defp to_client(source, spy, opts) do
    client =
      case source do
        %Client{} = client -> client
        transport when is_function(transport, 2) -> %Client{transport: transport}
      end

    client = apply_protection(client, opts)

    provider =
      case client.transport do
        transport when is_function(transport, 2) ->
          transport

        nil ->
          fn kind, data ->
            Client.raw_request(%{client | transport: nil}, kind, data)
          end
      end

    %{client | transport: DurableNats.Replay.ReadOnly.wrap(provider, spy: spy)}
  end

  defp apply_protection(client, opts) do
    protection =
      case Keyword.fetch(opts, :payload_protection) do
        {:ok, nil} -> nil
        {:ok, value} -> DurableNats.PayloadProtection.new(value)
        :error -> client.payload_protection
      end

    origin = Keyword.get(opts, :origin) || client.origin

    origin =
      cond do
        is_binary(origin) and origin != "" ->
          origin

        match?(%DurableNats.PayloadProtection{}, protection) ->
          case Map.keys(protection.origins) do
            [only] -> only
            _ -> origin
          end

        true ->
          origin
      end

    %{client | payload_protection: protection, origin: origin}
  end

  defp fetch_function(registry, name, version) do
    case Registry.fetch(registry, name, version) do
      :error -> {:error, {:function_not_found, name}}
      ok -> ok
    end
  end

  defp run(client, root, journal, fun) do
    {:ok, ctx} = Context.start_link(root.id, 0, journal, client, "", mode: :replay)

    case validate_root_tags(client, root) do
      {:error, exception} ->
        Agent.stop(ctx)
        protection_failure(client, root.id, [], exception, exception)

      :ok ->
        case Codec.decode_args_safe(
               root.param,
               Codec.context_opts(client, promise_id: root.id, field: :param)
             ) do
          {:error, exception} ->
            Agent.stop(ctx)
            protection_failure(client, root.id, [], exception, decode_error(exception))

          {:ok, args} ->
            run_with_args(client, root, fun, ctx, args)
        end
    end
  end

  defp validate_root_tags(client, root) do
    Codec.validate_tags(
      root.tags,
      Codec.context_opts(client, promise_id: root.id, field: :param)
    )

    :ok
  rescue
    exception -> {:error, exception}
  end

  defp decode_error(exception) do
    if match?(%DurableNats.KeyNotFound{}, exception) or
         match?(%DurableNats.AuthenticationFailed{}, exception) or
         match?(%DurableNats.UnsupportedEnvelope{}, exception) do
      exception
    else
      {:decode_error, exception}
    end
  end

  defp run_with_args(client, root, fun, ctx, args) do
    result =
      Task.async(fn ->
        try do
          check_consumed(ctx, {:done, fun.(ctx, args)})
        rescue
          e in Halt ->
            {:halt, e.reason}

          e in NondeterminismError ->
            {:diverged, e}

          e in DurableNats.TransientError ->
            {:transient, e}

          e in DurableNats.RequestError ->
            {:transient, e}

          e in SuspendError ->
            {:halt, {:frontier, e.child_id}}

          e ->
            if protected?(client) and protection_error?(e) do
              {:error, e}
            else
              check_consumed(ctx, {:error, e})
            end
        end
      end)
      |> Task.await(:infinity)

    calls = Context.calls(ctx)
    result = if e = Context.aborted(ctx), do: {:transient, e}, else: result
    Agent.stop(ctx)

    case result do
      {:transient, e} ->
        {:error, e.reason}

      {:error, e} ->
        if protected?(client) and protection_error?(e) do
          {:ok, corrupt_report(client, root.id, calls, e)}
        else
          finish_outcome(client, root, calls, result)
        end

      _ ->
        finish_outcome(client, root, calls, result)
    end
  end

  defp finish_outcome(client, root, calls, result) do
    case outcome(client, result, root) do
      {:corrupt, exception} ->
        {:ok, corrupt_report(client, root.id, calls, exception)}

      {:decode_error, exception} ->
        {:error, {:decode_error, exception}}

      replay_outcome ->
        {:ok,
         %Report{
           root_id: root.id,
           calls: calls,
           outcome: replay_outcome,
           protected: protected?(client)
         }}
    end
  end

  defp protection_failure(client, root_id, calls, exception, fallback) do
    if protected?(client) and protection_error?(exception) do
      {:ok, corrupt_report(client, root_id, calls, exception)}
    else
      {:error, fallback}
    end
  end

  defp corrupt_report(client, root_id, calls, exception) do
    %Report{
      root_id: root_id,
      calls: calls,
      outcome: {:corrupt, corrupt_error(exception)},
      protected: protected?(client)
    }
  end

  defp corrupt_error(exception) do
    module = exception.__struct__
    type = module |> Module.split() |> List.last()

    reason =
      case exception do
        %{reason: reason} when is_atom(reason) or is_binary(reason) -> reason
        _ -> :decode_failed
      end

    %DurableNats.Replay.Corrupt{type: type, reason: reason}
  end

  defp protected?(client), do: not is_nil(client.payload_protection)

  defp protection_error?(%DurableNats.KeyNotFound{}), do: true
  defp protection_error?(%DurableNats.AuthenticationFailed{}), do: true
  defp protection_error?(%DurableNats.UnsupportedEnvelope{}), do: true
  defp protection_error?(_exception), do: false

  defp check_consumed(ctx, result) do
    case Context.unconsumed(ctx) do
      nil -> result
      error -> {:diverged, error}
    end
  end

  defp outcome(client, {:done, value}, root) do
    case validate_root_settlement(client, root) do
      :ok ->
        {:ok, matches} = matches_resolved(client, root, value)
        {:completed, value, matches}

      {:corrupt, exception} ->
        {:corrupt, exception}
    end
  end

  defp outcome(client, {:error, e}, root) do
    case validate_root_settlement(client, root) do
      :ok ->
        {:ok, matches} = matches_rejected(client, root, e)
        {:failed, e, matches}

      {:corrupt, exception} ->
        {:corrupt, exception}
    end
  end

  defp outcome(_client, {:diverged, e}, _root), do: {:diverged, e}
  defp outcome(_client, {:halt, reason}, _root), do: reason

  defp validate_root_settlement(client, root) do
    cond do
      not protected?(client) ->
        :ok

      root.state in ["pending", "rejected_timedout", "rejected_canceled"] ->
        :ok

      true ->
        outcome = if root.state == "resolved", do: "resolved", else: "rejected"

        case Codec.decode_safe(
               root.value,
               Codec.context_opts(client,
                 promise_id: root.id,
                 field: :value,
                 outcome: outcome
               )
             ) do
          {:ok, _decoded} -> :ok
          {:error, exception} -> {:corrupt, exception}
        end
    end
  end

  defp matches_resolved(client, %{id: id, state: "resolved", value: stored}, value) do
    case Codec.decode_safe(
           stored,
           Codec.context_opts(client,
             promise_id: id,
             field: :value,
             outcome: "resolved"
           )
         ) do
      {:ok, decoded} -> {:ok, decoded == json_roundtrip(value)}
      {:error, _} -> {:ok, false}
    end
  end

  defp matches_resolved(_client, _root, _value), do: {:ok, nil}

  defp matches_rejected(_client, %{state: "pending"}, _e), do: {:ok, nil}
  defp matches_rejected(_client, %{state: "resolved"}, _e), do: {:ok, false}

  defp matches_rejected(_client, %{state: state}, _e)
       when state in ["rejected_timedout", "rejected_canceled"],
       do: {:ok, false}

  defp matches_rejected(client, %{id: id, value: stored}, e) do
    opts = Codec.context_opts(client, promise_id: id, field: :value, outcome: "rejected")

    case Codec.decode_safe(stored, opts) do
      {:ok, decoded} ->
        expected =
          if Codec.protected?(opts) do
            Codec.failure_object(e, opts)
          else
            Exception.message(e)
          end

        {:ok, decoded == json_roundtrip(expected)}

      {:error, _} ->
        {:ok, false}
    end
  end

  defp json_roundtrip(value) do
    value |> Jason.encode!() |> Jason.decode!()
  rescue
    _ -> value
  end
end

defimpl Inspect, for: DurableNats.Replay.Corrupt do
  def inspect(%{type: type, reason: reason}, _opts) do
    "#DurableNats.Replay.Corrupt<type: #{Kernel.inspect(type)}, reason: #{Kernel.inspect(reason)}>"
  end
end

defimpl String.Chars, for: DurableNats.Replay.Corrupt do
  def to_string(%{type: type, reason: reason}) do
    Jason.encode!(%{type: type, reason: reason})
  end
end

defimpl Jason.Encoder, for: DurableNats.Replay.Corrupt do
  def encode(%{type: type, reason: reason}, opts) do
    Jason.Encoder.encode(%{type: type, reason: reason}, opts)
  end
end

defmodule DurableNats.Replay.Export do
  @moduledoc false

  alias DurableNats.Replay.{Corrupt, PendingSummary, Report}

  @redacted %{redacted: true, reason: "protected"}

  def report(%Report{} = report, force_redacted \\ false) do
    redacted = force_redacted or report.protected

    %{
      root_id: report.root_id,
      calls: Enum.map(report.calls, &call(&1, redacted)),
      outcome: outcome(report.outcome, redacted),
      protected: redacted
    }
  end

  def summary(%PendingSummary{} = summary) do
    redacted = summary.protected

    %{
      function: summary.function,
      reports: Enum.map(summary.reports, &report(&1, redacted)),
      counts: summary.counts,
      safe_to_deploy: summary.safe_to_deploy,
      truncated: summary.truncated,
      inventory_uncertain: summary.inventory_uncertain,
      protected: redacted
    }
  end

  def json(value), do: value |> json_safe() |> Jason.encode!()

  def json_safe(value) when is_map(value) and not is_struct(value) do
    Map.new(value, fn {key, item} -> {json_key(key), json_safe(item)} end)
  end

  def json_safe(%_{} = value) do
    value |> Map.from_struct() |> json_safe()
  end

  def json_safe(value) when is_tuple(value) do
    value |> Tuple.to_list() |> Enum.map(&json_safe/1)
  end

  def json_safe(value) when is_list(value), do: Enum.map(value, &json_safe/1)

  def json_safe(value)
      when is_binary(value) or is_number(value) or is_boolean(value) or is_nil(value) or
             is_atom(value),
      do: value

  def json_safe(value), do: Kernel.inspect(value)

  defp json_key(key) when is_binary(key) or is_number(key) or is_atom(key), do: key
  defp json_key(key), do: Kernel.inspect(key)

  defp call(call, true), do: call |> safe_call() |> maybe_redact_outcome()
  defp call(call, false), do: json_safe(call)

  defp safe_call(call), do: Map.take(call, [:seq, :child_id, :kind, :name])

  defp maybe_redact_outcome(call) do
    if Map.has_key?(call, :outcome), do: Map.put(call, :outcome, @redacted), else: call
  end

  defp outcome({:completed, _value, matches}, true),
    do: %{type: "completed", value: @redacted, matches_stored: matches}

  defp outcome({:failed, _error, matches}, true),
    do: %{type: "failed", error: @redacted, matches_stored: matches}

  defp outcome({:diverged, error}, true),
    do: %{type: "diverged", error: stable_error(error)}

  defp outcome({:new_effect, call}, true), do: %{type: "new_effect", call: call(call, true)}
  defp outcome({:frontier, child_id}, _redacted), do: %{type: "frontier", child_id: child_id}

  defp outcome({:corrupt, %Corrupt{} = corrupt}, _redacted),
    do: %{type: "corrupt", error: %{type: corrupt.type, reason: corrupt.reason}}

  defp outcome({:completed, value, matches}, false),
    do: %{type: "completed", value: json_safe(value), matches_stored: matches}

  defp outcome({:failed, error, matches}, false),
    do: %{type: "failed", error: exception(error), matches_stored: matches}

  defp outcome({:diverged, error}, false),
    do: %{type: "diverged", error: exception(error)}

  defp outcome({:new_effect, call}, false), do: %{type: "new_effect", call: call(call, false)}

  defp outcome(other, _redacted), do: json_safe(other)

  defp stable_error(exception) do
    %{
      type: exception |> exception_type(),
      reason: exception |> exception_reason()
    }
  end

  defp exception(exception) when is_exception(exception) do
    %{type: exception_type(exception), message: Exception.message(exception)}
  end

  defp exception(other), do: json_safe(other)

  defp exception_type(exception) do
    exception.__struct__ |> Module.split() |> List.last()
  end

  defp exception_reason(%{reason: reason}) when is_atom(reason) or is_binary(reason), do: reason
  defp exception_reason(%{kind: kind}) when is_atom(kind) or is_binary(kind), do: kind
  defp exception_reason(_exception), do: "error"
end

defimpl Inspect, for: DurableNats.Replay.Report do
  def inspect(report, _opts) do
    report |> DurableNats.Replay.Export.report() |> Kernel.inspect()
  end
end

defimpl String.Chars, for: DurableNats.Replay.Report do
  def to_string(report),
    do: report |> DurableNats.Replay.Export.report() |> DurableNats.Replay.Export.json()
end

defimpl Jason.Encoder, for: DurableNats.Replay.Report do
  def encode(report, opts) do
    report
    |> DurableNats.Replay.Export.report()
    |> DurableNats.Replay.Export.json_safe()
    |> Jason.Encoder.encode(opts)
  end
end

defimpl Inspect, for: DurableNats.Replay.PendingSummary do
  def inspect(summary, _opts) do
    summary |> DurableNats.Replay.Export.summary() |> Kernel.inspect()
  end
end

defimpl String.Chars, for: DurableNats.Replay.PendingSummary do
  def to_string(summary) do
    summary |> DurableNats.Replay.Export.summary() |> DurableNats.Replay.Export.json()
  end
end

defimpl Jason.Encoder, for: DurableNats.Replay.PendingSummary do
  def encode(summary, opts) do
    summary
    |> DurableNats.Replay.Export.summary()
    |> DurableNats.Replay.Export.json_safe()
    |> Jason.Encoder.encode(opts)
  end
end
