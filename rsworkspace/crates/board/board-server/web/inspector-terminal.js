const maxLog = 65536;
const byId = id => document.getElementById(id);

function binding(board, thread) {
  const task = thread?.task;
  const lease = task?.lease;
  if (!board || !thread?.threadId || !task?.session || !lease?.epoch || task.liveRun?.liveness !== "running" ||
      task.state !== "claimed" || !(Number(lease.expiresAtMs) > Date.now())) return;
  const match = /^sandbox-terminal:([A-Za-z0-9_-]{1,128}):([A-Za-z0-9_-]{1,64})$/.exec(task.liveRun?.terminal);
  if (!match) return;
  const [, lease_id, terminal_id] = match;
  return {board, thread: thread.threadId, epoch: lease.epoch, session: task.session, lease_id, terminal_id};
}

// Recorded state only shows what a worker last wrote. Offer the terminal only
// while Board's live probe of the worker process confirms this exact run.
// The confirming worker process, or nothing.
function confirms(probe, bound) {
  const live = probe?.verified === true && String(probe.epoch) === String(bound.epoch) &&
    probe.session === bound.session &&
    probe.terminal === "sandbox-terminal:" + bound.lease_id + ":" + bound.terminal_id &&
    typeof probe.instance === "string" && probe.instance !== "";
  return live ? probe.instance : undefined;
}

// The authenticated edge owns sandbox credentials and authorizes the upgrade.
function terminalSocket() {
  const url = new URL("/v1/ws", location.origin);
  if (url.protocol === "http:" && !["localhost", "127.0.0.1", "[::1]"].includes(url.hostname)) throw Error();
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  return new WebSocket(url);
}

