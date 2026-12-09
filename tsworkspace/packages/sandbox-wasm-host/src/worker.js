import { CoreMachine } from './machine.js';

let machine;
let waitingForConsole = false;
let halted;
let timer;
// A dedicated worker only receives messages from the document that created
// it. Chromium reports an empty origin for those messages; other engines
// report the creating document's origin.
const messageOrigins = ['', self.location.origin];

function fail(error) {
  self.postMessage({ kind: 'failed', message: error instanceof Error ? error.message : String(error) });
  clearTimeout(timer);
  self.close();
}

async function step() {
  try {
    const batch = await machine.step();
    if (batch.halted) halted = batch.exit;
    if (batch.output) {
      waitingForConsole = true;
      self.postMessage({ kind: 'console', bytes: batch.output }, [batch.output.buffer]);
    }
    if (!waitingForConsole) schedule(batch.reason === 1 ? 4 : 0);
  } catch (error) {
    fail(error);
  }
}

function schedule(delay) {
  if (halted !== undefined) {
    self.postMessage(halted);
    machine.close();
    self.close();
    return;
  }
  timer = setTimeout(step, delay);
}

self.onmessage = async (event) => {
  if (!messageOrigins.includes(event.origin)) return;
  const { data } = event;
  try {
    switch (data.kind) {
      case 'open':
        machine = await CoreMachine.open(data.assets, data.boot, data.devices);
        self.postMessage({ kind: 'ready' });
        schedule(0);
        break;
      case 'consumed':
        if (waitingForConsole) {
          waitingForConsole = false;
          schedule(0);
        }
        break;
      case 'input':
        machine.write(data.bytes);
        break;
      case 'snapshot':
        try {
          const state = await machine.snapshot();
          self.postMessage({ kind: 'snapshot', id: data.id, state });
        } catch (error) {
          self.postMessage({ kind: 'snapshotError', id: data.id, message: error.message });
        }
        break;
      default:
        throw new TypeError('Unexpected machine request');
    }
  } catch (error) {
    fail(error);
  }
};
