// Settings, Appearance: theme and reading size, kept on this device and applied on <html>, after learn-app's.
import { $, selectField } from './core.js';

const root = document.documentElement;
const CHOICES = [
  { key: 'goggins.theme', id: 'theme', label: 'Theme', fallback: 'system',
    options: [['system', 'Same as this device'], ['light', 'Light'], ['dark', 'Dark']],
    apply: (v) => (v === 'system' ? delete root.dataset.theme : (root.dataset.theme = v)) },
  { key: 'goggins.textSize', id: 'text-size', label: 'Text size', fallback: '1',
    options: [['0.9', 'Small'], ['1', 'Normal'], ['1.15', 'Large'], ['1.3', 'Larger'], ['1.5', 'Largest']],
    apply: (v) => root.style.setProperty('--prose-scale', v) },
  { key: 'goggins.leading', id: 'leading', label: 'Line spacing', fallback: '1.55',
    options: [['1.4', 'Compact'], ['1.55', 'Normal'], ['1.8', 'Relaxed']],
    apply: (v) => root.style.setProperty('--leading-read', v) },
];

for (const { key, id, label, fallback, options, apply } of CHOICES) {
  const stored = localStorage.getItem(key);
  const value = options.some(([v]) => v === stored) ? stored : fallback;
  apply(value);
  $('appearance').append(selectField(id, label, value, options, (v) => {
    localStorage.setItem(key, v);
    apply(v);
  }));
}
