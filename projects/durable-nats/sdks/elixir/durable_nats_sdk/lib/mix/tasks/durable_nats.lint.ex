defmodule Mix.Tasks.DurableNats.Lint do
  @shortdoc "Warns about nondeterministic calls inside durable workflow bodies"

  @moduledoc """
  Reports calls that are not replay safe inside workflow bodies.

      mix durable_nats.lint [paths] [--strict]

  Paths are files or directories and default to `lib`. Each finding prints
  `file:line` with the `DurableNats.Context` replacement. The task exits 0
  unless `--strict` is given and there is a finding or an unparsable file.

  See `DurableNats.Lint` for how workflow bodies are found and how to opt a
  function out.
  """

  use Mix.Task

  @impl Mix.Task
  def run(args) do
    {opts, paths} = OptionParser.parse!(args, strict: [strict: :boolean])
    paths = if paths == [], do: ["lib"], else: paths

    %{findings: findings, errors: errors} = DurableNats.Lint.check_paths(paths)

    Enum.each(findings, &Mix.shell().info(DurableNats.Lint.format(&1)))
    Enum.each(errors, fn {file, reason} -> Mix.shell().error("#{file}: #{reason}") end)

    problems = length(findings) + length(errors)

    cond do
      problems == 0 ->
        Mix.shell().info("durable_nats.lint: no findings")

      opts[:strict] ->
        Mix.raise("durable_nats.lint: #{problems} finding(s) in strict mode")

      true ->
        Mix.shell().info("durable_nats.lint: #{problems} finding(s)")
    end
  end
end
