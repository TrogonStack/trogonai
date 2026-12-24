import { spawn, execFileSync } from 'node:child_process';
import { appendFileSync, closeSync, fstatSync, openSync } from 'node:fs';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';

import { nodeCommand } from './owned-browser-node-command.js';

export class BrowserCustodyError extends Error {
  constructor(kind) {
    super('Browser process custody failed: ' + kind);
    this.name = 'BrowserCustodyError';
    this.kind = kind;
  }
}

function membersOf(group, platform) {
  const darwin = platform === 'darwin';
  const fields = 'pid=,ppid=,pgid=,state=,lstart=,comm=';
  const args = darwin ? ['-g', String(group), '-o', fields] : ['-axo', fields];
  let output;
  try {
    output = execFileSync('/bin/ps', args, {
      encoding: 'utf8',
      timeout: 500,
      maxBuffer: 4 << 20,
      stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...process.env, LC_ALL: 'C', ...(darwin ? { COMMAND_MODE: 'unix2003' } : {}) },
    });
  } catch (error) {
    if (
      darwin &&
      error.status === 1 &&
      error.signal === null &&
      error.stdout?.length === 0 &&
      error.stderr?.length === 0
    )
      return [];
    throw error;
  }
  const members = [];
  for (const line of output.split('\n')) {
    const match = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\S+)\s+(\w+\s+\w+\s+\d+\s+[\d:]+\s+\d{4})\s+(.+)$/.exec(line);
    if (match && Number(match[3]) === group) {
      members.push({
        pid: Number(match[1]),
        parentPid: Number(match[2]),
        group: Number(match[3]),
        state: match[4],
        start: match[5].replace(/\s+/g, ' '),
        executable: match[6],
      });
    }
  }
  return members;
}

export function sameProcess(left, right) {
  return (
    left.pid === right.pid &&
    left.group === right.group &&
    left.start === right.start &&
    left.executable === right.executable
  );
}

export class OwnedBrowserProcess {
  #group;
  #known = [];
  #absent = false;
  #closed = false;
  #interval;
  #stop;
  #fd;
  #onCustody;
  #samplingFailure;
  #terminateGraceMs;
  #killGraceMs;
  #ownerPid;
  #recordCount = 0;
  #recordLimit;
  #logBound = false;
  #platform;
  #persistentLeader = false;
  #browserSettled = false;
  #stopping = false;
  #leaderReleased = false;

