// The Coordinator's first-choice engine picker rendered in the chat composer.
import { $, PAIRING_KINDS, api, effortLabel, joinEngine, modelsOf, selectField, splitEngine } from './core.js';

let catalog = null;
let saved = null;
const coordinator = (roles) => roles.find((r) => r.role === 'coordinator');
const subscription = (id) => catalog?.subscriptions.find((s) => s.id === id);

/** Active Coordinator subscription label for privacy notices (e.g. "Google" or "Anthropic"). */
export function activeProviderName() {
  const sub = saved && coordinator(saved.roles)?.chain[0]?.subscription;
  if (sub === 'claude') return 'Anthropic';
  if (sub === 'agy') return 'Google';
  return 'the configured model provider';
}

function engineStatus(text) {
  $('engine-status').textContent = text;
  $('engine-status').hidden = !text;
}

/** Read the catalog and settings anew; called whenever the chat is shown. */
export async function loadEngine() {
  const [cat, set] = await Promise.allSettled([api('GET', '/catalog'), api('GET', '/settings')]);
  catalog = cat.value ?? null;
  saved = set.value ?? null;
  const err = set.reason ?? cat.reason;
  engineStatus(!err || PAIRING_KINDS.includes(err.kind) ? ''
    : saved ? 'goggins could not list the models right now, so the model cannot be changed. Open the chat again to retry.'
    : `goggins could not read its engine settings: ${err.message}`);
  renderEngine();
}

export function renderEngine() {
  const engine = saved && coordinator(saved.roles)?.chain[0];
  $('engine').hidden = !engine;
  if (!engine) return;
  const sub = subscription(engine.subscription);
  const { model, effort } = splitEngine(engine, sub);
  const efforts = (sub && modelsOf(sub).find((m) => m.id === model)?.efforts) ?? (effort ? [effort] : []);
  const subs = catalog ? (catalog.roles.find((r) => r.role === 'coordinator')?.subscriptions ?? []).map(subscription).filter(Boolean) : [];
  const pick = (id, label, title, value, options, onChange) => {
    const field = selectField(id, label, value, options, onChange);
    field.firstChild.className = 'visually-hidden';
    Object.assign(field.lastChild, { title, disabled: !catalog });
    return field;
  };
  const value = `${engine.subscription}|${model}`;
  $('engine').replaceChildren(pick('engine-model', 'Model', 'The model goggins answers with in every chat. Fallbacks are in Agents.', value,
    catalog ? subs.map((s) => [s.label, modelsOf(s).map((m) => [`${s.id}|${m.id}`, m.label])]) : [[value, model]],
    (v) => { const [id, m] = v.split('|'); setEngine(joinEngine(subscription(id), m, effort)); }));
  if (efforts.length) {
    $('engine').append(pick('engine-effort', 'Effort', 'How much the model thinks before it answers.', effort,
      efforts.map((e) => [e, effortLabel(e)]), (v) => setEngine(joinEngine(sub, model, v))));
  }
}

async function setEngine(engine) {
  const roles = structuredClone(saved.roles);
  const role = coordinator(roles);
  const label = (e) => `${e.subscription} ${e.model}`;
  role.chain = [engine, ...role.chain.slice(1).filter((e) => label(e) !== label(engine))];
  $('engine').setAttribute('aria-busy', 'true');
  try {
    saved = await api('PUT', '/settings', { roles });
    engineStatus('');
  } catch (err) {
    engineStatus(PAIRING_KINDS.includes(err.kind) ? '' : `The model was not changed: ${err.message}`);
  }
  $('engine').removeAttribute('aria-busy');
  renderEngine();
}
