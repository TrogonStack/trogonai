defmodule DurableNats.Lint do
  @moduledoc """
  Static check for nondeterministic calls inside workflow bodies.

  A workflow body is found through the SDK's own idioms:

    * a function (`def`, `defp` or `fn`) whose first parameter is a variable
      that is passed as the context to `DurableNats.Context` calls
      (`run`, `sleep`, `version`, `now`, `random`, `uuid`)
    * a function referenced as a value of a registry map, either as `&name/2`
      for a function defined in the same file or as an inline `fn`, bare or
      wrapped in `{fun, options}`

  Inside those bodies the lint reports wall-clock and monotonic time, random
  numbers, UUID generation, environment variables, the filesystem, HTTP
  clients and sleeping outside the context. Each finding names the
  `DurableNats.Context` replacement.

  To opt a function out, set the module attribute before its definition:

      @durable_nats_allow_nondeterminism true
      def workflow(ctx, args) do
        ...
      end

  The attribute applies to the next `def` or `defp` only.
  """

  @context_functions [:run, :sleep, :version, :now, :random, :uuid]
  @opt_out :durable_nats_allow_nondeterminism

  @use_now "use DurableNats.Context.now(%{ctx})"
  @use_random "use DurableNats.Context.random(%{ctx})"
  @use_run "move it into a registered function and call it with DurableNats.Context.run(%{ctx}, name, args)"
  @use_sleep "use DurableNats.Context.sleep(%{ctx}, ms)"
  @use_uuid "use DurableNats.Context.uuid(%{ctx})"
  @use_env "read it outside the workflow and pass it as an argument, or read it in a function called with DurableNats.Context.run(%{ctx}, name, args)"
  @use_retry_attempt "it is retry attempt telemetry only; do not branch on it"

  @rules [
    {[:DateTime], [:utc_now], @use_now},
    {[:NaiveDateTime], [:utc_now, :local_now], @use_now},
    {[:Date], [:utc_today], @use_now},
    {[:Time], [:utc_now], @use_now},
    {[:System], [:system_time, :monotonic_time, :os_time], @use_now},
    {:os, [:system_time, :timestamp], @use_now},
    {:erlang, [:system_time, :monotonic_time, :timestamp, :unique_integer], @use_now},
    {:rand, :any, @use_random},
    {:crypto, [:strong_rand_bytes, :rand_uniform], @use_random},
    {[:Enum], [:random, :shuffle], @use_random},
    {[:Ecto, :UUID], [:generate, :bingenerate], @use_uuid},
    {[:UUID], :any, @use_uuid},
    {[:Uniq, :UUID], :any, @use_uuid},
    {:uuid, :any, @use_uuid},
    {[:System], [:get_env, :fetch_env, :fetch_env!, :put_env, :delete_env], @use_env},
    {[:DurableNats, :Context], [:retry_attempt], @use_retry_attempt},
    {[:Context], [:retry_attempt], @use_retry_attempt},
    {[:DurableNats, :Context], [:retry_attempt_scope], @use_retry_attempt},
    {[:Context], [:retry_attempt_scope], @use_retry_attempt},
    {[:File], :any, @use_run},
    {:file, :any, @use_run},
    {[:Req], :any, @use_run},
    {[:HTTPoison], :any, @use_run},
    {[:Finch], :any, @use_run},
    {[:Tesla], :any, @use_run},
    {:httpc, :any, @use_run},
    {[:Process], [:sleep], @use_sleep},
    {:timer, [:sleep], @use_sleep}
  ]

  @type finding :: %{
          file: String.t(),
          line: pos_integer(),
          call: String.t(),
          function: String.t(),
          replacement: String.t()
        }

  @doc """
  Lints every `.ex` and `.exs` file under the given files and directories.

  Returns the findings and the files that could not be parsed.
  """
  @spec check_paths([Path.t()]) :: %{
          findings: [finding()],
          errors: [{String.t(), String.t()}]
        }
  def check_paths(paths) do
    results =
      paths
      |> Enum.flat_map(&expand/1)
      |> Enum.uniq()
      |> Enum.map(&check_file/1)

    %{
      findings: for({:ok, found} <- results, f <- found, do: f),
      errors: for({:error, file, reason} <- results, do: {file, reason})
    }
  end

  @doc "Lints a single file."
  @spec check_file(Path.t()) :: {:ok, [finding()]} | {:error, String.t(), String.t()}
  def check_file(file) do
    case File.read(file) do
      {:ok, source} ->
        case check_string(source, file) do
          {:ok, _} = ok -> ok
          {:error, reason} -> {:error, file, reason}
        end

      {:error, reason} ->
        {:error, file, :file.format_error(reason) |> to_string()}
    end
  end

  @doc "Lints source text; `file` is only used to label findings."
  @spec check_string(String.t(), String.t()) :: {:ok, [finding()]} | {:error, String.t()}
  def check_string(source, file \\ "nofile") do
    case Code.string_to_quoted(source, file: file, columns: false) do
      {:ok, ast} ->
        findings =
          ast
          |> top_items()
          |> scan_items(registry_refs(ast), file)
          |> Enum.uniq_by(&{&1.line, &1.call})
          |> Enum.sort_by(& &1.line)

        {:ok, findings}

      {:error, {meta, message, token}} ->
        {:error, "#{line_of(meta)}: #{format_error(message)}#{token}"}
    end
  end

  @doc "Formats a finding as `file:line: message`."
  @spec format(finding()) :: String.t()
  def format(f) do
    "#{f.file}:#{f.line}: #{f.call} in #{f.function} is not replay safe: #{f.replacement}"
  end

  defp expand(path) do
    cond do
      File.dir?(path) -> Path.wildcard(Path.join(path, "**/*.{ex,exs}"))
      true -> [path]
    end
  end

  defp format_error({a, b}), do: "#{a}#{b}"
  defp format_error(message), do: to_string(message)

  defp line_of(meta) when is_list(meta), do: Keyword.get(meta, :line, 0)
  defp line_of(line) when is_integer(line), do: line
  defp line_of(_), do: 0

  defp top_items({:__block__, _, items}), do: items
  defp top_items(item), do: [item]

  defp registry_refs(ast) do
    {_, refs} =
      Macro.prewalk(ast, MapSet.new(), fn
        {:%{}, _, pairs} = node, acc when is_list(pairs) ->
          {node, Enum.reduce(pairs, acc, &collect_ref/2)}

        node, acc ->
          {node, acc}
      end)

    refs
  end

  defp collect_ref({key, value}, acc) when is_binary(key), do: ref_of(value, acc)
  defp collect_ref(_, acc), do: acc

  defp ref_of({value, opts}, acc) when is_list(opts), do: ref_of(value, acc)

  defp ref_of({:&, _, [{:/, _, [{name, _, ctx}, arity]}]}, acc)
       when is_atom(name) and is_atom(ctx) and is_integer(arity),
       do: MapSet.put(acc, {name, arity})

  defp ref_of(_, acc), do: acc

  defp scan_items(items, refs, file) do
    {findings, _allow} =
      Enum.reduce(items, {[], false}, fn item, {acc, allow} ->
        scan_item(item, refs, file, acc, allow)
      end)

    findings
  end

  defp scan_item({:defmodule, _, [_, [do: body]]}, refs, file, acc, _allow) do
    {acc ++ scan_items(top_items(body), refs, file), false}
  end

  defp scan_item({:@, _, [{@opt_out, _, [value]}]}, _refs, _file, acc, _allow) do
    {acc, value == true}
  end

  defp scan_item({kind, _, [head, body]}, refs, file, acc, allow) when kind in [:def, :defp] do
    {name, args} = split_head(head)
    body = body_of(body)

    found =
      cond do
        allow -> []
        true -> scan_definition(name, args, body, refs, file)
      end

    {acc ++ found, false}
  end

  defp scan_item(item, _refs, file, acc, allow) do
    found = if allow, do: [], else: scan_anonymous(item, file)
    {acc ++ found, allow}
  end

  defp scan_definition(name, args, body, refs, file) do
    var = context_var(args, body)
    registered = MapSet.member?(refs, {name, length(args)})

    if var || registered do
      hits(body, var || first_var(args) || "ctx", "#{name}/#{length(args)}", file)
    else
      scan_anonymous(body, file)
    end
  end

  defp split_head({:when, _, [head | _]}), do: split_head(head)
  defp split_head({name, _, args}) when is_atom(name) and is_list(args), do: {name, args}
  defp split_head({name, _, _}) when is_atom(name), do: {name, []}

  defp body_of(do: body), do: body
  defp body_of(opts) when is_list(opts), do: Keyword.get(opts, :do)
  defp body_of(other), do: other

  defp scan_anonymous(ast, file) do
    {_, acc} =
      Macro.prewalk(ast, [], fn
        {:%{}, _, pairs} = node, acc when is_list(pairs) ->
          {node, acc ++ registry_fns(pairs, file)}

        {:fn, _, clauses} = node, acc ->
          {node, acc ++ scan_clauses(clauses, file, false)}

        node, acc ->
          {node, acc}
      end)

    acc
  end

  defp registry_fns(pairs, file) do
    Enum.flat_map(pairs, fn
      {key, value} when is_binary(key) -> registry_fn(value, file)
      _ -> []
    end)
  end

  defp registry_fn({:fn, _, clauses}, file), do: scan_clauses(clauses, file, true)
  defp registry_fn({value, opts}, file) when is_list(opts), do: registry_fn(value, file)
  defp registry_fn(_, _file), do: []

  defp scan_clauses(clauses, file, registered) do
    Enum.flat_map(clauses, fn {:->, meta, [args, body]} ->
      args = unwrap_when(args)
      var = context_var(args, body)

      if var || (registered and length(args) == 2) do
        hits(
          body,
          var || first_var(args) || "ctx",
          "fn/#{length(args)} (line #{line_of(meta)})",
          file
        )
      else
        []
      end
    end)
  end

  defp unwrap_when([{:when, _, args}]), do: Enum.drop(args, -1)
  defp unwrap_when(args), do: args

  defp first_var([{name, _, ctx} | _]) when is_atom(name) and is_atom(ctx) and name != :_,
    do: Atom.to_string(name)

  defp first_var(_), do: nil

  defp context_var([{name, _, ctx} | _], body) when is_atom(name) and is_atom(ctx) do
    if uses_context?(body, name), do: Atom.to_string(name)
  end

  defp context_var(_, _), do: nil

  defp uses_context?(body, var) do
    {_, found} =
      Macro.prewalk(body, false, fn
        {{:., _, [mod, fun]}, _, [{^var, _, c} | _]} = node, _acc
        when is_atom(c) and fun in @context_functions ->
          {node, context_module?(mod)}

        {:|>, _, [{^var, _, c}, {{:., _, [mod, fun]}, _, _}]} = node, acc
        when is_atom(c) and fun in @context_functions ->
          {node, acc or context_module?(mod)}

        node, acc ->
          {node, acc}
      end)

    found
  end

  defp context_module?({:__aliases__, _, parts}), do: List.last(parts) == :Context
  defp context_module?(_), do: false

  defp hits(body, ctx, function, file) do
    {_, acc} =
      Macro.prewalk(body, [], fn
        {{:., _, [mod, fun]}, meta, args} = node, acc when is_atom(fun) and is_list(args) ->
          case match_rule(mod, fun) do
            nil ->
              {node, acc}

            {call, replacement} ->
              {node, [finding(file, meta, call, function, replacement, ctx) | acc]}
          end

        node, acc ->
          {node, acc}
      end)

    Enum.reverse(acc)
  end

  defp finding(file, meta, call, function, replacement, ctx) do
    %{
      file: file,
      line: line_of(meta),
      call: call,
      function: function,
      replacement: String.replace(replacement, "%{ctx}", ctx)
    }
  end

  defp match_rule(mod, fun) do
    target = module_key(mod)

    Enum.find_value(@rules, fn {rule_mod, funs, replacement} ->
      if rule_mod == target and (funs == :any or fun in funs),
        do: {"#{display(target)}.#{fun}", replacement}
    end)
  end

  defp module_key({:__aliases__, _, [:"Elixir" | parts]}), do: parts
  defp module_key({:__aliases__, _, parts}), do: parts
  defp module_key(atom) when is_atom(atom), do: atom
  defp module_key(_), do: nil

  defp display(parts) when is_list(parts), do: Enum.map_join(parts, ".", &Atom.to_string/1)
  defp display(atom) when is_atom(atom), do: ":#{atom}"
end
