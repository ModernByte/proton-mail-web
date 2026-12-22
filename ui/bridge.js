(() => {
  'use strict';

  // Proton treats any window.isTauri === true as its own native desktop app
  // and creates the auth session fork with the native ChildClientID, which
  // later fails with "Invalid selector" (ProtonMail/WebClients#532).
  // The wrapper strips Tauri's init scripts and injects this file directly,
  // so the web client keeps its normal web-mail identity.
  const host = window.location.hostname.toLowerCase();
  const isProtonHost =
    host === 'proton.me' ||
    host.endsWith('.proton.me') ||
    host === 'protonmail.com' ||
    host.endsWith('.protonmail.com');

  if (isProtonHost) {
    try {
      Object.defineProperty(window, 'isTauri', {
        configurable: true,
        enumerable: true,
        writable: true,
        value: false,
      });
    } catch (_error) {
      try {
        window.isTauri = false;
      } catch (_ignored) {
        // A non-configurable Tauri marker cannot be overridden from here.
      }
    }
  }

  if (window.__protonMailWebBridgeInstalled) {
    return;
  }
  window.__protonMailWebBridgeInstalled = true;

  const MAIL_ORIGIN = 'mail.proton.me';
  const HANDLER_NAME = 'protonMail';
  const AUTH_HEADER_NAMES = ['authorization', 'x-pm-uid', 'x-pm-appversion', 'x-pm-locale'];
  const SNAPSHOT_INTERVAL_MS = 20000;
  const PENDING_TTL_MS = 600000;

  const nativeFetch = window.fetch ? window.fetch.bind(window) : null;
  const authHeaders = Object.create(null);
  let authRefreshTimer = 0;
  let refreshInFlight = false;
  let lastMessages = [];
  let lastSnapshot = null;
  let viewMode = null;
  let viewModeFetchedAt = 0;
  let viewModeInFlight = null;

  let notificationSeq = 0;
  const notificationsById = new Map();
  const notificationsByTag = new Map();

  let pendingComposeUntil = 0;
  let pendingOpen = null;
  let openInFlight = false;

  function isMailOrigin() {
    try {
      return window.location.hostname === MAIL_ORIGIN;
    } catch (_error) {
      return false;
    }
  }

  function requestUrl(input) {
    if (typeof input === 'string') {
      return input;
    }
    if (!input) {
      return '';
    }
    if (typeof input.url === 'string') {
      return input.url;
    }
    if (typeof input.href === 'string') {
      return input.href;
    }
    try {
      return String(input);
    } catch (_error) {
      return '';
    }
  }

  function isApiUrl(rawUrl) {
    try {
      const value = String(rawUrl || '');
      if (!value) {
        return false;
      }
      const parsed = new URL(value, window.location.href);
      return parsed.origin === window.location.origin && parsed.pathname.indexOf('/api/') === 0;
    } catch (_error) {
      return false;
    }
  }

  function post(kind, payload) {
    try {
      const handler =
        window.webkit &&
        window.webkit.messageHandlers &&
        window.webkit.messageHandlers[HANDLER_NAME];
      if (!handler || typeof handler.postMessage !== 'function') {
        return false;
      }
      handler.postMessage(JSON.stringify(Object.assign({}, payload || {}, { type: kind })));
      return true;
    } catch (_error) {
      return false;
    }
  }

  function trimText(value, limit) {
    const text = String(value == null ? '' : value).replace(/\s+/g, ' ').trim();
    return text.length > limit ? text.slice(0, limit - 1) + '…' : text;
  }

  function hasAuth() {
    return Boolean(authHeaders.authorization && authHeaders['x-pm-uid']);
  }

  function clearAuth() {
    AUTH_HEADER_NAMES.forEach((name) => {
      delete authHeaders[name];
    });
  }

  function scheduleAuthRefresh() {
    if (authRefreshTimer) {
      return;
    }
    authRefreshTimer = window.setTimeout(() => {
      authRefreshTimer = 0;
      if (hasAuth()) {
        refreshInbox(true);
      }
    }, 400);
  }

  function captureAuthHeaders(headers) {
    if (!headers) {
      return;
    }
    try {
      let changed = false;
      if (typeof Headers !== 'undefined' && headers instanceof Headers) {
        headers.forEach((value, name) => {
          const lower = String(name).toLowerCase();
          if (AUTH_HEADER_NAMES.indexOf(lower) !== -1 && value && authHeaders[lower] !== String(value)) {
            authHeaders[lower] = String(value);
            changed = true;
          }
        });
      } else if (Array.isArray(headers)) {
        headers.forEach((entry) => {
          if (!entry || entry.length < 2) {
            return;
          }
          const lower = String(entry[0]).toLowerCase();
          if (AUTH_HEADER_NAMES.indexOf(lower) !== -1 && entry[1] && authHeaders[lower] !== String(entry[1])) {
            authHeaders[lower] = String(entry[1]);
            changed = true;
          }
        });
      } else if (typeof headers === 'object') {
        Object.keys(headers).forEach((name) => {
          const lower = String(name).toLowerCase();
          const value = headers[name];
          if (AUTH_HEADER_NAMES.indexOf(lower) !== -1 && value && authHeaders[lower] !== String(value)) {
            authHeaders[lower] = String(value);
            changed = true;
          }
        });
      }
      if (changed) {
        scheduleAuthRefresh();
      }
    } catch (_error) {
      // Ignore malformed header bags from the page.
    }
  }

  // Capture Proton API credentials from its own requests. They are kept only in
  // this page context and used for inbox snapshots and the "mark as read" action.
  if (nativeFetch) {
    window.fetch = function (input, init) {
      try {
        const url = requestUrl(input);
        if (isApiUrl(url)) {
          if (init && init.headers) {
            captureAuthHeaders(init.headers);
          }
          if (input && typeof input !== 'string' && input.headers) {
            captureAuthHeaders(input.headers);
          }
        }
      } catch (_error) {
        // Never let credential capture break Proton's own fetch.
      }
      return nativeFetch(input, init);
    };
  }

  try {
    const XHR = window.XMLHttpRequest;
    if (XHR && XHR.prototype) {
      const nativeOpen = XHR.prototype.open;
      const nativeSetRequestHeader = XHR.prototype.setRequestHeader;
      XHR.prototype.open = function (method, url) {
        try {
          this.__pmwUrl = String(url || '');
        } catch (_error) {
          // ignore
        }
        return nativeOpen.apply(this, arguments);
      };
      XHR.prototype.setRequestHeader = function (name, value) {
        try {
          if (isApiUrl(this.__pmwUrl)) {
            const lower = String(name).toLowerCase();
            if (AUTH_HEADER_NAMES.indexOf(lower) !== -1 && value) {
              const text = String(value);
              if (authHeaders[lower] !== text) {
                authHeaders[lower] = text;
                scheduleAuthRefresh();
              }
            }
          }
        } catch (_error) {
          // ignore
        }
        return nativeSetRequestHeader.apply(this, arguments);
      };
    }
  } catch (_error) {
    // XMLHttpRequest may be non-writable in exotic contexts.
  }

  function parseApiError(status, data, message) {
    if (status === 401 || status === 403 || (data && (data.Code === 401 || data.Code === 40100))) {
      return new Error('AUTH');
    }
    if (message) {
      return new Error(message);
    }
    return new Error('HTTP ' + status);
  }

  async function protonApi(path, options) {
    if (!nativeFetch || !hasAuth()) {
      throw new Error('AUTH');
    }
    const opts = Object.assign({ credentials: 'include' }, options || {});
    const headers = Object.assign(
      {
        Accept: 'application/json',
        'Content-Type': 'application/json',
      },
      authHeaders,
      (options && options.headers) || {}
    );
    opts.headers = headers;
    const response = await nativeFetch('/api' + path, opts);
    let data = null;
    try {
      data = await response.json();
    } catch (_error) {
      data = null;
    }
    if (!response.ok) {
      throw parseApiError(response.status, data);
    }
    if (data && typeof data.Code === 'number' && data.Code !== 1000) {
      throw parseApiError(response.status, data, 'API ' + data.Code + (data.Error ? ': ' + data.Error : ''));
    }
    return data || {};
  }

  async function loadMailSettings() {
    if (viewMode !== null && Date.now() - viewModeFetchedAt < 300000) {
      return viewMode;
    }
    if (viewModeInFlight) {
      return viewModeInFlight;
    }
    viewModeInFlight = (async () => {
      try {
        const data = await protonApi('/mail/v4/settings');
        const settings = (data && data.MailSettings) || data || {};
        if (typeof settings.ViewMode === 'number') {
          viewMode = settings.ViewMode;
          viewModeFetchedAt = Date.now();
        }
      } catch (_error) {
        // Settings are optional; conversation mode is the safe fallback.
      } finally {
        viewModeInFlight = null;
      }
      return viewMode;
    })();
    return viewModeInFlight;
  }

  function mapMessage(message) {
    if (!message || !message.ID) {
      return null;
    }
    const sender = message.Sender && typeof message.Sender === 'object' ? message.Sender : {};
    const senderName = String(sender.Name || message.SenderName || sender.Address || message.SenderAddress || '').trim();
    const senderEmail = String(sender.Address || message.SenderAddress || '').trim();
    let time = Number(message.Time) || 0;
    if (time > 0 && time < 1000000000000) {
      time *= 1000;
    }
    return {
      id: String(message.ID),
      conversationId: String(message.ConversationID || message.ID),
      sender: senderName,
      senderEmail: senderEmail,
      subject: String(message.Subject || ''),
      unread: Number(message.Unread) === 1,
      time: time,
      category: message.CategoryID != null ? String(message.CategoryID) : '',
      hasAttachments: Number(message.NumAttachments) > 0,
    };
  }

  async function refreshInbox(force) {
    if (!isMailOrigin() || !hasAuth()) {
      return false;
    }
    if (refreshInFlight) {
      return false;
    }
    refreshInFlight = true;
    try {
      if (force) {
        viewMode = null;
      }
      await loadMailSettings();
      const list = await protonApi(
        '/mail/v4/messages?Page=0&PageSize=20&Limit=20&LabelID=0&Sort=Time&Desc=1'
      );
      let counts = null;
      try {
        counts = await protonApi('/mail/v4/messages/count');
      } catch (error) {
        if (String(error && error.message) === 'AUTH') {
          throw error;
        }
      }

      const rawMessages = Array.isArray(list.Messages) ? list.Messages : [];
      const messages = rawMessages.map(mapMessage).filter(Boolean);

      const countList = counts && Array.isArray(counts.Counts) ? counts.Counts : [];
      const countByLabel = Object.create(null);
      countList.forEach((entry) => {
        if (entry && entry.LabelID != null) {
          countByLabel[String(entry.LabelID)] = entry;
        }
      });
      const inboxCount = countByLabel['0'] || {};
      let unread = Number(inboxCount.Unread) || 0;
      let total = Math.max(Number(inboxCount.Total) || 0, Number(list.Total) || 0, messages.length);

      const categoryIds = ['20', '21', '22', '24', '25', '26'];
      let categoryUnread = 0;
      let categoryTotal = 0;
      categoryIds.forEach((labelId) => {
        if (countByLabel[labelId]) {
          categoryUnread += Number(countByLabel[labelId].Unread) || 0;
          categoryTotal += Number(countByLabel[labelId].Total) || 0;
        }
      });
      if (categoryUnread > unread) {
        unread = categoryUnread;
      }
      if (categoryTotal > total) {
        total = categoryTotal;
      }
      const listedUnread = messages.filter((item) => item.unread).length;
      if (unread === 0 && listedUnread > 0) {
        unread = listedUnread;
      }

      lastMessages = messages;
      lastSnapshot = {
        schemaVersion: 1,
        updatedAt: Date.now(),
        connected: true,
        unreadCount: unread,
        totalCount: total,
        messages: messages,
      };
      post('snapshot', lastSnapshot);
      return true;
    } catch (error) {
      if (String(error && error.message) === 'AUTH') {
        clearAuth();
        lastMessages = [];
        lastSnapshot = {
          schemaVersion: 1,
          updatedAt: Date.now(),
          connected: false,
          unreadCount: 0,
          totalCount: 0,
          messages: [],
          error: 'auth',
        };
        post('snapshot', lastSnapshot);
      }
      return false;
    } finally {
      refreshInFlight = false;
    }
  }

  async function markRead(target) {
    if (!isMailOrigin() || !hasAuth()) {
      post('log', { message: 'mark-read skipped: not signed in' });
      return false;
    }
    const rawTarget = String(target == null ? '' : target);
    const grouped = rawTarget === '' || rawTarget === '__grouped__' || rawTarget.indexOf('grouped-notification') === 0;
    let ids = [];
    if (!grouped) {
      ids = [rawTarget];
    } else {
      try {
        const list = await protonApi(
          '/mail/v4/messages?Page=0&PageSize=50&Limit=50&LabelID=0&Sort=Time&Desc=1&Unread=1'
        );
        ids = (Array.isArray(list.Messages) ? list.Messages : [])
          .map((message) => (message && message.ID ? String(message.ID) : ''))
          .filter(Boolean);
      } catch (_error) {
        ids = lastMessages.filter((item) => item.unread).map((item) => item.id);
      }
      if (!ids.length) {
        ids = lastMessages.filter((item) => item.unread).map((item) => item.id);
      }
    }
    if (!ids.length) {
      return true;
    }
    try {
      await protonApi('/mail/v4/messages/read', {
        method: 'PUT',
        body: JSON.stringify({ IDs: ids }),
      });
      const idSet = new Set(ids);
      let changed = 0;
      lastMessages.forEach((item) => {
        if (idSet.has(item.id) && item.unread) {
          item.unread = false;
          changed += 1;
        }
      });
      if (lastSnapshot && changed > 0) {
        lastSnapshot.unreadCount = Math.max(0, (Number(lastSnapshot.unreadCount) || 0) - changed);
        lastSnapshot.updatedAt = Date.now();
        post('snapshot', lastSnapshot);
      }
      window.setTimeout(() => {
        refreshInbox(true);
      }, 1200);
      return true;
    } catch (error) {
      const message = String((error && error.message) || error);
      post('log', { message: 'mark-read failed: ' + message });
      if (message === 'AUTH') {
        clearAuth();
      }
      return false;
    }
  }

  function messagePath(messageId, conversationId) {
    const id = String(messageId || '');
    const conversation = String(conversationId || id);
    let prefix = '/u/0';
    const match = window.location.pathname.match(/^\/u\/\d+/);
    if (match) {
      prefix = match[0];
    }
    const elementId = viewMode === 1 ? id : conversation;
    const parts = [encodeURIComponent(elementId)];
    if (elementId !== id) {
      parts.push(encodeURIComponent(id));
    }
    return prefix + '/inbox/' + parts.join('/');
  }

  function clearSessionValue(key) {
    try {
      window.sessionStorage.removeItem(key);
    } catch (_error) {
      // ignore
    }
  }

  function saveSessionJson(key, value) {
    try {
      window.sessionStorage.setItem(key, JSON.stringify(value));
    } catch (_error) {
      // ignore
    }
  }

  function readSessionJson(key) {
    try {
      const raw = window.sessionStorage.getItem(key);
      return raw ? JSON.parse(raw) : null;
    } catch (_error) {
      return null;
    }
  }

  function queueCompose() {
    pendingComposeUntil = Date.now() + PENDING_TTL_MS;
    try {
      window.sessionStorage.setItem('pmw-pending-compose', String(pendingComposeUntil));
    } catch (_error) {
      // ignore
    }
    tryCompose();
  }

  function tryCompose() {
    if (!pendingComposeUntil) {
      return false;
    }
    if (Date.now() > pendingComposeUntil) {
      pendingComposeUntil = 0;
      clearSessionValue('pmw-pending-compose');
      return false;
    }
    const button = document.querySelector('[data-testid="sidebar:compose"]');
    if (button) {
      pendingComposeUntil = 0;
      clearSessionValue('pmw-pending-compose');
      try {
        button.click();
        return true;
      } catch (_error) {
        // Keep the pending flag and retry.
        pendingComposeUntil = Date.now() + 5000;
      }
    }
    return false;
  }

  function queueOpenMessage(messageId, conversationId) {
    const id = String(messageId || '');
    if (!id) {
      return;
    }
    pendingOpen = {
      id: id,
      conversationId: String(conversationId || id),
      until: Date.now() + PENDING_TTL_MS,
    };
    saveSessionJson('pmw-pending-open', pendingOpen);
    tryPendingOpen();
  }

  async function tryPendingOpen() {
    if (!pendingOpen || openInFlight) {
      return;
    }
    if (Date.now() > pendingOpen.until) {
      pendingOpen = null;
      clearSessionValue('pmw-pending-open');
      return;
    }
    if (!isMailOrigin() || !hasAuth()) {
      return;
    }
    if (!document.querySelector('[data-testid="sidebar:compose"]')) {
      return;
    }
    openInFlight = true;
    try {
      if (viewMode === null) {
        await loadMailSettings();
      }
      if (!pendingOpen) {
        return;
      }
      const target = pendingOpen;
      pendingOpen = null;
      clearSessionValue('pmw-pending-open');
      const path = messagePath(target.id, target.conversationId);
      if (window.location.pathname === path) {
        window.dispatchEvent(new PopStateEvent('popstate'));
        return;
      }
      window.history.pushState({}, '', path);
      window.dispatchEvent(new PopStateEvent('popstate'));
    } catch (_error) {
      // Leave pendingOpen untouched if navigation could not be prepared.
    } finally {
      openInFlight = false;
    }
  }

  function tickPendingActions() {
    tryCompose();
    tryPendingOpen();
  }

  // ── Web Notification shim ────────────────────────────────────────────────
  // Proton calls new Notification(title, { tag, body, icon, onClick }) and then
  // installs onclick/onclose handlers. We forward each notification to the Rust
  // side over WebKit's script message handler, where it becomes a system toast
  // with "Открыть в приложении" and "Прочитано" actions.
  class ProtonWebNotification {
    constructor(title, options) {
      const opts = options && typeof options === 'object' ? options : {};
      this.title = String(title == null ? '' : title);
      this.body = String(opts.body == null ? '' : opts.body);
      this.tag = opts.tag == null ? '' : String(opts.tag);
      this.icon = opts.icon == null ? '' : String(opts.icon);
      this.data = opts.data === undefined ? null : opts.data;
      this.silent = Boolean(opts.silent);
      this.onclick = null;
      this.onclose = null;
      this.onshow = null;
      this.onerror = null;
      this.__listeners = { click: [], close: [], show: [], error: [] };
      this.__closed = false;
      this.__clientId = 'n' + (++notificationSeq);

      if (this.tag) {
        const previous = notificationsByTag.get(this.tag);
        if (previous && previous !== this && !previous.__closed) {
          try {
            previous.close();
          } catch (_error) {
            // ignore
          }
        }
        notificationsByTag.set(this.tag, this);
      }
      notificationsById.set(this.__clientId, this);

      post('notify', {
        clientId: this.__clientId,
        title: trimText(this.title, 300) || 'Proton Mail',
        body: trimText(this.body, 1200),
        tag: this.tag,
        silent: this.silent,
      });

      window.setTimeout(() => {
        if (!this.__closed) {
          this.__emit('show', { type: 'show', target: this });
        }
      }, 0);

      window.setTimeout(() => {
        if (hasAuth()) {
          refreshInbox(true);
        }
      }, 1500);
    }

    close() {
      if (this.__closed) {
        return;
      }
      this.__closed = true;
      notificationsById.delete(this.__clientId);
      if (this.tag && notificationsByTag.get(this.tag) === this) {
        notificationsByTag.delete(this.tag);
      }
      post('notification-close', { clientId: this.__clientId });
      this.__emit('close', { type: 'close', target: this });
    }

    __remoteClose() {
      if (this.__closed) {
        return;
      }
      this.__closed = true;
      notificationsById.delete(this.__clientId);
      if (this.tag && notificationsByTag.get(this.tag) === this) {
        notificationsByTag.delete(this.tag);
      }
      this.__emit('close', { type: 'close', target: this });
    }

    __emit(type, event) {
      const handler = this['on' + type];
      if (typeof handler === 'function') {
        try {
          handler.call(this, event);
        } catch (error) {
          window.setTimeout(() => {
            throw error;
          }, 0);
        }
      }
      const listeners = this.__listeners[type] || [];
      listeners.slice().forEach((listener) => {
        try {
          listener.call(this, event);
        } catch (error) {
          window.setTimeout(() => {
            throw error;
          }, 0);
        }
      });
    }

    addEventListener(type, listener) {
      if (typeof listener !== 'function') {
        return;
      }
      const list = this.__listeners[type] || (this.__listeners[type] = []);
      if (list.indexOf(listener) === -1) {
        list.push(listener);
      }
    }

    removeEventListener(type, listener) {
      const list = this.__listeners[type];
      if (!list) {
        return;
      }
      const index = list.indexOf(listener);
      if (index !== -1) {
        list.splice(index, 1);
      }
    }

    dispatchEvent(event) {
      if (!event || !event.type) {
        return true;
      }
      this.__emit(event.type, event);
      return true;
    }

    static get permission() {
      return 'granted';
    }

    static requestPermission(callback) {
      if (typeof callback === 'function') {
        window.setTimeout(() => callback('granted'), 0);
      }
      return Promise.resolve('granted');
    }
  }

  try {
    Object.defineProperty(window, 'Notification', {
      value: ProtonWebNotification,
      configurable: true,
      writable: true,
    });
  } catch (_error) {
    try {
      window.Notification = ProtonWebNotification;
    } catch (_ignored) {
      // ignore
    }
  }

  function handleNotificationAction(clientId, action, tag) {
    const notification = notificationsById.get(clientId);
    const target = notification ? notification.tag : String(tag || '');
    if (action === 'mark-read') {
      if (notification) {
        notification.close();
      }
      if (target) {
        markRead(target);
      }
      return;
    }
    if (action === 'open' || action === 'default') {
      if (notification) {
        notification.__emit('click', { type: 'click', target: notification });
        return;
      }
      // Страница перезагрузилась, а уведомление осталось в истории Noctalia.
      if (target && target.indexOf('grouped-notification') !== 0) {
        const found = lastMessages.find((item) => item.id === target);
        queueOpenMessage(
          found ? found.id : target,
          found ? found.conversationId : target
        );
      }
    }
  }

  function handleNotificationClosed(clientId) {
    const notification = notificationsById.get(clientId);
    if (notification) {
      notification.__remoteClose();
    }
  }

  function handleCliMessage(message) {
    const action = String(message.action || '');
    if (action === 'compose') {
      queueCompose();
    } else if (action === 'mark-read') {
      markRead(String(message.id || ''));
    } else if (action === 'open-message') {
      queueOpenMessage(String(message.id || ''), String(message.conversationId || ''));
    } else if (action === 'refresh-inbox') {
      refreshInbox(true);
    }
  }

  function receive(raw) {
    let message;
    try {
      message = typeof raw === 'string' ? JSON.parse(raw) : raw;
    } catch (_error) {
      return;
    }
    if (!message || typeof message !== 'object') {
      return;
    }
    if (message.type === 'notification-action') {
      handleNotificationAction(
        String(message.clientId || ''),
        String(message.action || ''),
        String(message.tag || '')
      );
    } else if (message.type === 'notification-closed') {
      handleNotificationClosed(String(message.clientId || ''));
    } else if (message.type === 'cli') {
      handleCliMessage(message);
    }
  }

  window.__protonMailWebBridge = {
    receive: receive,
    refreshInbox: () => refreshInbox(true),
    markRead: markRead,
  };

  function announceReady() {
    post('ready', {});
  }

  if (isMailOrigin()) {
    window.setInterval(() => {
      if (hasAuth()) {
        refreshInbox(false);
      }
    }, SNAPSHOT_INTERVAL_MS);

    window.setInterval(tickPendingActions, 1000);

    document.addEventListener('visibilitychange', () => {
      if (!document.hidden && hasAuth()) {
        refreshInbox(false);
      }
    });
    window.addEventListener('focus', () => {
      if (hasAuth()) {
        refreshInbox(false);
      }
    });
  }

  const storedCompose = (() => {
    try {
      return Number(window.sessionStorage.getItem('pmw-pending-compose') || 0);
    } catch (_error) {
      return 0;
    }
  })();
  if (storedCompose > Date.now()) {
    pendingComposeUntil = storedCompose;
  }
  const storedOpen = readSessionJson('pmw-pending-open');
  if (storedOpen && storedOpen.id && Number(storedOpen.until) > Date.now()) {
    pendingOpen = storedOpen;
  }

  window.addEventListener('pagehide', () => {
    post('unloading', {});
  });

  announceReady();
  document.addEventListener('DOMContentLoaded', announceReady);
  window.addEventListener('load', announceReady);
  window.setTimeout(announceReady, 1000);
  window.setTimeout(announceReady, 3000);
})();
