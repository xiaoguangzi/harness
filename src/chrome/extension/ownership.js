// Per-session tab ownership. A model can only address tabs claimed for its
// session or tabs in the private group that session opened itself.
globalThis.__harnessOwnership = (() => {
  const KEY = "harness.sessions";
  let queue = Promise.resolve();

  function serial(run) {
    const current = queue.then(run, run);
    queue = current.then(() => {}, () => {});
    return current;
  }

  function validSession(session) {
    return typeof session === "string" && /^[A-Za-z0-9._-]{1,128}$/.test(session);
  }

  async function all() {
    const value = await chrome.storage.session.get(KEY);
    return value[KEY] && typeof value[KEY] === "object" ? value[KEY] : {};
  }

  async function save(records) {
    await chrome.storage.session.set({ [KEY]: records });
  }

  function requireSession(records, session) {
    if (!validSession(session) || !records[session]) {
      throw new Error("This browser session is not registered. Run /chrome in this conversation, then try again.");
    }
    const record = records[session];
    if (record.paused) {
      throw new Error("Browser access for this session is paused. Resume it from the harness extension popup.");
    }
    return record;
  }

  async function state() {
    return serial(async () => {
      const records = await all();
      const sessions = [];
      for (const [session, record] of Object.entries(records)) {
        const tabs = [];
        const ids = new Set([...(record.claimed || []), ...(record.groupId ? (await chrome.tabs.query({ groupId: record.groupId })).map((tab) => tab.id) : [])]);
        for (const id of ids) {
          const tab = await chrome.tabs.get(id).catch(() => null);
          if (tab && !tab.incognito && /^https?:\/\//i.test(tab.url || "")) {
            const owned = Boolean(record.groupId && tab.groupId === record.groupId);
            tabs.push({ id: tab.id, title: tab.title || "(no title)", url: tab.url, active: Boolean(tab.active), owned, closable: owned && tab.id !== record.anchorTabId });
          }
        }
        sessions.push({ session, paused: Boolean(record.paused), tabs });
      }
      return { sessions, connected: false };
    });
  }

  async function register(session) {
    if (!validSession(session)) throw new Error("Invalid harness session id.");
    return serial(async () => {
      const records = await all();
      const record = records[session] || { paused: false, groupId: null, claimed: [] };
      records[session] = record;
      await save(records);
      return true;
    });
  }

  async function ensureGroup(records, session, record) {
    if (record.groupId) {
      const group = await chrome.tabGroups.get(record.groupId).catch(() => null);
      if (group) return group.id;
      record.groupId = null;
      record.anchorTabId = null;
    }
    const window = await chrome.windows.getLastFocused().catch(() => null);
    let tab;
    if (window && window.type === "normal" && !window.incognito) {
      tab = await chrome.tabs.create({ windowId: window.id, url: "about:blank", active: false });
    } else {
      const created = await chrome.windows.create({ url: "about:blank", focused: false });
      tab = created.tabs[0];
    }
    try {
      const groupId = await chrome.tabs.group({ tabIds: tab.id });
      await chrome.tabGroups.update(groupId, { title: `harness · ${session.slice(-6)}`, color: "orange" });
      record.groupId = groupId;
      record.anchorTabId = tab.id;
      await save(records);
      return groupId;
    } catch (error) {
      await chrome.tabs.remove(tab.id).catch(() => {});
      throw error;
    }
  }

  async function newTab(session) {
    return serial(async () => {
      const records = await all();
      const record = requireSession(records, session);
      const groupId = await ensureGroup(records, session, record);
      const anchor = record.anchorTabId && await chrome.tabs.get(record.anchorTabId).catch(() => null);
      if (anchor && anchor.groupId === groupId && anchor.url === "about:blank") return anchor;
      let tab;
      try {
        const group = await chrome.tabGroups.get(groupId);
        tab = await chrome.tabs.create({ windowId: group.windowId, url: "about:blank", active: false });
        await chrome.tabs.group({ tabIds: tab.id, groupId });
        if (record.anchorTabId === undefined || !(await chrome.tabs.get(record.anchorTabId).catch(() => null))) record.anchorTabId = tab.id;
        await save(records);
        return tab;
      } catch (error) {
        if (tab) await chrome.tabs.remove(tab.id).catch(() => {});
        throw error;
      }
    });
  }

  async function ownTab(session, id) {
    if (!Number.isInteger(id)) throw new Error("`tab` must be an integer id from this session's chrome_tabs.");
    return serial(async () => {
      const records = await all();
      const record = requireSession(records, session);
      const tab = await chrome.tabs.get(id).catch(() => null);
      if (!tab) throw new Error(`There is no tab ${id} (any more); call chrome_tabs for this session's tabs.`);
      if (tab.incognito || !/^https?:\/\//i.test(tab.url || "")) {
        throw new Error("Browser access is limited to ordinary http(s) pages; this tab cannot be controlled.");
      }
      const claimed = (record.claimed || []).includes(id);
      let grouped = false;
      if (record.groupId && tab.groupId === record.groupId) {
        const group = await chrome.tabGroups.get(record.groupId).catch(() => null);
        grouped = Boolean(group);
      }
      if (!claimed && !grouped) {
        throw new Error(`Tab ${id} does not belong to this conversation. Use the extension popup to share the current tab with this session.`);
      }
      return tab;
    });
  }

  async function tabs(session) {
    return serial(async () => {
      const records = await all();
      const record = requireSession(records, session);
      const ids = new Set(record.claimed || []);
      if (record.groupId) for (const tab of await chrome.tabs.query({ groupId: record.groupId })) ids.add(tab.id);
      const result = [];
      for (const id of ids) {
        const tab = await chrome.tabs.get(id).catch(() => null);
        if (tab && !tab.incognito && /^https?:\/\//i.test(tab.url || "")) result.push(tab);
      }
      return result;
    });
  }

  async function closeTab(session, id) {
    return serial(async () => {
      const records = await all();
      const record = requireSession(records, session);
      const tab = await chrome.tabs.get(id).catch(() => null);
      if (!record.groupId || !tab || tab.groupId !== record.groupId || id === record.anchorTabId) {
        throw new Error("Only a secondary tab opened by this conversation may be closed; shared tabs and its retained group tab stay open.");
      }
      const anchor = record.anchorTabId === id;
      await chrome.tabs.remove(id);
      if (anchor) record.anchorTabId = null;
      await save(records);
      return true;
    });
  }

  async function shareActive(session) {
    return serial(async () => {
      const records = await all();
      const record = requireSession(records, session);
      const [tab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
      if (!tab || tab.incognito || !/^https?:\/\//i.test(tab.url || "")) {
        throw new Error("Activate an ordinary http(s) page in a regular Chrome window, then share it.");
      }
      for (const [otherSession, other] of Object.entries(records)) {
        if (otherSession === session) continue;
        if ((other.claimed || []).includes(tab.id) || (other.groupId && other.groupId === tab.groupId)) {
          throw new Error("This tab is already controlled by another harness conversation. Release it there before sharing it here.");
        }
      }
      if (record.groupId && tab.groupId === record.groupId) {
        throw new Error("This tab already belongs to this session.");
      }
      record.claimed = [...new Set([...(record.claimed || []), tab.id])];
      await save(records);
      return { id: tab.id, title: tab.title || "(no title)", url: tab.url };
    });
  }

  async function release(session, id) {
    return serial(async () => {
      const records = await all();
      if (!validSession(session) || !records[session]) throw new Error("This browser session is no longer registered.");
      const record = records[session];
      if (!(record.claimed || []).includes(id)) throw new Error("Only a page explicitly shared with this session can be released here.");
      record.claimed = record.claimed.filter((tab) => tab !== id);
      await save(records);
      return true;
    });
  }

  async function pause(session, paused) {
    return serial(async () => {
      const records = await all();
      if (!validSession(session) || !records[session]) throw new Error("This browser session is no longer registered.");
      const record = records[session];
      const ids = [...(record.claimed || [])];
      if (record.groupId) for (const tab of await chrome.tabs.query({ groupId: record.groupId })) ids.push(tab.id);
      record.paused = Boolean(paused);
      await save(records);
      return ids;
    });
  }

  async function sessionForTab(id) {
    return serial(async () => {
      const records = await all();
      const sessions = [];
      const tab = await chrome.tabs.get(id).catch(() => null);
      if (!tab) return null;
      for (const [session, record] of Object.entries(records)) {
        if ((record.claimed || []).includes(id) || (record.groupId && tab.groupId === record.groupId)) sessions.push(session);
      }
      return sessions.length === 1 ? sessions[0] : null;
    });
  }

  async function removeTab(id) {
    return serial(async () => {
      const records = await all();
      let changed = false;
      for (const record of Object.values(records)) {
        const claimed = record.claimed || [];
        if (claimed.includes(id)) {
          record.claimed = claimed.filter((tab) => tab !== id);
          changed = true;
        }
      }
      if (changed) await save(records);
    });
  }

  return { validSession, state, register, newTab, ownTab, tabs, closeTab, shareActive, release, pause, sessionForTab, removeTab };
})();
