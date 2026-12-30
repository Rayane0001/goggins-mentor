// Quick journal capture, paper scan upload, and voice-note upload (offline-safe).
import { $, api } from './core.js';
import { readBase64 } from './attach.js';
import { enqueue } from './offline.js';

function setStatus(text, isError = false) {
  const el = $('capture-status');
  el.hidden = !text;
  el.textContent = text;
  if (isError) el.dataset.state = 'error';
  else el.removeAttribute('data-state');
}

$('capture-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const input = $('capture-input');
  const text = input.value.trim();
  if (!text) return;
  const key = crypto.randomUUID();
  setStatus('Saving…');
  try {
    await api('POST', '/capture', { text }, key);
    input.value = '';
    setStatus('Captured to today’s journal.');
  } catch (err) {
    if (err.kind === 'unreachable') {
      await enqueue('POST', '/capture', { text }, key);
      input.value = '';
      setStatus('Saved offline — will sync when connected.');
      return;
    }
    setStatus(err.message, true);
  }
});

async function uploadMedia(kind, fileInput, label) {
  const file = fileInput.files?.[0];
  if (!file) return;
  fileInput.value = '';
  setStatus(`Sending ${label}…`);
  try {
    const media_b64 = await readBase64(file);
    const payload = {
      items: [{
        kind,
        external_id: `${kind}-${Date.now()}-${file.name}`,
        subject: file.name,
        filename: file.name,
        media_b64,
      }],
    };
    await api('POST', '/ingest/phone', payload);
    setStatus(`${label} uploaded.`);
  } catch (err) {
    if (err.kind === 'unreachable') {
      setStatus(`Offline: cannot upload ${label} yet.`, true);
      return;
    }
    setStatus(err.message, true);
  }
}

$('scan-input').addEventListener('change', () => uploadMedia('scan', $('scan-input'), 'scan'));
$('voice-note-input').addEventListener('change', () => uploadMedia('voice_note', $('voice-note-input'), 'voice note'));
