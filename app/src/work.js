// What the agent did for a reply: its steps as they happen, then one line that unfolds them.
import { api, el, icon, renderText } from './core.js';

// Steps kept in view while it works; the earlier ones are one press away.
const RECENT = 6;

/** 48 s, 3 min, 1 h 12 min. */
export function lasted(secs) {
  if (secs < 60) return `${secs} s`;
  const min = Math.round(secs / 60);
  return min < 60 ? `${min} min` : `${Math.floor(min / 60)} h ${min % 60} min`;
}

const block = (cls, text) => {
  const pre = el('pre', cls);
  pre.append(el('code', '', text));
  return pre;
};

/** An edit, its removed and added lines told apart by sign and by colour. */
function diff(text) {
  const [path, ...lines] = text.split('\n');
  const pre = block('step-diff', '');
  for (const line of lines) pre.firstChild.append(el('span', line.startsWith('+') ? 'is-added' : 'is-removed', line));
  return [el('p', 'm-hint', path), pre];
}

function details(step) {
  const nodes = /^(?!command).*\n[-+] /.test(step.input ?? '') && /edit|replace/i.test(step.tool) ? diff(step.input) : step.input ? [block('step-in', step.input)] : [];
  if (step.output) nodes.push(block('step-out', step.output));
  return nodes.length ? nodes : [el('p', 'm-hint', step.state === 'running' ? 'Nothing back yet.' : 'It gave nothing back.')];
}

/** The steps of one request. `idOf` gives its job id, known only once the daemon has taken it. */
export function workView(idOf) {
  const node = el('details', 'work');
  const label = el('span', 'work-label');
  const head = el('summary', 'work-head');
  head.append(label, icon('next'));
  const earlier = el('button', 'm-btn m-btn--quiet m-btn--small work-earlier');
  earlier.type = 'button';
  const list = el('div', 'steps');
  node.append(head, earlier, list);
  node.hidden = true;
  let rows = [];
  let all = false;
  let fetched = null;
  let running = false;

  const full = () => (fetched ??= api('GET', `/jobs/${encodeURIComponent(idOf())}/steps`).catch((err) => { fetched = null; throw err; }));

  async function show(row, at) {
    try {
      const step = (await full())[at];
      if (row.node.open && step) row.body.replaceChildren(...details(step));
    } catch (err) {
      row.body.replaceChildren(el('p', 'm-error', err.message));
    }
  }

  function add(step, at) {
    if (!step.tool) {
      const said = el('div', 'step-said m-prose');
      renderText(said, step.label);
      return { node: said };
    }
    const row = { node: el('details', 'step'), name: el('span', 'step-name'), body: el('div', 'step-body') };
    const summary = el('summary');
    summary.append(row.name, icon('next'));
    row.node.append(summary, row.body);
    row.node.addEventListener('toggle', () => { if (row.node.open) show(row, at); });
    return row;
  }

  function draw(steps) {
    steps.forEach((step, at) => {
      let row = rows[at];
      if (!row) {
        row = rows[at] = add(step, at);
        list.append(row.node);
      }
      if (!step.tool || row.state === step.state) return;
      row.name.textContent = step.label;
      row.node.dataset.state = row.state = step.state;
      fetched = null;
      if (row.node.open) show(row, at);
    });
    const hide = running && !all ? Math.max(0, rows.length - RECENT) : 0;
    rows.forEach((row, at) => { row.node.hidden = at < hide && !row.node.open; });
    earlier.hidden = !hide;
    earlier.textContent = `Show ${hide} earlier`;
  }

  earlier.addEventListener('click', () => { all = true; draw([]); });

  node.addEventListener('toggle', async (event) => {
    if (event.target !== node || !node.open || running || rows.length) return;
    try {
      const steps = await full();
      draw(steps);
      if (!steps.length) list.replaceChildren(el('p', 'm-hint', 'Its steps were not kept.'));
    } catch (err) {
      list.replaceChildren(el('p', 'm-error', err.message));
      rows = [];
    }
  });

  return {
    node,
    /** The steps so far, unfolded while the reply is being worked on. */
    live(steps) {
      if (!steps.length) return;
      if (!running) {
        // Asked again, it starts from nothing.
        rows = [];
        all = false;
        list.replaceChildren();
        node.open = true;
      }
      running = true;
      node.hidden = false;
      label.textContent = 'Working';
      draw(steps);
    },
    /** The reply ended: fold the steps into `text`, unless the person is reading one. */
    settle(text) {
      const reading = rows.some((row) => row.node.open);
      if (running) {
        running = false;
        fetched = null;
        if (reading) draw([]);
        else {
          node.open = false;
          rows = [];
          list.replaceChildren();
          earlier.hidden = true;
        }
      }
      node.hidden = !text;
      label.textContent = text ?? '';
    },
  };
}
