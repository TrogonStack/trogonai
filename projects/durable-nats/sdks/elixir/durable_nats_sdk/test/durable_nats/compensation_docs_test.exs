defmodule DurableNats.CompensationDocsTest do
  use ExUnit.Case, async: true

  @readme Path.expand("../../README.md", __DIR__) |> File.read!()
  @guide Path.expand("../../docs/compensation.md", __DIR__) |> File.read!()
  @undoing Path.expand("../../docs/undoing-completed-steps.md", __DIR__) |> File.read!()

  test "the README and guide document the public compensation API" do
    for text <- [
          "DurableNats.Context.compensate/3",
          "DurableNats.Client.resolve_compensation/3",
          "DurableNats.Client.get_compensation/3",
          "DurableNats.Client.inspect_run/3",
          "DurableNats.CompensationActionUnknownError",
          "DurableNats.Compensation.capability()",
          "action_outcome",
          "needs_intervention"
        ] do
      assert @readme =~ text
      assert @guide =~ text
    end
  end

  test "the guide documents bounds, resolution rules, and local parity" do
    assert @guide =~ "actions per plan | 256"
    assert @guide =~ "2048 bytes"
    assert @guide =~ "Resending an exact retained resolution"
    assert @guide =~ "DurableNats.Local.client/2"
    assert @undoing =~ "DurableNats.Context.compensate/3"
  end

  test "new documentation contains no em dash" do
    em_dash = <<0x2014::utf8>>
    refute @guide =~ em_dash
    refute @readme =~ em_dash
  end
end
