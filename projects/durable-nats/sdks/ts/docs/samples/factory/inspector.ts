import { emitKeypressEvents, type Key } from "node:readline";
import { stripVTControlCharacters } from "node:util";
import { protectedAttempt, tasks, type FactoryEvent, type Task } from "./protocol.ts";

interface Options {
  mode: "live" | "replay" | "log";
  runId: string;
  onCrash(task: Task): void;
  onPause(paused: boolean): void;
  onQuit(): void;
}

const clean = (value: string) => stripVTControlCharacters(value).replace(/[\p{C}\p{Zl}\p{Zp}]/gu, " ");

export function logLine(runId: string, event: FactoryEvent): string {
  return [
    clean(runId), `#${event.seq}`, `at=${event.at}`, event.task, `attempt=${event.attempt}`, event.kind,
    ...(event.invocationId ? [`invocation=${clean(event.invocationId)}`] : []),
    ...(event.host ? [`host=${clean(event.host)}`] : []),
    ...(event.digest ? [`digest=${clean(event.digest)}`] : []),
    clean(event.detail),
  ].join("  ");
}

function status(event?: FactoryEvent) {
  if (!event) return "waiting";
  switch (event.kind) {
    case "ready": case "interrupted": case "failed": case "completed": case "verified": return event.kind;
    case "reported": return event.task === "coordinator" ? "waiting" : "running";
    default: return "running";
  }
}

function progress(events: FactoryEvent[], task: Task) {
  let latest: FactoryEvent | undefined;
  let host: string | undefined;
  let digest: string | undefined;
  for (const event of events) {
    if (event.task !== task) continue;
    // A replacement coordinator may confirm delivery after the worker has already claimed the job.
    if (event.kind === "ready" && latest) continue;
    if (latest?.attempt !== event.attempt) host = undefined;
    host = event.host ?? host;
    digest = event.digest ?? digest;
    latest = event;
  }
  return { latest, host, digest };
}

// Budget two cells for non-ASCII text so a wide glyph cannot wrap a board row.
function fit(text: string, width: number) {
  let result = "";
  for (const char of text) {
    width -= char.charCodeAt(0) > 127 ? 2 : 1;
    if (width < 0) break;
    result += char;
  }
  return result;
}

function detailRows(current: FactoryEvent, width: number) {
  const lines = [
    `#${current.seq}  ${current.task}  ${current.kind}  attempt ${current.attempt}    ${new Date(current.at).toJSON() ?? current.at}`,
    clean(current.detail),
    ...(current.invocationId ? [`Turn    ${clean(current.invocationId)}`] : []),
    ...(current.host ? [`Host    ${clean(current.host)}`] : []),
    ...(current.digest ? [`Digest  ${clean(current.digest)}`] : []),
  ];
  const wrapped: string[] = [];
  for (let part of lines) {
    while (part) {
      let piece = fit(part, width);
      if (piece.length < part.length && piece.lastIndexOf(" ") > width / 2) {
        piece = piece.slice(0, piece.lastIndexOf(" ") + 1);
      }
      wrapped.push(piece);
      part = part.slice(piece.length);
    }
  }
  return wrapped;
}

export class FactoryBoard {
  private readonly events: FactoryEvent[] = [];
  private readonly options: Options;
  private selected = 0;
  private filter = false;
  private paused = false;
  private done = false;
  private cursor: number | undefined;
  private scroll = 0;
  private readonly requested = new Set<Task>();

  constructor(options: Options) {
    this.options = options;
  }

  append(event: FactoryEvent) {
    this.events.push(event);
    if (this.cursor === undefined && this.matches(event)) this.scroll = 0;
    if (["interrupted", "completed", "failed", "verified"].includes(event.kind)) {
      this.requested.delete(event.task);
    }
  }

  finish() {
    this.done = true;
  }

  private get task() { return tasks[this.selected]!; }
  private get position() { return this.cursor ?? this.events.length - 1; }
  private get live() { return this.options.mode === "live" && !this.done && this.cursor === undefined; }
  private get crashBlock() {
    const { latest } = progress(this.events, this.task);
    if (!latest) return;
    if (["completed", "verified", "failed"].includes(latest.kind)) return "Task ended";
    if (latest.kind === "reported" && this.task !== "coordinator") return "Report sent";
    const attempt = latest.kind === "interrupted" ? latest.attempt + 1 : latest.attempt;
    if (attempt >= protectedAttempt) return "Recovery attempt protected";
  }

  private matches(event: FactoryEvent) {
    return !this.filter || event.task === this.task;
  }

  key(name: string) {
    if (name === "q") return this.options.onQuit();
    if (name === "pageup" || name === "pagedown") {
      this.scroll = Math.max(0, this.scroll + (name === "pageup" ? -1 : 1));
      return;
    }
    this.scroll = 0;
    if (name === "up" || name === "down") {
      this.selected = (this.selected + (name === "up" ? -1 : 1) + tasks.length) % tasks.length;
    }
    if (name === "f") this.filter = !this.filter;
    if (name === "end") this.cursor = undefined;
    if (name === "home") {
      const start = this.events.findIndex(event => this.matches(event));
      if (start !== -1) this.cursor = start;
    }
    if (name === "left" || name === "right") {
      const step = name === "left" ? -1 : 1;
      let i = this.position;
      if (step < 0) {
        // A filtered view may already show a task's last event before the cursor.
        while (i >= 0 && !this.matches(this.events[i]!)) i--;
      }
      i += step;
      while (i >= 0 && i < this.events.length && !this.matches(this.events[i]!)) i += step;
      if (i >= 0) this.cursor = i >= this.events.length - 1 ? undefined : i;
    }
    if (this.live && name === "space") {
      this.paused = !this.paused;
      this.options.onPause(this.paused);
    }
    if (this.live && name === "k" && !this.crashBlock && !this.requested.has(this.task)) {
      this.requested.add(this.task);
      this.options.onCrash(this.task);
    }
  }

