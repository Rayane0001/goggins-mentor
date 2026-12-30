// Boot: every module wires its own screen; this starts the app once the local goggins is adopted.
import { $ } from './core.js';
import './appearance.js';
import { adoptLocal } from './connection.js';
import { showView } from './nav.js';
import { restoreThread } from './chat.js';
import './views.js';
import './palette.js';
import './schedules.js';
import './today.js';
import './mark.js';
import './show.js';
import './approvals.js';
import './capture.js';
import './call.js';
import './privacy.js';
import { syncNow } from './offline.js';
import { followChats } from './sync.js';
import { startNotificationPoller } from './call.js';
import './wake.js';
import './shortcuts.js';

const last = localStorage.getItem('goggins.view');
adoptLocal().then(() => {
  showView(last && $(`view-${last}`) ? last : 'today', { back: false });
  restoreThread().then(followChats);
  syncNow();
  startNotificationPoller();
});