export function terminalPanel(readThread, probeRun) {
  const panel = byId("task-terminal");
  const status = byId("terminal-status");
  const watch = byId("terminal-watch");
  const write = byId("terminal-write");
  const detach = byId("terminal-detach");
  const log = byId("terminal-log");
  const gap = byId("terminal-gap");
  const form = byId("terminal-command");
  const send = form.querySelector("button");
  let current, connection, lastSeq, decoder, checking, recheck;

  function stop(message) {
    const old = connection;
    connection = undefined;
    if (old) {
      clearTimeout(old.timeout);
      old.abort.abort();
      if (old.attached && old.socket.readyState === WebSocket.OPEN) {
        transmit(old, "detach", {terminal_id: current.terminal_id});
      }
      old.socket?.close();
    }
    form.reset();
    form.hidden = detach.hidden = true;
    watch.hidden = write.hidden = false;
    status.textContent = message;
  }

  function update(board, thread) {
    const next = binding(board, thread);
    if (JSON.stringify(next) === JSON.stringify(current)) return;
    stop("Viewing does not take input control. Detach to change modes.");
    current = next;
    clearScreen();
    panel.hidden = true;
    check();
  }

  function clearScreen() {
    lastSeq = undefined;
    decoder = new TextDecoder();
    log.textContent = "";
    gap.hidden = log.hidden = true;
  }

  // An attachment belongs to the process that confirmed it. Another process
  // answering for the same run ends it and its output; attach again by hand.
  function replaced(instance) {
    if (!connection?.instance || connection.instance === instance) return false;
    stop("The task's agent process changed. Attach again to continue.");
    clearScreen();
    return true;
  }

  // The live worker process holding the bound run; any doubt gives none.
  async function probed(bound, signal) {
    try { return confirms(await probeRun(bound.thread, signal), bound); }
    catch { return undefined; }
  }

  async function check() {
    clearTimeout(recheck);
    checking?.abort();
    const bound = current;
    if (!bound) return;
    const abort = checking = new AbortController();
    const instance = await probed(bound, abort.signal);
    if (abort.signal.aborted || current !== bound) return;
    if (!instance) {
      if (connection) stop("The task's agent process no longer answers.");
      clearScreen();
    } else {
      replaced(instance);
    }
    panel.hidden = !instance;
    recheck = setTimeout(check, 15000);
  }

  function transmit(link, action, payload) {
    link.socket.send(JSON.stringify({kind: "request", id: action, tool: "sandbox_terminal_" + action, payload}));
  }

  function output(event) {
    if (event.type === "resync") {
      log.textContent = "";
      gap.hidden = false;
      decoder = new TextDecoder();
      return;
    }
    if (!Number.isSafeInteger(event.seq) || event.seq < 0) throw Error();
    if (lastSeq !== undefined && event.seq <= lastSeq) return;
    if (event.seq !== (lastSeq ?? -1) + 1) {
      gap.hidden = false;
      decoder = new TextDecoder();
    }
    if (event.type === "exit") {
      log.textContent += decoder.decode();
      stop("Shell exited" + (Number.isInteger(event.exit_code) ? " (" + event.exit_code + ")" : "") + ".");
      watch.hidden = write.hidden = true;
      return;
    }
    if (event.type !== "data" || typeof event.data !== "string") throw Error();
    const bytes = Uint8Array.from(atob(event.data), byte => byte.charCodeAt(0));
    const text = log.textContent + decoder.decode(bytes, {stream: true});
    if (text.length > maxLog) gap.hidden = false;
    log.textContent = text.slice(-maxLog);
    log.scrollTop = log.scrollHeight;
    lastSeq = event.seq;
  }

  function receive(link, frame) {
    if (frame.kind === "event") {
      if (link.attached && frame.stream_id === current.terminal_id) output(frame.event);
      return;
    }
    if (frame.kind !== "response") throw Error();
    clearTimeout(link.timeout);
    if (!link.attached) {
      const result = frame.result;
      if (frame.id !== "attach" || result?.outcome !== "opened" || result.terminal_id !== current.terminal_id ||
          result.persistent !== true || (result.read_only ?? false) !== link.readOnly) {
        stop("Cannot attach. Check access, terminal availability and input ownership.");
        return;
      }
      link.attached = true;
      status.textContent = link.readOnly ? "Viewing only." : "You have input control.";
      log.hidden = false;
      form.hidden = link.readOnly;
    } else if (frame.id !== "input" || frame.result?.outcome !== "done") {
      stop("Input not confirmed. Check the shell before retrying.");
      return;
    }
    send.disabled = false;
  }

  async function verify(link) {
    const {board, thread} = current;
    const latest = await readThread(thread, link.abort.signal);
    if (connection !== link) return false;
    if (JSON.stringify(binding(board, latest)) !== JSON.stringify(current)) {
      update();
      return false;
    }
    const bound = current;
    const instance = await probed(bound, link.abort.signal);
    if (connection !== link || current !== bound) return false;
    if (!instance) {
      stop("The task's agent process does not answer. The terminal is unavailable.");
      clearScreen();
      panel.hidden = true;
      return false;
    }
    if (replaced(instance)) return false;
    link.instance = instance;
    return true;
  }

  async function attach(readOnly) {
    if (!current || connection) return;
    const link = {abort: new AbortController(), readOnly};
    connection = link;
    watch.hidden = write.hidden = true;
    detach.hidden = false;
    status.textContent = "Connecting to the sandbox…";
    link.timeout = setTimeout(() => stop("Connection timed out."), 15000);
    try {
      if (!await verify(link)) return;
      const socket = terminalSocket();
      link.socket = socket;
      socket.onopen = () => {
        if (connection !== link) return;
        transmit(link, "attach", {
          lease_id: current.lease_id, terminal_id: current.terminal_id, resume_from: lastSeq, read_only: readOnly,
        });
      };
      socket.onmessage = message => {
        if (connection !== link) return;
        try { receive(link, JSON.parse(message.data)); }
        catch { stop("Invalid terminal response."); }
      };
      socket.onclose = () => {
        if (connection === link) {
          stop(link.attached ? "Disconnected. Reconnect to resume output." : "Sandbox sign-in or gateway unavailable.");
        }
      };
    } catch {
      if (connection === link) stop("Sandbox sign-in or gateway unavailable.");
    }
  }

  watch.onclick = () => attach(true);
  write.onclick = () => attach(false);
  detach.onclick = () => stop("Detached. The shell can keep running.");
  form.onsubmit = async event => {
    event.preventDefault();
    const link = connection;
    if (!link?.attached || link.readOnly || send.disabled) return;
    const line = form.elements.line.value;
    send.disabled = true;
    link.timeout = setTimeout(() => stop("Input not confirmed. Check the shell before retrying."), 15000);
    try {
      if (!await verify(link)) return;
      if (link.socket.readyState !== WebSocket.OPEN) throw Error();
      const bytes = new TextEncoder().encode(line + "\n");
      transmit(link, "input", {terminal_id: current.terminal_id, data: btoa(String.fromCharCode(...bytes))});
      if (form.elements.line.value === line) form.reset();
    } catch {
      if (connection === link) stop("Unable to verify the active task or send input.");
    }
  };
  return {update};
}