  screen(columns = 80, rows = 24, color = false): string {
    const width = Math.max(1, Math.min(180, columns - 1));
    const line = (text: string, style?: string) => {
      const visible = fit(text, width);
      return color && style ? `\x1b[${style}m${visible}\x1b[0m` : visible;
    };
    const past = this.events.slice(0, this.position + 1);
    const history = past.filter(event => this.matches(event));
    const current = history.at(-1);
    const mode = this.options.mode === "replay" ? "REPLAY" : this.cursor !== undefined ? "HISTORY"
      : this.done ? "FINISHED" : this.paused ? "PAUSED" : "LIVE";
    const title = line(` ${mode}   ${past.length}/${this.events.length}   SOFTWARE FACTORY    ${clean(this.options.runId)}`, "1;36");
    if (rows < 9 || width < 30) {
      return [title, line(" Enlarge terminal   q quit")].slice(0, rows).join("\n");
    }

    const board = [line("   TASK          STATE        TRY   HOST          DIGEST         LAST EVENT", "2")];
    for (const task of tasks) {
      const { latest, host, digest } = progress(past, task);
      const marker = task === this.task ? " > " : "   ";
      const state = status(latest);
      const tone = state === "failed" || state === "interrupted" ? "1;31"
        : state === "completed" || state === "verified" ? "32" : "36";
      board.push(line(marker + task.padEnd(14) + state.padEnd(13) +
        String(latest?.attempt || "-").padEnd(6) + fit(clean(host ?? "-"), 12).padEnd(14) +
        fit(clean(digest ?? "-"), 12).padEnd(15) + (latest?.kind ?? ""), latest ? tone : "2"));
    }

    const help = [line(width < 62 ? " q  ↑↓ task  ←→ time  f filter  End latest"
      : " q quit  ↑↓ task  ←→ time  f filter  Home/End first/latest", "1;36")];
    if (this.live) {
      const action = this.crashBlock ??
        (this.requested.has(this.task) ? "Crash requested for " : "k crash ") + this.task + " at next boundary";
      help.push(line(` Space ${this.paused ? "resume" : "pause"}   ${action}`, "33"));
    } else if (this.cursor !== undefined) help.push(line(" End returns to the latest event", "33"));
    const heading = line(` HISTORY   ${this.filter ? this.task : "all tasks"}   ${history.length} events  ` + "-".repeat(width), "2");
    const room = rows - help.length - 2;
    if (room < board.length + 3) board.splice(0, board.length, board[this.selected + 1]!);

    const timeline: string[] = [];
    const details: string[] = [];
    if (current) {
      const space = room - board.length;
      const wrapped = detailRows(current, width - 2);
      const budget = Math.min(wrapped.length, Math.max(1, Math.floor(space / 2)));
      this.scroll = Math.min(this.scroll, wrapped.length - budget);
      details.push(...wrapped.slice(this.scroll, this.scroll + budget).map(row => line(" " + row, "1")));
      if (budget < wrapped.length) details.push(line(` PgUp/PgDn detail   ${this.scroll + 1}-${this.scroll + budget}/${wrapped.length}`, "2"));
      const count = space - details.length;
      for (const event of history.slice(-count)) {
        const time = ((event.at - this.events[0]!.at) / 1000).toFixed(3);
        const prefix = ` ${String(event.seq).padStart(3)}  ${event.task.padEnd(12)}${event.kind.padEnd(13)}`;
        timeline.push(line(prefix + `${time.padStart(8)}s   ${clean(event.detail)}`, event === current ? "1;36" : undefined));
      }
    } else details.push(line(" Waiting for events", "2"));
    const body = [title, ...board, heading, ...timeline];
    const padding = Math.max(0, rows - body.length - details.length - help.length);
    return [...body, ...Array<string>(padding).fill(""), ...details, ...help].join("\n");
  }
}

export function inspector(options: Options) {
  const { stdin, stdout } = process;
  if (options.mode === "log" || !stdin.isTTY || !stdout.isTTY) {
    return {
      append(event: FactoryEvent) { stdout.write(logLine(options.runId, event) + "\n"); },
      finish() { if (options.mode !== "log") options.onQuit(); },
      close() {},
    };
  }

  const board = new FactoryBoard(options);
  const wasRaw = stdin.isRaw;
  const wasFlowing = stdin.readableFlowing;
  let closed = false;
  function draw() {
    if (!closed) stdout.write("\x1b[H\x1b[2J" + board.screen(stdout.columns, stdout.rows, process.env.NO_COLOR === undefined));
  }
  function keypress(_: string, key: Key) {
    if (key.ctrl && key.name === "c") board.key("q");
    else if (key.name && !key.ctrl && !key.meta && !key.shift) board.key(key.name);
    draw();
  }
  function close() {
    if (closed) return;
    closed = true;
    stdin.off("keypress", keypress);
    stdout.off("resize", draw);
    process.off("exit", close);
    stdin.setRawMode(wasRaw);
    if (!wasFlowing) stdin.pause();
    stdout.write("\x1b[?25h\x1b[?1049l");
  }
  emitKeypressEvents(stdin);
  process.once("exit", close);
  stdin.setRawMode(true);
  stdin.on("keypress", keypress);
  stdin.resume();
  stdout.on("resize", draw);
  stdout.write("\x1b[?1049h\x1b[?25l");
  draw();
  return {
    append(event: FactoryEvent) {
      board.append(event);
      if (options.mode === "live") draw();
    },
    finish() {
      board.finish();
      draw();
    },
    close,
  };
}
