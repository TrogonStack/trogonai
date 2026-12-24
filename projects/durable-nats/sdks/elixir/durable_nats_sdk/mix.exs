defmodule DurableNatsSdk.MixProject do
  use Mix.Project

  def project do
    [
      app: :durable_nats_sdk,
      version: "0.1.0",
      elixir: "~> 1.18",
      elixirc_paths: elixirc_paths(Mix.env()),
      start_permanent: Mix.env() == :prod,
      elixirc_options: [warnings_as_errors: true],
      deps: deps(),
      package: package()
    ]
  end

  def application do
    [
      extra_applications: [:logger, :crypto]
    ]
  end

  defp deps do
    [
      {:req, "~> 0.5"},
      {:gnat, "~> 1.8"},
      {:jason, "~> 1.4"}
    ]
  end

  defp package do
    [licenses: ["Apache-2.0"]]
  end

  defp elixirc_paths(:test), do: ["lib", "test/support"]
  defp elixirc_paths(_env), do: ["lib"]
end
