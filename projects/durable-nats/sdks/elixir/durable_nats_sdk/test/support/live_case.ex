defmodule DurableNats.LiveCase do
  @moduledoc false

  use ExUnit.CaseTemplate

  using opts do
    quote bind_quoted: [opts: opts] do
      use ExUnit.Case, async: false

      @moduletag :e2e

      @live_engine_args Keyword.get(opts, :engine_args, [])
      @live_provision Keyword.get(opts, :provision, true)
      @live_broker_config Keyword.get(opts, :broker_config)
      @live_skip_reason DurableNats.LiveHarness.startup_skip_reason()

      if @live_skip_reason do
        @moduletag skip: @live_skip_reason
      end

      setup_all do
        if @live_skip_reason do
          {:ok, %{live_skip: @live_skip_reason, live_engine: nil, nats_url: nil, http_url: nil}}
        else
          if @live_provision do
            case DurableNats.LiveHarness.start(
                   engine_args: @live_engine_args,
                   broker_config: @live_broker_config
                 ) do
              {:ok, engine} ->
                on_exit(fn ->
                  try do
                    DurableNats.LiveHarness.close!(engine)
                  after
                    DurableNats.LiveHarness.stop(engine)
                  end
                end)

                {:ok,
                 %{
                   live_engine: engine,
                   nats_url: engine.nats_url,
                   http_url: engine.http_url
                 }}

              {:skip, reason} ->
                if DurableNats.LiveHarness.required_mode?() do
                  raise DurableNats.LiveHarness.PrerequisiteError, reason: reason
                else
                  {:ok, %{live_skip: reason, live_engine: nil, nats_url: nil, http_url: nil}}
                end
            end
          else
            {:ok, %{}}
          end
        end
      end
    end
  end
end
