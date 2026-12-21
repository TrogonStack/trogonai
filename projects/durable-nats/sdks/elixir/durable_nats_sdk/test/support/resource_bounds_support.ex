defmodule DurableNats.ResourceBoundsSupport do
  @moduledoc false

  def direct_children(pid) do
    Enum.count(Process.list(), fn child ->
      Process.info(child, :parent) == {:parent, pid}
    end)
  end

  def registered_names(pids) when is_list(pids) do
    wanted = MapSet.new(pids)

    Enum.count(Process.registered(), fn name ->
      MapSet.member?(wanted, Process.whereis(name))
    end)
  end

  def wait_until(fun, timeout_ms \\ 5_000) when is_function(fun, 0) do
    deadline = System.monotonic_time(:millisecond) + timeout_ms
    do_wait_until(fun, deadline)
  end

  defp do_wait_until(fun, deadline) do
    cond do
      fun.() ->
        true

      System.monotonic_time(:millisecond) >= deadline ->
        false

      true ->
        Process.sleep(10)
        do_wait_until(fun, deadline)
    end
  end
end