  constructor(
    executable,
    args,
    {
      platform = process.platform,
      terminateGraceMs = 5000,
      killGraceMs = 2000,
      custodyPath = process.env.SANDBOX_BROWSER_CUSTODY,
      onCustody,
      recordedGroup,
      custodyRecordLimit = 4096,
      persistentGroupLeader = false,
      debuggingPipe = false,
    } = {},
  ) {
    if (!(terminateGraceMs > 0 && terminateGraceMs <= 5000 && killGraceMs > 0 && killGraceMs <= 2000)) {
      throw new BrowserCustodyError('invalid-cleanup-bound');
    }
    if (!Number.isSafeInteger(custodyRecordLimit) || custodyRecordLimit < 1 || custodyRecordLimit > 4096) {
      throw new BrowserCustodyError('invalid-custody-record-bound');
    }
    this.#recordLimit = custodyRecordLimit;
    this.#platform = platform;
    this.#onCustody = onCustody;
    this.#terminateGraceMs = terminateGraceMs;
    this.#killGraceMs = killGraceMs;
    if (recordedGroup) {
      const { ownerPid, group, members, scope } = recordedGroup;
      if (
        !Number.isSafeInteger(group) ||
        group <= 1 ||
        group !== ownerPid ||
        scope !== 'owned-process-group' ||
        !Array.isArray(members) ||
        !members.length ||
        members.some(
          (member) =>
            member.group !== group ||
            !Number.isSafeInteger(member.pid) ||
            member.pid <= 1 ||
            typeof member.start !== 'string' ||
            !member.start ||
            typeof member.executable !== 'string' ||
            !member.executable,
        )
      ) {
        throw new BrowserCustodyError('invalid-custody-record');
      }
      this.scope = scope;
      this.#fd = custodyPath ? openSync(custodyPath, 'a', 0o600) : undefined;
      this.#group = group;
      this.#ownerPid = ownerPid;
      this.#known = members.map(({ pid, parentPid, group, state, start, executable }) => ({
        pid,
        parentPid,
        group,
        state,
        start,
        executable,
      }));
      this.#closed = true;
      return;
    }
    this.#fd = custodyPath ? openSync(custodyPath, 'a', 0o600) : undefined;
    this.scope = platform === 'win32' ? 'direct-child-only' : 'owned-process-group';
    this.#persistentLeader = persistentGroupLeader && this.scope === 'owned-process-group';
    const command = this.#persistentLeader
      ? nodeCommand([
          fileURLToPath(new URL('./owned-browser-leader.mjs', import.meta.url)),
          debuggingPipe ? 'debugging-pipe' : 'ignore',
          executable,
          ...args,
        ])
      : { executable, args };
    const stdio = ['ignore', 'ignore', 'ignore'];
    if (debuggingPipe) stdio.push('pipe', 'pipe');
    if (this.#persistentLeader) stdio.push('ipc');
    this.child = spawn(command.executable, command.args, {
      stdio: stdio.length === 3 ? 'ignore' : stdio,
      detached: platform !== 'win32',
    });
    this.#ownerPid = this.child.pid;
    this.#group = this.scope === 'owned-process-group' ? this.child.pid : undefined;
    this.child.once('error', (error) => this.#record({ event: 'spawn-error', code: error.code }));
    this.child.once('close', () => {
      this.#closed = true;
    });
    this.child.once('exit', () => this.#sample());
    if (this.#persistentLeader) {
      this.child.on('message', (message) => {
        if (message?.event === 'browser-exit') {
          this.#browserSettled = true;
          this.#sample();
          this.child.emit('browser-exit', message.code, message.signal);
        } else if (message?.event === 'browser-spawn-error') {
          this.#browserSettled = true;
          const error = new Error('Browser executable failed to spawn');
          error.code = message.code;
          this.child.emit('error', error);
          this.#sample();
        }
      });
    }
    if (this.#group) {
      this.#sample();
      this.#interval = setInterval(() => this.#sample(), 250);
    }
  }

  static fromCustody(record, options = {}) {
    return new OwnedBrowserProcess(undefined, undefined, { ...options, recordedGroup: record });
  }

  #record(event) {
    if (this.#logBound) return;
    const record = { ...event, ownerPid: this.#ownerPid, group: this.#group, scope: this.scope };
    const line = JSON.stringify(record) + '\n';
    const open = this.#fd !== undefined && this.#fd !== null;
    if (
      this.#recordCount >= this.#recordLimit ||
      (open && fstatSync(this.#fd).size + Buffer.byteLength(line) > (4 << 20) - 1024)
    ) {
      this.#logBound = true;
      this.#samplingFailure = new BrowserCustodyError('custody-log-bound');
      const bounded = { event: 'custody-log-bound', ownerPid: this.#ownerPid, group: this.#group, scope: this.scope };
      const finalLine = JSON.stringify(bounded) + '\n';
      if (open && fstatSync(this.#fd).size + Buffer.byteLength(finalLine) <= 4 << 20)
        appendFileSync(this.#fd, finalLine);
      this.#onCustody?.(bounded);
      return;
    }
    this.#recordCount++;
    if (open) appendFileSync(this.#fd, line);
    this.#onCustody?.(record);
  }

  #present() {
    if (this.#absent || !this.#group) return false;
    try {
      process.kill(-this.#group, 0);
      return true;
    } catch (error) {
      if (error.code === 'EPERM') {
        this.#record({ event: 'group-liveness-unconfirmed', code: error.code });
        return true;
      }
      if (error.code !== 'ESRCH') throw error;
      this.#absent = true;
      this.#record({ event: 'group-absent' });
      return false;
    }
  }

  capture() {
    return this.#capture(false);
  }

  #knownBirth(member) {
    return this.#known.some(
      (known) => known.pid === member.pid && known.group === member.group && known.start === member.start,
    );
  }

  #observation(members) {
    const leader = members.find((member) => member.pid === this.#ownerPid);
    return {
      memberCount: members.length,
      directChildLive: !!this.child && !this.#closed && this.child.exitCode === null && this.child.signalCode === null,
      leaderKnownBirth: !!leader && this.#knownBirth(leader),
      knownBirths: members
        .filter((member) => this.#knownBirth(member))
        .map((member) => ({
          pid: member.pid,
          start: member.start,
          state: member.state,
          executableChanged: !this.#known.some((known) => sameProcess(known, member)),
        })),
      unknownBirths: members
        .filter((member) => !this.#knownBirth(member))
        .map((member) => ({
          pid: member.pid,
          parentPid: member.parentPid,
          start: member.start,
          state: member.state,
          knownPid: this.#known.some((known) => known.pid === member.pid),
        })),
    };
  }

  #capture(observationOnly) {
    if (!this.#present()) return [];
    const members = membersOf(this.#group, this.#platform);
    if (members.length === 0 && !this.#present()) return [];
    const leader = members.find((member) => member.pid === this.#ownerPid);
    const liveChild = this.child && !this.#closed && this.child.exitCode === null && this.child.signalCode === null;
    const anchored = this.#known.some((known) => members.some((member) => sameProcess(known, member)));
    const directChildAnchor = liveChild && leader && (this.#known.length === 0 || this.#knownBirth(leader));
    if (!anchored && !directChildAnchor) {
      if (observationOnly && this.#known.length > 0 && members.every((member) => this.#knownBirth(member))) {
        this.#record({
          event: 'group-members-unconfirmed',
          kind: members.length ? 'known-birth-membership' : 'empty-metadata',
          observation: this.#observation(members),
        });
        return [];
      }
      const error = new BrowserCustodyError('unverified-group-identity');
      error.observation = this.#observation(members);
      throw error;
    }
    const observation = !anchored && this.#known.length > 0 ? this.#observation(members) : undefined;
    this.#known = members;
    this.#record({ event: 'owned-members', members, ...(observation ? { observation } : {}) });
    return members;
  }

  #sample() {
    if (!this.#group || this.#fd === null) return;
    try {
      const members = this.#capture(true);
      if (
        this.#persistentLeader &&
        this.#stopping &&
        this.#browserSettled &&
        !this.#leaderReleased &&
        members.length === 1 &&
        members[0].pid === this.#ownerPid &&
        this.child.connected &&
        this.child.exitCode === null &&
        this.child.signalCode === null
      ) {
        this.#leaderReleased = true;
        this.child.send({ event: 'release-leader' }, (error) => {
          if (error) {
            this.#samplingFailure = error;
            this.#record({ event: 'sampling-error', kind: error.code ?? error.name });
          }
        });
      }
    } catch (error) {
      this.#samplingFailure = error;
      this.#record({
        event: 'sampling-error',
        kind: error.kind ?? error.code ?? error.name,
        observation: error.observation,
      });
    }
  }

  #signal(signal) {
    if (this.scope === 'direct-child-only') {
      if (this.child.exitCode === null && this.child.signalCode === null) {
        this.#record({ event: 'direct-child-signal', signal });
        this.child.kill(signal);
      }
      return;
    }
    if (!this.#present()) return;
    if (this.capture().length === 0) return;
    this.#record({ event: 'group-signal', signal });
    try {
      process.kill(-this.#group, signal);
    } catch (error) {
      if (error.code !== 'ESRCH') throw error;
      this.#present();
    }
  }

  async #wait(milliseconds) {
    const deadline = performance.now() + milliseconds;
    do {
      const absent = this.scope === 'owned-process-group' ? !this.#present() : this.#closed;
      if (absent && this.#closed) return true;
      await delay(Math.min(10, Math.max(0, deadline - performance.now())));
    } while (performance.now() < deadline);
    return false;
  }

  stop() {
    this.#stop ??= this.#teardown();
    return this.#stop;
  }

  async #teardown() {
    try {
      this.#stopping = true;
      this.#signal('SIGTERM');
      if (!(await this.#wait(this.#terminateGraceMs))) {
        this.#signal('SIGKILL');
        if (!(await this.#wait(this.#killGraceMs))) throw new BrowserCustodyError('teardown-deadline');
      }
      if (this.#samplingFailure) throw this.#samplingFailure;
      const result = {
        event: 'cleanup-complete',
        parentClosed: this.child ? this.#closed : null,
        groupAbsent: this.#group ? this.#absent : null,
      };
      this.#record(result);
      if (this.#samplingFailure) throw this.#samplingFailure;
      return { ...result, scope: this.scope };
    } catch (error) {
      this.#record({ event: 'cleanup-failed', kind: error.kind ?? error.code ?? error.name });
      throw error;
    } finally {
      clearInterval(this.#interval);
      if (this.#fd !== undefined && this.#fd !== null) closeSync(this.#fd);
      this.#fd = null;
    }
  }
}
