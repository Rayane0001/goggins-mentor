// Approvals: each waiting one stands behind the stop bar.
import { $, api, el, showError, when } from './core.js';
import { screen } from './nav.js';
import { enqueue, updateApprovalsBadge } from './offline.js';

function renderApprovals(list) {
  const root = $('approvals-list');
  root.textContent = '';
  updateApprovalsBadge(list);
  if (!list.length) {
    const empty = el('div', 'm-block');
    empty.dataset.state = 'empty';
    empty.append(el('p', 'm-prose', 'Nothing waiting for your approval.'));
    root.append(empty);
    return;
  }
  // One yellow button per screen: the first that waits.
  const first = list.find((a) => a.status === 'pending');
  root.append(...list.map((a) => approvalCard(a, a === first, loadApprovals)));
}

/** One approval: what it would do, and the two answers while it waits. */
export function approvalCard(a, first, onDecided) {
  const card = el('article', 'm-block approval-card');
  card.dataset.state = a.status === 'pending' ? 'attention' : a.status === 'failed' || a.status === 'denied' ? 'error' : 'verified';
  const meta = el('div', 'm-byline');
  meta.append(
    el('span', 'm-caption', `${a.sensitivity} · ${a.status}`),
    el('time', '', when(a.created)),
  );
  const detail = el('p', 'm-prose', a.detail);
  card.append(el('h2', '', a.title), meta, detail);

  if (a.kind === 'gate_edit' && a.payload) {
    try {
      const parsed = JSON.parse(a.payload);
      if (parsed.patch) {
        const details = el('details', 'approval-diff');
        details.append(el('summary', 'm-caption', 'View diff'));
        const pre = el('pre');
        pre.append(el('code', '', parsed.patch));
        details.append(pre);
        card.append(details);
      }
    } catch {}
  }

  if (a.result) {
    card.append(el('p', 'm-hint', a.result));
  }

  if (a.status === 'pending') {
    const actions = el('div', 'approval-actions');
    const status = el('span', 'm-hint');
    status.hidden = true;
    const decide = async (decision) => {
      for (const b of actions.querySelectorAll('button')) b.disabled = true;
      try {
        await api('POST', `/approvals/${encodeURIComponent(a.id)}`, { decision });
        await onDecided();
      } catch (err) {
        if (err.kind === 'unreachable') {
          await enqueue('POST', `/approvals/${encodeURIComponent(a.id)}`, { decision });
          status.hidden = false;
          status.textContent = `Saved ${decision} offline — will send when connected.`;
          return;
        }
        for (const b of actions.querySelectorAll('button')) b.disabled = false;
        status.hidden = false;
        status.textContent = err.message;
      }
    };
    const approveBtn = el('button', `m-btn ${first ? 'm-btn--pay' : 'm-btn--primary'}`, 'Approve');
    approveBtn.type = 'button';
    approveBtn.addEventListener('click', () => decide('approve'));
    const denyBtn = el('button', 'm-btn', 'Deny');
    denyBtn.type = 'button';
    denyBtn.addEventListener('click', () => decide('deny'));
    actions.append(approveBtn, denyBtn, status);
    card.append(actions);
  }
  return card;
}

export async function loadApprovals() {
  try {
    renderApprovals(await api('GET', '/approvals'));
  } catch (err) {
    showError($('approvals-list'), err);
  }
}

screen('approvals', { load: loadApprovals });
