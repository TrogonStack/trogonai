import { BrowserMachine } from '../src/index.js';
import { openImage } from './local-image.js';
import { packageMirror } from './local-mirror.js';

const element = (id) => document.getElementById(id);
const transcript = element('transcript');
const picker = element('machines');
const sessions = new Map();
const mirrorDirectory = element('mirror-directory');
const clearMirror = element('clear-mirror');
let selected;
let nextId = 1;
let download;

function controls() {
  element('configuration').disabled = sessions.size > 0;
  element('machine-picker').hidden = sessions.size < 2;
  element('stop').disabled = !selected;
  element('fork').disabled = !selected?.machine || selected.saving;
  element('save').disabled = !selected?.machine || selected.saving;
  for (const id of ['input', 'send', 'interrupt']) element(id).disabled = !selected?.machine;
  element('status').textContent = selected?.machine ? 'Running' : selected ? 'Starting' : 'Stopped';
}

function select(session) {
  if (selected) selected.draft = element('input').value;
  selected = session;
  picker.value = session.id;
  transcript.replaceChildren(session.output);
  transcript.scrollTop = transcript.scrollHeight;
  element('input').value = session.draft;
  element('feedback').textContent = session.feedback;
  controls();
}

picker.addEventListener('change', () => select(sessions.get(picker.value)));

function displayOptions() {
  const mode = element('source').value;
  element('restore').hidden = mode !== 'checkpoint';
  element('checkpoint').required = mode === 'checkpoint';
  element('boot-settings').hidden = mode !== 'cold';
  element('memory').disabled = mode !== 'cold';
  element('arguments').disabled = mode !== 'cold';
}
element('source').addEventListener('change', displayOptions);
mirrorDirectory.addEventListener('change', () => {
  clearMirror.hidden = !mirrorDirectory.files.length;
});
function clearMirrorSelection() {
  mirrorDirectory.value = '';
  clearMirror.hidden = true;
}
clearMirror.addEventListener('click', clearMirrorSelection);

async function launch(open, parent) {
  const id = String(nextId++);
  const session = {
    id,
    controller: new AbortController(),
    output: document.createTextNode(''),
    machine: undefined,
    saving: false,
    draft: '',
    feedback: '',
  };
  const option = new Option(parent ? 'Machine ' + id + ' (fork of ' + parent.id + ')' : 'Machine ' + id, id);
  sessions.set(id, session);
  picker.add(option);
  select(session);
  const decoder = new TextDecoder();
  let message = '';
  try {
    session.machine = await open({
      signal: session.controller.signal,
      onConsole(bytes) {
        const follow =
          selected === session && transcript.scrollHeight - transcript.scrollTop - transcript.clientHeight < 4;
        session.output.appendData(decoder.decode(bytes, { stream: true }).replaceAll('\r', ''));
        if (session.output.length > 256 * 1024) session.output.deleteData(0, session.output.length - 256 * 1024);
        if (follow) transcript.scrollTop = transcript.scrollHeight;
      },
    });
    controls();
    if (selected === session) element('input').focus();
    const exit = await session.machine.closed;
    if (exit.kind === 'error') throw exit.error;
    if (exit.kind === 'halted') {
      const opcode =
        exit.instruction === undefined ? '' : ' (opcode 0x' + exit.instruction.toString(16).padStart(8, '0') + ')';
      message =
        'Guest halted (' +
        exit.reason +
        ') at PC 0x' +
        exit.programCounter.toString(16) +
        ' after ' +
        exit.instructions +
        ' instructions' +
        opcode +
        '.';
    }
  } catch (error) {
    if (!session.controller.signal.aborted) message = error?.message || 'Machine startup failed';
  } finally {
    sessions.delete(id);
    option.remove();
    if (selected === session) {
      const survivor = sessions.get(parent?.id) || sessions.values().next().value;
      if (survivor) {
        if (message) survivor.feedback = 'Machine ' + id + ': ' + message;
        select(survivor);
      } else {
        selected = undefined;
        element('feedback').textContent = message;
        element('input').value = '';
      }
    }
    controls();
  }
}

element('setup').addEventListener('submit', (event) => {
  event.preventDefault();
  if (sessions.size) return;
  void launch(async (options) => {
    const network = packageMirror(mirrorDirectory.files);
    const image = await openImage(element('directory').files);
    const source = element('source').value;
    let boot;
    if (source === 'cold') {
      boot = {
        kind: 'cold',
        kernel: image.file('kernel'),
        initrd: image.file('initrd.cpio.gz'),
        initrdGzip: true,
        arguments: element('arguments').value,
        memoryMiB: element('memory').valueAsNumber,
        entropy: 'darwin-xnu',
      };
    } else if (source === 'warm') {
      boot = { kind: 'bootSnapshot', state: image.file('snapshot.kwsn') };
    } else {
      boot = { kind: 'checkpoint', state: element('checkpoint').files[0] };
    }
    const machine = await BrowserMachine.open(image.assets, boot, {
      ...options,
      network,
      metal: element('metal').checked ? { sharedMemoryMiB: 64 } : undefined,
    });
    clearMirrorSelection();
    return machine;
  });
});

element('fork').addEventListener('click', () => {
  const parent = selected;
  if (parent?.machine && !parent.saving) void launch((options) => parent.machine.fork(options), parent);
});
element('stop').addEventListener('click', () => {
  if (selected?.machine && !confirm('Stop this machine and discard work since its last saved checkpoint?')) return;
  selected?.controller.abort();
});
element('command').addEventListener('submit', (event) => {
  event.preventDefault();
  if (!selected?.machine) return;
  selected.machine.write(element('input').value + '\r');
  element('input').value = '';
  element('input').focus();
});
element('interrupt').addEventListener('click', () => selected?.machine?.write(Uint8Array.of(3)));
element('save').addEventListener('click', async () => {
  const session = selected;
  if (!session?.machine || session.saving) return;
  session.saving = true;
  controls();
  try {
    const checkpoint = await session.machine.checkpoint();
    if (download) URL.revokeObjectURL(download);
    download = URL.createObjectURL(checkpoint);
    const link = document.createElement('a');
    link.href = download;
    link.download = 'darwin-' + new Date().toISOString().replaceAll(':', '-') + '.trgvm';
    link.click();
    session.feedback = 'Checkpoint download requested.';
  } catch (error) {
    session.feedback = error.message;
  } finally {
    session.saving = false;
    if (selected === session) element('feedback').textContent = session.feedback;
    controls();
  }
});
window.addEventListener('beforeunload', (event) => {
  if (sessions.size) event.preventDefault();
});
displayOptions();
controls();
