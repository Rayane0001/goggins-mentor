import { $, DEFAULT_URL, invoke, pair, settings } from './core.js';
import { screen } from './nav.js';
import { syncNow } from './offline.js';
import { loadPrivacy } from './privacy.js';

/** The Goggins installed on this computer, as {token, url}; fails on the phone or where it is not installed. */
const localDaemon = () => invoke('local_daemon');

/** On the desktop, pair with the local Goggins so nothing needs pasting. */
export async function adoptLocal() {
  if (settings().token) return;
  try {
    const { token, url } = await localDaemon();
    pair(url || DEFAULT_URL, token, null, 'local');
  } catch {
    // Phone, or Goggins not installed here: the person pastes the key in Settings.
  }
}

function showConnection() {
  $('connection-state').textContent = !$('setup-banner').hidden ? 'Not connected'
    : localStorage.getItem('goggins.source') === 'local' ? 'This computer'
    : settings().serverUrl.replace(/^https?:\/\//, '');
}

function fill() {
  $('server-url').value = settings().serverUrl;
  $('api-token').value = settings().token;
  $('settings-saved').hidden = true;
  $('settings-error').hidden = true;
  $('settings-source').hidden = localStorage.getItem('goggins.source') !== 'local';
  showConnection();
}

screen('settings', {
  enter: async () => {
    fill();
    $('connection').open = !$('setup-banner').hidden;
    // Its request says whether the pairing works.
    await loadPrivacy();
    showConnection();
  },
});
$('setup-banner').querySelector('button').addEventListener('click', () => { $('connection').open = true; });

$('settings-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  let serverUrl = ($('server-url').value.trim() || DEFAULT_URL).replace(/\/+$/, '');
  let token = $('api-token').value.trim();
  let source = 'manual';
  const error = $('settings-error');
  const show = (text) => { error.textContent = text; error.hidden = !text; };
  $('settings-saved').hidden = true;
  show('');
  // An empty key on the desktop means the Goggins of this computer.
  if (!token) {
    try {
      ({ token, url: serverUrl } = await localDaemon());
      source = 'local';
    } catch {
      return show('Paste the pairing key: the output of "goggins token" on the computer that runs Goggins.');
    }
  }
  // Try the pair before keeping it: the Rust side refuses an address that is not Goggins's own.
  try {
    await invoke('daemon_request', { serverUrl, token, method: 'GET', path: '/activity?since=9999999999' });
  } catch (err) {
    const message = err?.message || String(err);
    // A refused key or address is never kept; an unreachable computer may only be off.
    if (err?.kind !== 'unreachable') return show(message);
    pair(serverUrl, token, message, source);
    fill();
    return show(`Saved, but not connected: ${message}`);
  }
  pair(serverUrl, token, null, source);
  fill();
  $('settings-saved').hidden = false;
  // Also starts the phone's background service.
  syncNow();
});
