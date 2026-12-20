defmodule DurableNats.StopExit do
  @moduledoc false

  # Public stop functions race with the process exiting on its own, so an exit
  # that only says "already gone or going away" is a successful stop.

  @doc """
  Return `true` for an exit reason that means the target already stopped, is
  stopping, or stopped concurrently. Any other reason is not expected.
  """
  @spec expected?(term()) :: boolean()
  # GenServer.stop/3 exits with the reason wrapped in its own call site, and
  # `:sys.terminate/3` wraps a reason raised while the request is in flight.
  def expected?({reason, {GenServer, :stop, _args}}), do: expected?(reason)
  def expected?({reason, {:sys, :terminate, _args}}), do: expected?(reason)
  def expected?(reason) when reason in [:noproc, :normal, :shutdown], do: true
  def expected?({:shutdown, _}), do: true
  def expected?(_reason), do: false

  @doc "Run `fun`, treating an expected stop exit as `:ok` and re-raising any other exit."
  @spec guard((-> term())) :: :ok
  def guard(fun) do
    fun.()
    :ok
  catch
    :exit, reason ->
      if expected?(reason), do: :ok, else: :erlang.raise(:exit, reason, __STACKTRACE__)
  end
end
