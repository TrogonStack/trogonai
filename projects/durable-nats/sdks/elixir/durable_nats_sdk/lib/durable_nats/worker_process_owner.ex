defmodule DurableNats.WorkerProcessOwner do
  @moduledoc false

  use GenServer

  @spec start(pid()) :: GenServer.on_start()
  def start(worker_pid) do
    GenServer.start(__MODULE__, worker_pid)
  end

  @spec task_supervisor(pid()) :: {:ok, pid()} | {:error, term()}
  def task_supervisor(pid) do
    GenServer.call(pid, :task_supervisor)
  end

  @doc false
  @spec shutdown(pid(), timeout()) :: :ok
  def shutdown(pid, timeout \\ 5_000) do
    try do
      GenServer.call(pid, :shutdown, timeout)
    catch
      :exit, _reason -> :ok
    end

    :ok
  end

  @impl true
  def init(worker_pid) do
    Process.flag(:trap_exit, true)
    worker_monitor = Process.monitor(worker_pid)

    case Task.Supervisor.start_link() do
      {:ok, supervisor} ->
        {:ok, %{supervisor: supervisor, worker_monitor: worker_monitor}}

      {:error, reason} ->
        {:stop, reason}
    end
  end

  @impl true
  def handle_call(:task_supervisor, _from, state) do
    {:reply, {:ok, state.supervisor}, state}
  end

  @impl true
  def handle_call(:shutdown, _from, state) do
    if Process.alive?(state.supervisor) do
      try do
        GenServer.stop(state.supervisor, :shutdown)
      catch
        :exit, _reason -> :ok
      end
    end

    {:stop, :normal, :ok, state}
  end

  @impl true
  def handle_info({:DOWN, monitor, :process, _pid, _reason}, %{worker_monitor: monitor} = state) do
    try do
      GenServer.stop(state.supervisor, :shutdown)
    catch
      :exit, _reason -> :ok
    end

    {:stop, :normal, state}
  end

  def handle_info({:EXIT, _pid, _reason}, state) do
    {:stop, :normal, state}
  end
end
