defmodule DurableNats.CancellationDocsTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Client, Context}

  @readme Path.expand("../../README.md", __DIR__) |> File.read!()

  test "the cancellation guide documents the public API and behavior" do
    assert @readme =~ "DurableNats.Client.cancel_run"
    assert @readme =~ "DurableNats.Client.get_cancellation"
    assert @readme =~ "DurableNats.Client.reconcile_cancellation"
    assert @readme =~ "DurableNats.Context.canceled?"
    assert @readme =~ "DurableNats.Context.register_cleanup_hook"
    assert @readme =~ "DurableNats.RunCanceledError"
    assert @readme =~ "DurableNats.ParentCanceledError"
    assert @readme =~ "cleanup_timeout_ms"
    assert @readme =~ "does not prove that an external effect did not happen"
  end

  test "an application that never cancels emits no cancellation request kinds" do
    parent = self()

    transport =
      fn kind, data ->
        send(parent, {:request, kind, data})

        case kind do
          "task.fence" ->
            {:ok, %{data: %{action: %{head: %{status: 200}, data: %{promise: %{"tags" => %{}}}}}}}

          _ ->
            {:ok, %{data: %{}}}
        end
      end

    {:ok, ctx} =
      Context.start_link(
        "run",
        1,
        [],
        %Client{origin: "test", transport: transport, request_timeout_ms: 100},
        "nats://workers.test"
      )

    assert_raise DurableNats.SuspendError, fn -> Context.run(ctx, "child", []) end

    kinds =
      for _ <- 1..1 do
        receive do
          {:request, kind, _data} -> kind
        after
          0 -> nil
        end
      end

    refute Enum.any?(kinds, &String.starts_with?(to_string(&1), "cancel."))
  end
end
