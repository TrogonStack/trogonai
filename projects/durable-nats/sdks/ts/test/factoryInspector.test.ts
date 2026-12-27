import { describe, expect, it, vi } from "vitest";
import { FactoryBoard, inspector, logLine } from "../docs/samples/factory/inspector.ts";
import { event, type FactoryEvent } from "../docs/samples/factory/protocol.ts";

const artifact = "8e7c".repeat(16);
const entry = (seq: number, fields: Partial<FactoryEvent> = {}) => event.parse({
  seq, at: 1700000000000 + seq * 1500, task: "build", kind: "claimed", attempt: 1, detail: "Writing source", ...fields,
});
function display(mode: "live" | "replay" = "live") {
  const callbacks = { onCrash: vi.fn(), onPause: vi.fn(), onQuit: vi.fn() };
  const board = new FactoryBoard({ mode, runId: "factory-1", ...callbacks });
  const screen = () => board.screen(100, 24);
  return { board, screen, ...callbacks };
}

describe("software factory inspector", () => {
  it("reconstructs a board at each event and stays in the past until asked to follow", () => {
    const { board, screen } = display();
    board.append(entry(1, { kind: "sandbox", host: "first-host" }));
    board.append(entry(2, { kind: "published", digest: artifact, detail: "Artifact saved" }));
    board.append(entry(3, { kind: "interrupted", detail: "Lost the builder" }));
    expect(screen()).toMatch(/build +interrupted +1 +first-host +8e7c8e7c8e7c/);
    board.key("left");
    board.append(entry(4, { kind: "restored", host: "new-host", attempt: 2, detail: "Recovered file" }));
    expect(screen()).toContain("HISTORY   2/4");
    expect(screen()).toContain("Artifact saved");
    expect(screen()).not.toMatch(/new-host|Lost the builder|Recovered file/);
    board.key("home");
    expect(screen()).not.toContain("8e7c");
    board.key("right");
    expect(screen()).toContain(artifact);
    board.key("end");
    expect(screen()).toContain("LIVE   4/4");
    expect(screen()).toMatch(/build +running +2 +new-host +8e7c8e7c8e7c/);
    board.append(entry(5, { kind: "completed", attempt: 2 }));
    expect(screen()).toMatch(/build +completed +2 +new-host/);
  });

  it("keeps a late assignment confirmation in history without reopening a completed job", () => {
    const { board, screen, onCrash } = display();
    board.append(entry(1, { kind: "completed", attempt: 2, detail: "Result accepted" }));
    board.append(entry(2, { kind: "ready", attempt: 0, detail: "Inbox accepted assign-build" }));
    board.key("down");
    expect(screen()).toMatch(/build +completed +2/);
    expect(screen()).toContain("Inbox accepted assign-build");
    board.key("k");
    expect(onCrash).not.toHaveBeenCalled();
  });

  it("moves through matching events without hiding other tasks on the board", () => {
    const { board, screen, onQuit } = display("replay");
    board.append(entry(1, { kind: "ready" }));
    board.append(entry(2, { task: "spec", detail: "Run peer tests" }));
    board.append(entry(3, { kind: "completed", detail: "Build done" }));
    board.append(entry(4, { task: "spec", kind: "generated", detail: "Tests generated" }));
    board.finish();
    board.key("down");
    board.key("f");
    expect(screen()).toContain("HISTORY   build   2 events");
    expect(screen()).not.toContain("Run peer tests");
    expect(screen()).toMatch(/spec +running/);
    board.key("left");
    expect(screen()).toContain("REPLAY   1/4");
    expect(screen()).toMatch(/spec +waiting/);
    board.key("right");
    expect(screen()).toContain("Build done");
    board.key("f");
    expect(screen()).toContain("Run peer tests");
    expect(onQuit).not.toHaveBeenCalled();
    board.key("q");
    expect(onQuit).toHaveBeenCalledOnce();
  });

  it("requests crashes only at the live edge and ignores key repeats until interruption", () => {
    const { board, screen, onCrash, onPause } = display();
    board.append(entry(1));
    board.append(entry(2, { kind: "published" }));
    board.key("down");
    board.key("left");
    board.key("space");
    board.key("k");
    expect(onCrash).not.toHaveBeenCalled();
    expect(onPause).not.toHaveBeenCalled();
    board.key("end");
    board.key("space");
    expect(screen()).toContain("PAUSED");
    board.key("k");
    board.key("k");
    expect(screen()).toContain("Crash requested for build");
    expect(onCrash.mock.calls).toEqual([["build"]]);
    board.key("space");
    expect(onPause.mock.calls).toEqual([[true], [false]]);
    board.append(entry(3, { kind: "interrupted" }));
    board.key("k");
    expect(onCrash).toHaveBeenCalledTimes(2);
    board.append(entry(4, { kind: "interrupted", attempt: 2 }));
    expect(screen()).toContain("Recovery attempt protected");
    board.key("k");
    board.append(entry(5, { kind: "claimed", attempt: 3 }));
    board.key("k");
    board.append(entry(6, { kind: "completed", attempt: 3 }));
    board.key("k");
    board.finish();
    board.key("up");
    board.key("k");
    board.key("space");
    expect(screen()).toContain("FINISHED");
    expect(onCrash).toHaveBeenCalledTimes(2);
    expect(onPause).toHaveBeenCalledTimes(2);
  });

  it("disables live controls during replay and prevents terminal injection", () => {
    const { board, screen, onCrash, onPause } = display("replay");
    const unsafe = "\x1b[2J\x1b]0;title\x07\r\n\u202e\x9b2J";
    const replay = entry(1, { detail: unsafe + "Recovered", host: unsafe + "host" });
    board.append(replay);
    board.key("space");
    board.key("k");
    expect(onCrash).not.toHaveBeenCalled();
    expect(onPause).not.toHaveBeenCalled();
    expect(screen()).toContain("Recovered");
    expect(screen()).not.toMatch(/[\x1b\x07\r\u202e\x9b]/u);
    expect(logLine(unsafe, replay)).not.toMatch(/\p{C}/u);
    expect(logLine(unsafe, replay)).toContain("Recovered");
  });

  it("fits a narrow terminal and exposes long details by scrolling", () => {
    const { board } = display();
    board.append(entry(1, { detail: "界".repeat(180) + " final marker" }));
    expect(board.screen(24, 3)).toContain("Enlarge");
    for (const rows of [9, 12, 16, 20, 24]) {
      const lines = board.screen(41, rows).split("\n");
      expect(lines.length).toBeLessThanOrEqual(rows);
      for (const line of lines) expect(line.replace(/界/g, "xx").length).toBeLessThan(41);
    }
    expect(board.screen(41, 16)).not.toContain("final marker");
    for (let i = 0; i < 20; i++) board.key("pagedown");
    expect(board.screen(41, 16)).toContain("final marker");
    board.key("pageup");
    expect(board.screen(41, 16)).not.toContain("final marker");
  });

  it("prints one complete line per event in log mode without taking over the terminal", () => {
    const output: string[] = [];
    const stream = vi.spyOn(process.stdout, "write").mockImplementation(value => {
      output.push(String(value));
      return true;
    });
    const onQuit = vi.fn();
    try {
      const log = inspector({ mode: "log", runId: "factory-1", onCrash: vi.fn(), onPause: vi.fn(), onQuit });
      log.append(entry(1, { detail: "One\ntwo", host: "host", digest: artifact }));
      log.finish();
      log.close();
    } finally {
      stream.mockRestore();
    }
    expect(output).toEqual([
      `factory-1  #1  at=1700000001500  build  attempt=1  claimed  host=host  digest=${artifact}  One two\n`,
    ]);
    expect(onQuit).not.toHaveBeenCalled();
  });
});
