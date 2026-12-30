// Files sent with a message: picked, pasted or dropped, kept on the computer goggins runs on.
import { $, api, el, icon } from './core.js';
import { chat } from './store.js';

// The daemon takes 16 MB a request, and base64 grows a file by a third.
const MAX_BYTES = 11 * 1024 * 1024;
// What waits to be sent, per chat.
const waiting = new Map();
const mine = () => waiting.get(chat.id) ?? [];

export const attachedFiles = () => mine().filter((f) => f.path);
export const uploading = () => mine().some((f) => !f.path);

export function setAttached(files) {
  waiting.set(chat.id, files);
  renderAttached();
}

/** Take the files for the message being sent. */
export function takeAttached() {
  say('');
  const files = attachedFiles().map(({ name, path }) => ({ name, path }));
  setAttached([]);
  return files;
}

export function readBase64(file) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(',', 2)[1] ?? '');
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(file);
  });
}

function say(text) {
  $('attach-status').textContent = text;
  $('attach-status').hidden = !text;
}

/** One file as a chip, with a way to take it off while it has not been sent. */
export function fileChip(file, onRemove) {
  const chip = el('li', 'chip');
  chip.append(icon('file'), el('span', 'chip-name', file.name));
  if (!onRemove) return chip;
  if (!file.path) chip.append(el('span', 'm-hint', 'Sending…'));
  const off = el('button', 'chip-off');
  off.type = 'button';
  off.setAttribute('aria-label', `Remove ${file.name}`);
  off.append(icon('close'));
  off.addEventListener('click', onRemove);
  chip.append(off);
  return chip;
}

export function renderAttached() {
  $('attached').replaceChildren(...mine().map((f) => fileChip(f, () => setAttached(mine().filter((x) => x !== f)))));
  $('attached').hidden = !mine().length;
  document.dispatchEvent(new Event('attachchange'));
}

export async function attach(files) {
  say('');
  const id = chat.id;
  await Promise.all([...files].map(async (file) => {
    if (file.size > MAX_BYTES) return say(`${file.name} is over 11 MB, too big to attach.`);
    const entry = { name: file.name || 'pasted image.png', path: null };
    waiting.set(id, [...(waiting.get(id) ?? []), entry]);
    renderAttached();
    try {
      const kept = await api('POST', '/attachments', { name: entry.name, data_b64: await readBase64(file) });
      Object.assign(entry, { name: kept.name, path: kept.path });
    } catch (err) {
      waiting.set(id, (waiting.get(id) ?? []).filter((f) => f !== entry));
      say(`${entry.name} was not attached: ${err.message}`);
    }
    renderAttached();
  }));
}

$('attach-btn').addEventListener('click', () => $('attach-input').click());
$('attach-input').addEventListener('change', () => {
  attach($('attach-input').files);
  $('attach-input').value = '';
});
$('prompt-input').addEventListener('paste', (event) => {
  if (!event.clipboardData?.files.length) return;
  event.preventDefault();
  attach(event.clipboardData.files);
});
const view = $('view-chat');
const holdsFiles = (event) => event.dataTransfer?.types.includes('Files');
view.addEventListener('dragover', (event) => {
  if (!holdsFiles(event)) return;
  event.preventDefault();
  view.setAttribute('data-drop', '');
});
view.addEventListener('dragleave', (event) => { if (!view.contains(event.relatedTarget)) view.removeAttribute('data-drop'); });
view.addEventListener('drop', (event) => {
  if (!holdsFiles(event)) return;
  event.preventDefault();
  view.removeAttribute('data-drop');
  attach(event.dataTransfer.files);
});
