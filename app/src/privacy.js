// Settings: screen privacy toggle (names active provider), EOS silence tuning, early transcription, Android sources.
import { $, api, settings } from './core.js';
import { activeProviderName } from './engine-picker.js';
import { EARLY_TX_KEY, EOS_KEY } from './voice-capture.js';

let screenEnabled = true;
let fullRights = true;

const RIGHTS_HINT = $('full-rights-hint').textContent;

function renderPrivacy() {
  $('full-rights-btn').setAttribute('aria-pressed', String(fullRights));
  $('full-rights-hint').textContent = RIGHTS_HINT;
  $('screen-privacy-btn').setAttribute('aria-pressed', String(screenEnabled));
  $('screen-privacy-hint').textContent = `When you ask, sends a picture of your screen to ${activeProviderName()}.`;
}

export async function loadPrivacy() {
  const eos = $('eos-select');
  eos.value = localStorage.getItem(EOS_KEY) || '1.2';
  $('early-tx-btn').setAttribute('aria-pressed', String(localStorage.getItem(EARLY_TX_KEY) === '1'));

  const androidBox = $('android-sources-field');
  androidBox.hidden = !window.GogginsAndroid;

  if (!settings().token) {
    renderPrivacy();
    return;
  }
  try {
    const prefs = await api('GET', '/prefs');
    screenEnabled = prefs?.screen_enabled !== 'false';
    fullRights = prefs?.full_rights !== 'false';
  } catch {}
  renderPrivacy();
}

$('full-rights-btn').addEventListener('click', async () => {
  fullRights = !fullRights;
  renderPrivacy();
  try {
    await api('PUT', '/prefs', { full_rights: String(fullRights) });
  } catch (err) {
    fullRights = !fullRights;
    renderPrivacy();
    $('full-rights-hint').textContent = `Could not save full-rights setting: ${err.message}`;
  }
});

$('screen-privacy-btn').addEventListener('click', async () => {
  screenEnabled = !screenEnabled;
  renderPrivacy();
  try {
    await api('PUT', '/prefs', { screen_enabled: String(screenEnabled) });
  } catch (err) {
    screenEnabled = !screenEnabled;
    renderPrivacy();
    $('screen-privacy-hint').textContent = `Could not save privacy setting: ${err.message}`;
  }
});

$('eos-select').addEventListener('change', () => {
  localStorage.setItem(EOS_KEY, $('eos-select').value);
});

$('early-tx-btn').addEventListener('click', () => {
  const next = localStorage.getItem(EARLY_TX_KEY) !== '1';
  localStorage.setItem(EARLY_TX_KEY, next ? '1' : '0');
  $('early-tx-btn').setAttribute('aria-pressed', String(next));
});

$('android-sync-btn').addEventListener('click', async () => {
  const status = $('android-sources-status');
  status.hidden = false;
  if (!window.GogginsAndroid) {
    status.textContent = 'Phone sources run inside the Android app.';
    return;
  }
  if (window.GogginsAndroid.askPhoneSources()) {
    status.textContent = 'Answer Android, then tap Sync again.';
    return;
  }
  try {
    const since = Number(localStorage.getItem('goggins.lastPhoneIngest') || 0);
    const items = [];
    for (const n of JSON.parse(window.GogginsAndroid.drainNotifications() || '[]')) items.push(n);
    for (const s of JSON.parse(window.GogginsAndroid.readSms(since) || '[]')) items.push(s);
    for (const c of JSON.parse(window.GogginsAndroid.readCallLog(since) || '[]')) items.push(c);
    if (!items.length) {
      status.textContent = 'No new SMS, calls, or notifications.';
      return;
    }
    const res = await api('POST', '/ingest/phone', { items });
    localStorage.setItem('goggins.lastPhoneIngest', String(Date.now()));
    status.textContent = `Synced ${res.stored} phone item(s).`;
  } catch (err) {
    status.textContent = err.message;
  }
});
