defmodule DurableNats.LintTest do
  use ExUnit.Case, async: true

  alias DurableNats.Lint
  alias Mix.Tasks.DurableNats.Lint, as: LintTask

  defp lint(source) do
    {:ok, findings} = Lint.check_string(source, "wf.ex")
    findings
  end

  defp calls(source), do: source |> lint() |> Enum.map(& &1.call)

  describe "workflow detection" do
    test "reports calls in a def that passes its first argument to Context" do
      source = """
      defmodule Wf do
        def run(ctx, _args) do
          {:ok, _} = DurableNats.Context.run(ctx, "charge", [])
          DateTime.utc_now()
        end
      end
      """

      assert [%{file: "wf.ex", line: 4, call: "DateTime.utc_now", function: "run/2"} = hit] =
               lint(source)

      assert hit.replacement =~ "DurableNats.Context.now(ctx)"
      assert Lint.format(hit) =~ "wf.ex:4:"
    end

    test "uses an aliased Context, a piped context, and the real variable name" do
      source = """
      defmodule Wf do
        alias DurableNats.Context

        def go(context, _) do
          context |> Context.sleep(5)
          System.system_time(:millisecond)
        end
      end
      """

      assert [%{call: "System.system_time", replacement: replacement}] = lint(source)
      assert replacement =~ "Context.now(context)"
    end

    test "finds inline fns in a registry map, bare and wrapped" do
      source = """
      %{
        "a" => fn _ctx, _ -> :rand.uniform() end,
        "b" => {fn _ctx, _ -> System.get_env("X") end, idempotent: false}
      }
      """

      assert calls(source) == [":rand.uniform", "System.get_env"]
    end

    test "finds local functions referenced from a registry map" do
      source = """
      defmodule Wf do
        def registry, do: %{"w" => &workflow/2, "x" => {&other/2, idempotent: false}}

        def workflow(_ctx, _args), do: File.read!("a")
        defp other(_ctx, _args), do: Process.sleep(10)
      end
      """

      assert calls(source) == ["File.read!", "Process.sleep"]
    end

    test "finds anonymous workflows identified by Context use" do
      source = """
      fn ctx, _ ->
        DurableNats.Context.version(ctx, "c", 2)
        :timer.sleep(5)
      end
      """

      assert calls(source) == [":timer.sleep"]
    end

    test "reports every category" do
      source = """
      defmodule Wf do
        def run(ctx, _) do
          DurableNats.Context.now(ctx)
          DateTime.utc_now()
          System.monotonic_time()
          System.os_time()
          :os.system_time(:second)
          :rand.uniform()
          :crypto.strong_rand_bytes(4)
          Ecto.UUID.generate()
          System.fetch_env!("A")
          File.write!("a", "b")
          Req.get!("http://x")
          HTTPoison.get("http://x")
          Finch.request(:r, :s)
          :httpc.request("http://x")
          Process.sleep(1)
          :timer.sleep(1)
        end
      end
      """

      assert calls(source) == [
               "DateTime.utc_now",
               "System.monotonic_time",
               "System.os_time",
               ":os.system_time",
               ":rand.uniform",
               ":crypto.strong_rand_bytes",
               "Ecto.UUID.generate",
               "System.fetch_env!",
               "File.write!",
               "Req.get!",
               "HTTPoison.get",
               "Finch.request",
               ":httpc.request",
               "Process.sleep",
               ":timer.sleep"
             ]
    end

    test "reports ambient UUID generators with the recorded UUID replacement" do
      source = """
      defmodule Wf do
        def run(ctx, _) do
          DurableNats.Context.uuid(ctx)
          Ecto.UUID.generate()
          Ecto.UUID.bingenerate()
          UUID.uuid4()
          UUID.uuid1()
          Uniq.UUID.uuid()
          :uuid.uuid4()
        end
      end
      """

      hits = lint(source)

      assert Enum.map(hits, & &1.call) == [
               "Ecto.UUID.generate",
               "Ecto.UUID.bingenerate",
               "UUID.uuid4",
               "UUID.uuid1",
               "Uniq.UUID.uuid",
               ":uuid.uuid4"
             ]

      assert Enum.all?(hits, &(&1.replacement =~ "DurableNats.Context.uuid(ctx)"))
    end
  end

  describe "no false positives" do
    test "ignores nondeterministic calls outside workflow bodies" do
      source = """
      defmodule Activities do
        def charge(_ctx, _args), do: Req.post!("http://x")
        def helper, do: DateTime.utc_now()
        def other(ctx), do: File.read!(ctx)
        def uses_other_ctx(ctx, _), do: Foo.run(ctx, "a", [])
      end
      """

      assert lint(source) == []
    end

    test "a function using Context on a different variable is judged by that variable" do
      source = """
      defmodule Wf do
        def run(ctx, _) do
          DurableNats.Context.run(ctx, "a", [])
        end

        def plain(x), do: DateTime.utc_now() && x
      end
      """

      assert lint(source) == []
    end

    test "does not flag a recorded Context.uuid call" do
      source = """
      defmodule Wf do
        def run(ctx, _) do
          request_id = DurableNats.Context.uuid(ctx)
          request_id
        end
      end
      """

      assert lint(source) == []
    end

    test "does not follow a helper that generates an ambient UUID" do
      source = """
      defmodule Wf do
        def run(ctx, _) do
          DurableNats.Context.uuid(ctx)
          request_id = ambient_uuid()
          {:ok, _} = DurableNats.Context.run(ctx, "remember", [request_id])
          request_id
        end

        defp ambient_uuid, do: UUID.uuid4()
      end
      """

      assert lint(source) == []
    end
  end

  describe "opt-out" do
    test "the attribute exempts only the next definition" do
      source = """
      defmodule Wf do
        @durable_nats_allow_nondeterminism true
        def first(ctx, _) do
          DurableNats.Context.run(ctx, "a", [])
          DateTime.utc_now()
        end

        def second(ctx, _) do
          DurableNats.Context.run(ctx, "a", [])
          DateTime.utc_now()
        end
      end
      """

      assert [%{function: "second/2", line: 10}] = lint(source)
    end
  end

  describe "retry telemetry" do
    test "reports a read of the worker-local retry counter" do
      source = """
      defmodule Wf do
        def run(ctx, _) do
          DurableNats.Context.run(ctx, "charge", [])
          DurableNats.Context.retry_attempt(ctx)
        end
      end
      """

      assert [%{call: "DurableNats.Context.retry_attempt", replacement: replacement}] =
               lint(source)

      assert replacement =~ "retry attempt telemetry only"
      assert replacement =~ "do not branch"
    end

    test "reports a read of the retry attempt scope" do
      source = """
      defmodule Wf do
        def run(ctx, _) do
          DurableNats.Context.run(ctx, "charge", [])
          DurableNats.Context.retry_attempt_scope(ctx)
        end
      end
      """

      assert [%{call: "DurableNats.Context.retry_attempt_scope", replacement: replacement}] =
               lint(source)

      assert replacement =~ "retry attempt telemetry only"
    end

    test "reports an aliased Context read" do
      source = """
      defmodule Wf do
        alias DurableNats.Context

        def run(ctx, _) do
          Context.run(ctx, "charge", [])
          Context.retry_attempt(ctx)
        end
      end
      """

      assert [%{call: "Context.retry_attempt"}] = lint(source)
    end

    test "the attribute exempts a telemetry read" do
      source = """
      defmodule Wf do
        @durable_nats_allow_nondeterminism true
        def run(ctx, _) do
          DurableNats.Context.run(ctx, "charge", [])
          DurableNats.Context.retry_attempt(ctx)
        end
      end
      """

      assert lint(source) == []
    end
  end

  describe "paths and task" do
    setup do
      dir = Path.join(System.tmp_dir!(), "dn_lint_#{System.unique_integer([:positive])}")
      File.mkdir_p!(dir)
      on_exit(fn -> File.rm_rf!(dir) end)

      bad = Path.join(dir, "bad.ex")

      File.write!(bad, """
      defmodule Bad do
        def run(ctx, _) do
          DurableNats.Context.sleep(ctx, 1)
          DateTime.utc_now()
        end
      end
      """)

      clean = Path.join(dir, "clean.ex")
      File.write!(clean, "defmodule Clean do\n  def f, do: 1\nend\n")
      {:ok, dir: dir, bad: bad, clean: clean}
    end

    test "check_paths walks directories", %{dir: dir, bad: bad} do
      assert %{findings: [%{file: ^bad}], errors: []} = Lint.check_paths([dir])
    end

    test "reports files that do not parse", %{dir: dir} do
      File.write!(Path.join(dir, "broken.ex"), "defmodule do do")
      assert %{errors: [{_, _}]} = Lint.check_paths([dir])
    end

    test "exits normally by default and prints findings", %{bad: bad} do
      Mix.shell(Mix.Shell.Process)
      on_exit(fn -> Mix.shell(Mix.Shell.IO) end)

      LintTask.run([bad])
      assert_received {:mix_shell, :info, [line]}
      assert line =~ "bad.ex:4:"
    end

    test "--strict raises when there are findings", %{bad: bad} do
      Mix.shell(Mix.Shell.Process)
      on_exit(fn -> Mix.shell(Mix.Shell.IO) end)

      assert_raise Mix.Error, ~r/strict mode/, fn -> LintTask.run(["--strict", bad]) end
    end

    test "--strict passes on a clean tree", %{clean: clean} do
      Mix.shell(Mix.Shell.Process)
      on_exit(fn -> Mix.shell(Mix.Shell.IO) end)

      assert :ok = LintTask.run(["--strict", clean])
      assert_received {:mix_shell, :info, ["durable_nats.lint: no findings"]}
    end
  end
end
