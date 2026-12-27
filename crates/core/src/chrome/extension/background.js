// The service worker bridges authenticated harness sessions to explicitly
// shared pages and session-owned tabs. Each tool request carries a session id;
// ownership is checked before the page is inspected or controlled.
//
// DOM reading and filling run in the isolated world (page.js). Trusted input,
// screenshots, JavaScript and the console use chrome.debugger when needed.

const HOST = "com.harness_agent.chrome";
// What the harness expects of the extension; `harness chrome install` writes
// the files again when it changes.
const PROTOCOL = 2;
const GROUP = "harness";
const VERSION = chrome.runtime.getManifest().version;
const INSTANCE_KEY = "harness.instance";
const DETACH_IDLE_MS = 60_000;
// What a screenshot is scaled down to: larger ones the model's API would
// scale down itself, and the coordinates would no longer match.
const MAX_EDGE = 1568;
const MAX_PIXELS = 1_150_000;
const LOAD_TIMEOUT_MS = 30_000;
/// The console messages looked at, at most: the latest.
const MAX_CONSOLE = 500;

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

importScripts("ownership.js");
importScripts("driver.js");

// ---------------------------------------------------------------------------
// The native host

let port = null;
let instance = null;
let anonymousTab = null;

async function stableInstance() {
  if (instance) return instance;
  const saved = await chrome.storage.local.get(INSTANCE_KEY);
  const present = saved[INSTANCE_KEY];
  if (typeof present === "string" && /^[a-f0-9-]{36}$/i.test(present)) instance = present;
  else {
    instance = crypto.randomUUID();
    await chrome.storage.local.set({ [INSTANCE_KEY]: instance });
  }
  return instance;
}

function connect() {
  if (port) return;
  let opened;
  try {
    opened = chrome.runtime.connectNative(HOST);
  } catch (_) {
    return;
  }
  port = opened;
  const since = Date.now();
  opened.onMessage.addListener((message) => void answer(opened, message));
  opened.onDisconnect.addListener(() => {
    void chrome.runtime.lastError;
    if (port === opened) port = null;
    detachAll();
    // A host that ran for a while went away (the harness was reinstalled,
    // say): try again soon. One that never started waits for the alarm.
    if (Date.now() - since > 10_000) setTimeout(connect, 2000);
  });
  void stableInstance().then((id) => {
    if (port !== opened) return;
    const brand = (navigator.userAgentData?.brands || []).find((b) => !/not.?a.?brand|chromium/i.test(b.brand));
    opened.postMessage({
      type: "hello",
      protocol: PROTOCOL,
      browser: brand ? `${brand.brand} ${brand.version}` : "Chromium",
      instance: id,
      version: VERSION,
    });
  });
}

chrome.runtime.onStartup.addListener(connect);
chrome.runtime.onInstalled.addListener(connect);
chrome.action.onClicked.addListener(connect);
chrome.alarms.create("connect", { periodInMinutes: 1 });
chrome.alarms.onAlarm.addListener(connect);
connect();

async function answer(to, message) {
  if (!message || typeof message.id !== "number") return;
  let reply;
  try {
    if (!__harnessOwnership.validSession(message.session)) throw new Error("Missing or invalid conversation id.");
    await __harnessOwnership.register(message.session);
    const handler = HANDLERS[message.method];
    if (!handler) throw new Error(`The extension does not know \`${message.method}\`: run \`harness chrome install\` and reload it.`);
    const result = await handler(message.params || {}, message.session);
    if (to !== port) throw new Error("The harness extension connection changed; check whether the action took effect before retrying.");
    reply = { id: message.id, result };
  } catch (e) {
    reply = { id: message.id, error: String((e && e.message) || e) };
  }
  try {
    to.postMessage(reply);
  } catch (_) {
    // The host went away meanwhile.
  }
}

chrome.runtime.onMessage.addListener((message, sender, reply) => {
  if (sender.id !== chrome.runtime.id || typeof message?.type !== "string") return;
  const run = async () => {
    switch (message.type) {
      case "harness.uiState": {
        const state = await __harnessOwnership.state();
        return { ...state, connected: Boolean(port) };
      }
      case "harness.shareActive": {
        if (typeof message.session !== "string" || !(await __harnessOwnership.state()).sessions.some((entry) => entry.session === message.session)) {
          throw new Error("Start or connect this conversation in harness with /chrome first.");
        }
        const tab = await __harnessOwnership.shareActive(message.session);
        return { ...tab };
      }
      case "harness.release":
        await __harnessOwnership.release(message.session, message.tab);
        return true;
      case "harness.pause": {
        const ids = await __harnessOwnership.pause(message.session, true);
        for (const tabId of ids) await detach(tabId);
        return true;
      }
      case "harness.resume":
        await __harnessOwnership.pause(message.session, false);
        return true;
      case "harness.reconnect":
        port?.disconnect();
        connect();
        return true;
      default:
        throw new Error("Unknown harness extension request.");
    }
  };
  void run().then((result) => reply({ ok: true, result }), (error) => reply({ ok: false, error: String(error?.message || error) }));
  return true;
});

// ---------------------------------------------------------------------------
// Session-owned tabs and pages the user explicitly shared through the popup.
async function groupTabs(session) {
  return __harnessOwnership.tabs(session);
}

async function ownTab(session, id) {
  return __harnessOwnership.ownTab(session, id);
}

function tabLine(tab) {
  return `Tab ${tab.id}: ${tab.title || "(no title)"}\nURL: ${tab.url || tab.pendingUrl || ""}`;
}

/// Opens a blank tab in this session's private group without activating it.
async function newTab(session) {
  return __harnessOwnership.newTab(session);
}

function address(url) {
  const text = String(url).trim();
  if (text === "about:blank") return text;
  if (/^[a-z][a-z0-9+.-]*:\/\//i.test(text) || /^(javascript|data|file|chrome|about|view-source|blob):/i.test(text)) {
    if (!/^https?:\/\//i.test(text)) throw new Error(`Only http and https pages can be opened, not ${text.split(":")[0]}:.`);
    return text;
  }
  const local = /^(localhost|127\.0\.0\.1|\[::1\])([:/]|$)/i.test(text);
  return `${local ? "http" : "https"}://${text}`;
}

/// One watcher per tab so navigation events are observed before the command starts.
const loadWatchers = new Map();

function watchLoad(tabId, initialUrl, expectedNavigation) {
  let timer;
  let resolveComplete;
  let began = false;
  let complete = false;
  let finishedTab = null;
  const completed = new Promise((resolve) => {
    resolveComplete = resolve;
  });
  const watcher = {
    loading() {
      began = true;
      complete = false;
    },
    completed(tab) {
      const changed = tab.url && tab.url !== initialUrl;
      if (!began && !expectedNavigation && !changed) return;
      complete = true;
      finishedTab = tab;
      resolveComplete(tab);
    },
    async wait() {
      try {
        let tab = await chrome.tabs.get(tabId);
        if (tab.status === "loading") began = true;
        if (complete || (!expectedNavigation && tab.status !== "loading" && !began && tab.url === initialUrl)) return { tab: finishedTab || tab, done: !expectedNavigation || Boolean(tab.url && tab.url !== initialUrl) };
        const update = await Promise.race([completed, new Promise((resolve) => { timer = setTimeout(() => resolve(null), LOAD_TIMEOUT_MS); })]);
        if (update) tab = update;
        else tab = await chrome.tabs.get(tabId);
        return { tab, done: Boolean(update) };
      } finally {
        clearTimeout(timer);
        if (loadWatchers.get(tabId) === watcher) loadWatchers.delete(tabId);
      }
    },
  };
  loadWatchers.set(tabId, watcher);
  return watcher;
}

chrome.tabs.onUpdated.addListener((tabId, changeInfo, tab) => {
  const watcher = loadWatchers.get(tabId);
  if (changeInfo.status === "loading") watcher?.loading();
  if (changeInfo.status === "complete") watcher?.completed(tab);
});

// ---------------------------------------------------------------------------
// The page script

const pageScripts = new Set();
chrome.tabs.onUpdated.addListener((tabId, changeInfo) => {
    if (changeInfo.status === "loading") pageScripts.delete(tabId);

});

function pageError(e) {
  const message = String((e && e.message) || e);
  if (/cannot access|cannot be scripted|extensions gallery|chrome:\/\//i.test(message)) {
    return `The extension cannot reach into this page (${message}). Browser pages (chrome://…), the Web Store and blocked sites stay closed to it.`;
  }
  return message;
}

/// Calls `name` of page.js in the tab's top frame, putting the script there first if it is not.
async function inPage(tabId, name, ...args) {
  if (openDialogs.has(tabId)) throw new Error(`A page dialog is open in tab ${tabId}. Dismiss it in Chrome before continuing.`);
  const call = () => chrome.scripting.executeScript({
    target: { tabId },
    func: (method, params) => (globalThis.__harness ? globalThis.__harness.call(method, params) : { missing: true }),
    args: [name, args],
  });
  try {
    if (!pageScripts.has(tabId)) {
      const results = await chrome.scripting.executeScript({ target: { tabId }, files: ["page.js"] });
      if (results?.[0]?.result?.missing) throw new Error("The page gave no answer; it may still be loading.");
      pageScripts.add(tabId);
      return await inPage(tabId, name, ...args);
    }
    const results = await call();
    const reply = results && results[0] ? results[0].result : null;
    if (reply && reply.missing) {
      pageScripts.delete(tabId);
      return await inPage(tabId, name, ...args);
    }
    if (!reply) throw new Error("The page gave no answer; it may still be loading.");
    if (reply.error) throw new Error(reply.error);
    return reply.value;
  } catch (e) {
    throw new Error(pageError(e));
  }
}

// ---------------------------------------------------------------------------
// The debugger: attached when first needed, let go after a while unused

/// tabId -> {timer}
const sessions = new Map();
/// Tabs whose debugging the user cancelled from Chrome's bar.
const cancelled = new Set();
/// tabId -> what one screenshot pixel is in CSS pixels, as of the last screenshot.
const scales = new Map();
/// tabId -> what happened on the side (dialogs), for the next answer.
const notes = new Map();
/// tabId -> the console messages being collected.
const collectors = new Map();
const openDialogs = new Set();
const commandWaiters = new Map();

function withDialogGuard(tabId, promise) {
  if (openDialogs.has(tabId)) return Promise.reject(new Error(`A page dialog is open in tab ${tabId}. Dismiss it in Chrome before continuing.`));
  return new Promise((resolve, reject) => {
    const waiters = commandWaiters.get(tabId) || new Set();
    const refuse = () => reject(new Error(`A page dialog opened in tab ${tabId}; the browser action stopped without answering it. Dismiss it yourself in Chrome and retry only after checking the page.`));
    waiters.add(refuse);
    commandWaiters.set(tabId, waiters);
    Promise.resolve(promise).then(resolve, reject).finally(() => {
      waiters.delete(refuse);
      if (waiters.size === 0) commandWaiters.delete(tabId);
    });
  });
}

function stopForDialog(tabId, details) {
  openDialogs.add(tabId);
  const said = JSON.stringify(details?.message || "");
  const list = notes.get(tabId) || [];
  list.push(`The page opened ${details?.type === "alert" ? "an alert" : `a ${details?.type || "JavaScript"} dialog`} saying ${said}. Dismiss it yourself in Chrome before continuing; harness will not answer it.`);
  notes.set(tabId, list);
  for (const refuse of commandWaiters.get(tabId) || []) refuse();
  void detach(tabId);
}

async function attach(tabId) {
  let session = sessions.get(tabId);
  if (!session) {
    if (cancelled.delete(tabId)) {
      throw new Error(
        `The user cancelled debugging of tab ${tabId} from Chrome's bar, which stops these tools there. ` +
          `Ask before going on; the next call attaches again.`,
      );
    }
    try {
      await chrome.debugger.attach({ tabId }, "1.3");
    } catch (e) {
      // Ours from before the service worker restarted.
      if (!/already attached/i.test(String(e && e.message))) {
        throw new Error(`Cannot attach the debugger to tab ${tabId}: ${pageError(e)}`);
      }
    }
    session = { timer: null };
    sessions.set(tabId, session);
    // For the dialogs a page opens, which would otherwise block it.
    await chrome.debugger.sendCommand({ tabId }, "Page.enable").catch(() => {});
    // A tab its window does not show is throttled: input events wait seconds
    // for an answer and animation frames stop. As if focused, it is not, so
    // the tools can work in it without bringing it to the front.
    await chrome.debugger.sendCommand({ tabId }, "Emulation.setFocusEmulationEnabled", { enabled: true }).catch(() => {});
  }
  clearTimeout(session.timer);
  session.timer = setTimeout(() => void detach(tabId), DETACH_IDLE_MS);
}

async function detach(tabId) {
  const session = sessions.get(tabId);
  if (!session) return;
  clearTimeout(session.timer);
  sessions.delete(tabId);
  await chrome.debugger.detach({ tabId }).catch(() => {});
}

function detachAll() {
  for (const tabId of [...sessions.keys()]) void detach(tabId);
}

async function cdp(tabId, method, params = {}) {
  if (openDialogs.has(tabId)) throw new Error(`A page dialog is open in tab ${tabId}. Dismiss it in Chrome before continuing.`);
  await attach(tabId);
  return withDialogGuard(tabId, chrome.debugger.sendCommand({ tabId }, method, params));
}

/// Sends ordered commands together, waiting only once for their replies.
async function cdpBatch(tabId, commands) {
  if (openDialogs.has(tabId)) throw new Error(`A page dialog is open in tab ${tabId}. Dismiss it in Chrome before continuing.`);
  await attach(tabId);
  return withDialogGuard(tabId, Promise.all(commands.map(([method, params]) => chrome.debugger.sendCommand({ tabId }, method, params))));
}

chrome.debugger.onDetach.addListener((source, reason) => {
  const session = sessions.get(source.tabId);
  if (!session) return;
  clearTimeout(session.timer);
  sessions.delete(source.tabId);
    if (reason === "canceled_by_user") {
      cancelled.add(source.tabId);
      void __harnessOwnership.sessionForTab(source.tabId).then((session) => session && __harnessOwnership.pause(session, true));
    }

});

chrome.tabs.onRemoved.addListener((tabId) => {
  const session = sessions.get(tabId);
  if (session) clearTimeout(session.timer);
  void __harnessOwnership.removeTab(tabId);
  for (const map of [sessions, scales, notes, collectors]) map.delete(tabId);
  loadWatchers.get(tabId)?.loading();
  loadWatchers.delete(tabId);
    pageScripts.delete(tabId);
    cancelled.delete(tabId);
    openDialogs.delete(tabId);
    commandWaiters.delete(tabId);

});

function remoteValue(arg) {
  if ("value" in arg) return typeof arg.value === "string" ? arg.value : JSON.stringify(arg.value);
  const preview = arg.preview;
  if (preview && Array.isArray(preview.properties)) {
    const parts = preview.properties.map((p) => (preview.subtype === "array" ? p.value : `${p.name}: ${p.value}`));
    const body = parts.join(", ") + (preview.overflow ? ", …" : "");
    return preview.subtype === "array" ? `[${body}]` : `{${body}}`;
  }
  return arg.description || arg.unserializableValue || arg.type;
}

chrome.debugger.onEvent.addListener((source, method, params) => {
  const tabId = source.tabId;
  if (method === "Page.javascriptDialogOpening") {
    stopForDialog(tabId, params);
    return;
  }
  const collected = collectors.get(tabId);
  if (!collected) return;
  if (method === "Runtime.consoleAPICalled") {
    collected.push({ level: params.type, args: params.args || [] });
  } else if (method === "Runtime.exceptionThrown") {
    const details = params.exceptionDetails || {};
    const where = details.url ? ` (${details.url}:${(details.lineNumber || 0) + 1})` : "";
    collected.push({ level: "exception", text: details.exception?.description || `${details.text || "exception"}${where}` });
  }
});

/// What a console message said. An object logged comes as a handle, good
/// while the Runtime domain is on: it is asked for its JSON.
async function consoleText(tabId, message) {
  if (message.text !== undefined) return message.text;
  const parts = [];
  for (const arg of message.args) {
    if (arg.objectId && arg.type === "object" && (!arg.subtype || arg.subtype === "array")) {
      const asked = { objectId: arg.objectId, functionDeclaration: "function() { try { return JSON.stringify(this); } catch (_) {} }", returnByValue: true };
      const reply = await chrome.debugger.sendCommand({ tabId }, "Runtime.callFunctionOn", asked).catch(() => null);
      const text = reply?.result?.value;
      if (typeof text === "string") {
        parts.push(text.length > 1000 ? `${text.slice(0, 1000)}…` : text);
        continue;
      }
    }
    parts.push(remoteValue(arg));
  }
  return parts.join(" ");
}

/// What a script threw, or what the promise it ended with was rejected with.
function thrown(details, lead) {
  const exception = details.exception || {};
  const what =
    exception.description ||
    ("value" in exception ? JSON.stringify(exception.value) : null) ||
    exception.unserializableValue ||
    details.text ||
    "an exception";
  return lead ? `${lead}: ${what}` : what;
}

/// A script's value as text: its JSON where it has one (a string as it
/// is), else what DevTools would call it (`Map(2)`, `div#main`).
async function jsonOf(tabId, result) {
  if (result.type === "undefined") return "undefined";
  if ("value" in result) return typeof result.value === "string" ? result.value : JSON.stringify(result.value, null, 2);
  if (result.objectId && result.type === "object" && (!result.subtype || result.subtype === "array")) {
    const asked = { objectId: result.objectId, functionDeclaration: "function() { return this; }", returnByValue: true };
    const reply = await chrome.debugger.sendCommand({ tabId }, "Runtime.callFunctionOn", asked).catch(() => null);
    if (reply && !reply.exceptionDetails && reply.result && "value" in reply.result) return JSON.stringify(reply.result.value, null, 2);
  }
  return String(result.description || result.unserializableValue || result.type);
}

/// What happened on the side in the tab since the last answer, as lines to add to this one.
function sideNotes(tabId) {
  const list = notes.get(tabId);
  notes.delete(tabId);
  return list && list.length ? `\n${list.join("\n")}` : "";
}

// ---------------------------------------------------------------------------
// Screenshots

function fit(width, height) {
  return Math.min(1, MAX_EDGE / Math.max(width, height), Math.sqrt(MAX_PIXELS / (width * height)));
}

async function viewport(tabId) {
  const metrics = await cdp(tabId, "Page.getLayoutMetrics");
  const view = metrics.cssVisualViewport || metrics.visualViewport;
  return { width: view.clientWidth, height: view.clientHeight };
}

/// What one screenshot pixel is in CSS pixels in the tab.
async function scaleOf(tabId) {
  if (!scales.has(tabId)) {
    const view = await viewport(tabId);
    scales.set(tabId, fit(view.width, view.height));
  }
  return scales.get(tabId);
}

function base64(bytes) {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
  return btoa(binary);
}

/// A PNG of the tab's viewport. Chrome draws only the tab a window shows, but
/// captures any of them where it is: focus emulation, on for the session, keeps
/// a tab behind another drawing, and the capture makes Chrome produce a frame
/// without bringing the tab to the front. `fromSurface: false` is not used for
/// that: Chrome rejects it outside a trusted session, which would leave
/// bringing the tab to the front as the only way. A page that stopped drawing
/// (occluded a long while, a minimized window) is nudged by a tiny screencast;
/// only if no frame can be had is the tab brought to the front for the moment
/// it takes, then the tab that was there put back.
async function grab(tab) {
  const shoot = () => cdp(tab.id, "Page.captureScreenshot", { format: "jpeg", quality: 90 }).then((shot) => shot.data);
  const window = await chrome.windows.get(tab.windowId).catch(() => null);
  if (tab.active && window?.state !== "minimized") return shoot();
  const drawn = await Promise.race([shoot().catch(() => null), sleep(1000).then(() => null)]);
  if (drawn) return drawn;
  // A screencast asks a page Chrome stopped drawing for frames, without showing
  // or activating it; at 16x16 it costs next to nothing.
  const nudging = await cdp(tab.id, "Page.startScreencast", { format: "jpeg", quality: 1, maxWidth: 16, maxHeight: 16 }).catch(() => false);
  if (nudging) {
    const nudged = await Promise.race([shoot().catch(() => null), sleep(1000).then(() => null)]);
    await cdp(tab.id, "Page.stopScreencast").catch(() => {});
    if (nudged) return nudged;
  }
  const [front] = await chrome.tabs.query({ windowId: tab.windowId, active: true });
  const raised = !tab.active;
  if (raised) await chrome.tabs.update(tab.id, { active: true });
  try {
    const data = await shoot();
    if (raised) {
      const list = notes.get(tab.id) || [];
      list.push("The tab was brought to the front for the capture, then the tab you had in front put back.");
      notes.set(tab.id, list);
    }
    return data;
  } finally {
    if (front && front.id !== tab.id) await chrome.tabs.update(front.id, { active: true }).catch(() => {});
  }
}

/// The screenshot as the model gets it, with what maps it to the page: for
/// `region` ([x0, y0, x1, y1] in the last whole screenshot), that part as
/// it is there (`at`) and how much larger it is drawn (`zoom`).
async function capture(tab, region) {
  const tabId = tab.id;
  const view = await viewport(tabId);
  let crop = { x: 0, y: 0, width: view.width, height: view.height };
  let scale = fit(view.width, view.height);
  let mapped = {};
  if (region) {
    const known = await scaleOf(tabId);
    const [x0, y0, x1, y1] = region.map((v) => v / known);
    crop = { x: Math.max(0, x0), y: Math.max(0, y0), width: Math.min(view.width, x1) - Math.max(0, x0), height: Math.min(view.height, y1) - Math.max(0, y0) };
    if (!(crop.width >= 1 && crop.height >= 1)) throw new Error("`region` is [x0, y0, x1, y1] inside the last screenshot, with x0 < x1 and y0 < y1.");
    // As large as the limits allow, up to three times: that is what zooming in is for.
    scale = Math.min(3, MAX_EDGE / Math.max(crop.width, crop.height), Math.sqrt(MAX_PIXELS / (crop.width * crop.height)));
    const at = [crop.x, crop.y, crop.x + crop.width, crop.y + crop.height].map((v) => Math.round(v * known));
    mapped = { at, zoom: scale / known };
  } else {
    scales.set(tabId, scale);
  }
  const data = await grab(tab);
  const source = await (await fetch(`data:image/jpeg;base64,${data}`)).blob();
  const bitmap = await createImageBitmap(source);
  // Device pixels per CSS pixel, as captured.
  const density = bitmap.width / view.width;
  const width = Math.max(1, Math.round(crop.width * scale));
  const height = Math.max(1, Math.round(crop.height * scale));
  const canvas = new OffscreenCanvas(width, height);
  const context = canvas.getContext("2d");
  context.imageSmoothingQuality = "high";
  context.drawImage(bitmap, crop.x * density, crop.y * density, crop.width * density, crop.height * density, 0, 0, width, height);
  bitmap.close();
  const blob = await canvas.convertToBlob({ type: "image/jpeg", quality: 0.8 });
  return { width, height, ...mapped, data: base64(new Uint8Array(await blob.arrayBuffer())) };
}

// ---------------------------------------------------------------------------
// Mouse and keyboard

let mac = /mac/i.test(navigator.userAgentData?.platform || navigator.platform || "");

const MODIFIERS = { alt: 1, option: 1, opt: 1, ctrl: 2, control: 2, meta: 4, cmd: 4, command: 4, super: 4, win: 4, windows: 4, shift: 8 };
const NAMED_KEYS = {
  enter: ["Enter", "Enter", 13, "\r"], return: ["Enter", "Enter", 13, "\r"], tab: ["Tab", "Tab", 9],
  escape: ["Escape", "Escape", 27], esc: ["Escape", "Escape", 27], backspace: ["Backspace", "Backspace", 8],
  delete: ["Delete", "Delete", 46], del: ["Delete", "Delete", 46], insert: ["Insert", "Insert", 45],
  space: [" ", "Space", 32, " "], up: ["ArrowUp", "ArrowUp", 38], down: ["ArrowDown", "ArrowDown", 40],
  left: ["ArrowLeft", "ArrowLeft", 37], right: ["ArrowRight", "ArrowRight", 39], arrowup: ["ArrowUp", "ArrowUp", 38],
  arrowdown: ["ArrowDown", "ArrowDown", 40], arrowleft: ["ArrowLeft", "ArrowLeft", 37], arrowright: ["ArrowRight", "ArrowRight", 39],
  home: ["Home", "Home", 36], end: ["End", "End", 35], pageup: ["PageUp", "PageUp", 33], pagedown: ["PageDown", "PageDown", 34],
  prior: ["PageUp", "PageUp", 33], next: ["PageDown", "PageDown", 34],
};
for (let n = 1; n <= 12; n++) NAMED_KEYS[`f${n}`] = [`F${n}`, `F${n}`, 111 + n];
const SHIFTED = '~!@#$%^&*()_+{}|:"<>?';
const UNSHIFTED = "`1234567890-=[]\\;',./";
const PUNCTUATION = {
  "`": ["Backquote", 192], "-": ["Minus", 189], "=": ["Equal", 187], "[": ["BracketLeft", 219], "]": ["BracketRight", 221],
  "\\": ["Backslash", 220], ";": ["Semicolon", 186], "'": ["Quote", 222], ",": ["Comma", 188], ".": ["Period", 190], "/": ["Slash", 191],
};
// What Chrome on macOS does for these itself, rather than leave to the page.
const MAC_COMMANDS = { a: "selectAll", c: "copy", v: "paste", x: "cut", z: "undo" };

function namedKey(name) {
  const found = NAMED_KEYS[name.toLowerCase().replace(/[_\s-]/g, "")];
  return found ? { key: found[0], code: found[1], vk: found[2], text: found[3] } : null;
}

/// The key that types `ch` on a US keyboard, if one does.
function charKey(ch) {
  if (ch === " ") return namedKey("space");
  let base = ch;
  let shift = false;
  const at = SHIFTED.indexOf(ch);
  if (at >= 0) {
    base = UNSHIFTED[at];
    shift = true;
  } else if (ch >= "A" && ch <= "Z") {
    base = ch.toLowerCase();
    shift = true;
  }
  if (base >= "a" && base <= "z") return { key: ch, code: `Key${base.toUpperCase()}`, vk: base.toUpperCase().charCodeAt(0), text: ch, shift };
  if (base >= "0" && base <= "9") return { key: ch, code: `Digit${base}`, vk: base.charCodeAt(0), text: ch, shift };
  if (PUNCTUATION[base]) return { key: ch, code: PUNCTUATION[base][0], vk: PUNCTUATION[base][1], text: ch, shift };
  return null;
}

function modifierBits(text) {
  let bits = 0;
  for (const name of String(text || "").split("+").map((part) => part.trim().toLowerCase()).filter(Boolean)) {
    if (!(name in MODIFIERS)) throw new Error(`Unknown modifier \`${name}\`: use ctrl, alt, shift or cmd.`);
    bits |= MODIFIERS[name];
  }
  return bits;
}

function keyEvents(key, modifiers = 0) {
  const bits = modifiers | (key.shift ? 8 : 0);
  // With Ctrl, Alt or Cmd held, a key types nothing.
  const text = bits & 7 ? undefined : key.text;
  const event = { key: key.key, code: key.code, windowsVirtualKeyCode: key.vk, nativeVirtualKeyCode: key.vk, modifiers: bits };
  const down = { ...event, type: text ? "keyDown" : "rawKeyDown" };
  if (text) Object.assign(down, { text, unmodifiedText: text });
  if (mac && (bits & 7) === 4) {
    const command = MAC_COMMANDS[String(key.key).toLowerCase()];
    if (command) down.commands = [command === "undo" && bits & 8 ? "redo" : command];
  }
  return [["Input.dispatchKeyEvent", down], ["Input.dispatchKeyEvent", { ...event, type: "keyUp" }]];
}

async function press(tabId, key, modifiers = 0) {
  await cdpBatch(tabId, keyEvents(key, modifiers));
}

/// Presses `chord` (`ctrl+a`, `Enter`, `shift+Tab`).
async function pressChord(tabId, chord) {
  const parts = chord.split("+");
  let name = parts.pop();
  // `ctrl++` is Ctrl and the plus key.
  if (name === "" && chord.endsWith("+")) {
    name = "+";
    if (parts[parts.length - 1] === "") parts.pop();
  }
  const modifiers = modifierBits(parts.join("+"));
  const key = namedKey(name) || (name.length === 1 ? charKey(name) : null);
  if (!key) throw new Error(`Unknown key \`${name}\`: use a character, or a name such as Enter, Tab, Escape, Backspace, ArrowDown, PageDown, Home, F5.`);
  await press(tabId, key, modifiers);
}

async function typeText(tabId, text) {
  // Plain text is one browser command; line breaks and tabs retain key events.
  const commands = [];
  let run = "";
  for (const ch of text.replace(/\r\n?/g, "\n")) {
    const key = ch === "\n" ? namedKey("enter") : ch === "\t" ? namedKey("tab") : null;
    if (!key) {
      run += ch;
      continue;
    }
    if (run) commands.push(["Input.insertText", { text: run }]);
    run = "";
    commands.push(...keyEvents(key));
  }
  if (run) commands.push(["Input.insertText", { text: run }]);
  if (commands.length) await cdpBatch(tabId, commands);
}

function mouseCommand(type, x, y, more = {}) {
  return ["Input.dispatchMouseEvent", { type, x, y, button: "none", ...more }];
}

async function mouse(tabId, type, x, y, more = {}) {
  await cdp(tabId, ...mouseCommand(type, x, y, more));
}

async function click(tabId, x, y, button, count, modifiers) {
  const commands = [mouseCommand("mouseMoved", x, y, { modifiers })];
  const buttons = button === "right" ? 2 : 1;
  for (let n = 1; n <= count; n++) {
    commands.push(mouseCommand("mousePressed", x, y, { button, buttons, clickCount: n, modifiers }));
    commands.push(mouseCommand("mouseReleased", x, y, { button, clickCount: n, modifiers }));
  }
  await cdpBatch(tabId, commands);
}

/// Where a call points, in CSS pixels: `ref`'s middle, or `coordinate` as the last screenshot had it.
async function target(tabId, params, name = "coordinate") {
  if (params.ref && name === "coordinate") {
    const at = await inPage(tabId, "locate", params.ref);
    const covered = at.covered ? ` Another element is over its middle and may take the action instead: ${at.covered}` : "";
    return { x: at.x, y: at.y, what: `${at.description}${covered}` };
  }
  const given = params[name];
  if (!Array.isArray(given) || given.length !== 2 || !given.every(Number.isFinite)) {
    throw new Error(
      name === "coordinate"
        ? "Give `ref` (from chrome_read_page) or `coordinate` ([x, y] in the last chrome_screenshot)."
        : `Give \`${name}\` as [x, y] in the last chrome_screenshot.`,
    );
  }
  const scale = await scaleOf(tabId);
  return { x: given[0] / scale, y: given[1] / scale, what: `(${given[0]}, ${given[1]})` };
}

const CLICKS = {
  left_click: ["left", 1, "Clicked"],
  right_click: ["right", 1, "Right-clicked"],
  double_click: ["left", 2, "Double-clicked"],
  triple_click: ["left", 3, "Triple-clicked"],
};

async function act(tab, params) {
  const tabId = tab.id;
  const action = params.action;
  if (CLICKS[action]) {
    const [button, count, done] = CLICKS[action];
    const at = await target(tabId, params);
    if (at.covered) throw new Error(`Refusing to click ${at.what}: ${at.covered} covers its center. Read the page again or use a screenshot to select the visible target.`);
    await click(tabId, at.x, at.y, button, count, modifierBits(params.modifiers));
    return `${done} ${at.what}; action dispatched, verify the page for its result`;
  }
  switch (action) {
    case "hover": {
      const at = await target(tabId, params);
      await mouse(tabId, "mouseMoved", at.x, at.y);
      return `Moved the pointer to ${at.what}`;
    }
    case "left_click_drag": {
      const from = await target(tabId, params, "start_coordinate");
      const to = await target(tabId, params);
      const commands = [
        mouseCommand("mouseMoved", from.x, from.y),
        mouseCommand("mousePressed", from.x, from.y, { button: "left", buttons: 1, clickCount: 1 }),
      ];
      for (let step = 1; step <= 8; step++) {
        const part = step / 8;
        commands.push(mouseCommand("mouseMoved", from.x + (to.x - from.x) * part, from.y + (to.y - from.y) * part, { button: "left", buttons: 1 }));
      }
      commands.push(mouseCommand("mouseReleased", to.x, to.y, { button: "left", clickCount: 1 }));
      await cdpBatch(tabId, commands);
      return `Dragged from ${from.what} to ${to.what}`;
    }
    case "type": {
      if (typeof params.text !== "string" || !params.text) throw new Error("`type` needs `text`.");
      if (params.ref || params.coordinate) {
        const at = await target(tabId, params);
        await click(tabId, at.x, at.y, "left", 1, 0);
      }
      await typeText(tabId, params.text);
      return `Typed ${params.text.length} characters`;
    }
    case "key": {
      const chords = String(params.text || "").split(/\s+/).filter(Boolean);
      if (!chords.length) throw new Error("`key` needs `text`: the keys to press, such as `Enter`, `ctrl+a` or `Down Down Enter`.");
      for (const chord of chords) await pressChord(tabId, chord);
      return `Pressed ${chords.join(" ")}`;
    }
    case "scroll": {
      const direction = params.scroll_direction || "down";
      const amount = (Number.isFinite(params.scroll_amount) ? params.scroll_amount : 3) * 100;
      const delta = { up: [0, -amount], down: [0, amount], left: [-amount, 0], right: [amount, 0] }[direction];
      if (!delta) throw new Error("`scroll_direction` is up, down, left or right.");
      let at;
      if (params.ref || params.coordinate) {
        at = await target(tabId, params);
      } else {
        const view = await viewport(tabId);
        at = { x: view.width / 2, y: view.height / 2 };
      }
      const wheel = mouse(tabId, "mouseWheel", at.x, at.y, { deltaX: delta[0], deltaY: delta[1] }).then(() => true, () => false);
      // A wheel event goes unanswered in a tab Chrome is not drawing.
      const turned = await Promise.race([wheel, sleep(300).then(() => false)]);
      if (!turned) await inPage(tabId, "scrollBy", delta[0], delta[1]);
      await sleep(50);
      return `Scrolled ${direction}. ${await inPage(tabId, "position")}`;
    }
    case "scroll_to": {
      if (!params.ref) throw new Error("`scroll_to` needs `ref`.");
      const at = await inPage(tabId, "locate", params.ref);
      return `Scrolled to ${at.description}. ${await inPage(tabId, "position")}`;
    }
    case "wait": {
      const seconds = Math.min(30, Math.max(0, Number.isFinite(params.duration) ? params.duration : 1));
      await sleep(seconds * 1000);
      return `Waited ${seconds} s`;
    }
    default:
      throw new Error(`Unknown action \`${action}\`.`);
  }
}

// ---------------------------------------------------------------------------
// What the harness asks for

const HANDLERS = {
  async tabs(_params, session) {
    const tabs = await groupTabs(session);
    const state = await __harnessOwnership.state();
    const owned = new Set(state.sessions.find((entry) => entry.session === session)?.tabs.filter((t) => t.owned).map((t) => t.id) || []);
    const listed = tabs.map((t) => ({ id: t.id, title: t.title || "(no title)", url: t.url || t.pendingUrl || "", active: Boolean(t.active), owned: owned.has(t.id) }));
    const lines = listed.map((t) => `- tab ${t.id}${t.active ? " (showing)" : ""}: ${t.title}\n  ${t.url}`);
    const text = lines.length
      ? `Tabs available to this conversation:\n${lines.join("\n")}`
      : "No tabs yet. Use the harness extension popup to share a tab, or chrome_navigate to open a private tab for this conversation.";
    return { text, tabs: listed };
  },

  async wait_for({ tab, ref, locator, text, state, timeout_ms }, session) {
    const waiting = await ownTab(session, tab);
    return { text: await chromePage.wait(waiting.id, { ref, locator, text, state, timeout_ms }) };
  },

  async navigate({ tab, url }, session) {
    const move = { back: "goBack", forward: "goForward", reload: "reload" }[String(url).trim().toLowerCase()];
    let opened;
    let watcher;
    if (tab == null) {
      if (move) throw new Error(`\`${url}\` needs \`tab\`.`);
      opened = await newTab(session);
      watcher = watchLoad(opened.id, opened.url, true);
      await chrome.tabs.update(opened.id, { url: address(url) });
    } else {
      opened = await ownTab(session, tab);
      watcher = watchLoad(opened.id, opened.url, true);
      if (move) await chrome.tabs[move](opened.id);
      else await chrome.tabs.update(opened.id, { url: address(url) });
    }
    const { tab: now, done } = await watcher.wait();
    scales.delete(now.id);
    return {
      text: `${tabLine(now)}${done ? "" : `\nIt is still loading after ${LOAD_TIMEOUT_MS / 1000} s.`}${sideNotes(now.id)}`,
      loaded: done,
      tab: { id: now.id, title: now.title || "(no title)", url: now.url || now.pendingUrl || "" },
    };
  },

  async close_tab({ tab }, session) {
    await __harnessOwnership.closeTab(session, tab);
    return { text: `Closed tab ${tab}` };
  },

  async read_page({ tab, format, ref, locator, query }, session) {
    const reading = await ownTab(session, tab);
    return { text: await chromePage.read(reading.id, { format: format || "interactive", ref, locator, query }) };
  },

  async screenshot({ tab, region }, session) {
    const shown = await ownTab(session, tab);
    const image = await capture(shown, region);
    let text = `Tab ${shown.id}, ${image.width}x${image.height}. Coordinates for chrome_computer are pixels in this image.`;
    if (region) {
      const [x0, y0, x1, y1] = image.at;
      const zoom = Number(image.zoom.toFixed(3));
      text =
        `[${x0}, ${y0}, ${x1}, ${y1}] of the last screenshot, enlarged ${zoom} times to ${image.width}x${image.height}. ` +
        `chrome_computer takes coordinates in the whole screenshot, not this image: a point (x, y) here is ` +
        `(${x0} + x / ${zoom}, ${y0} + y / ${zoom}) there. Clicking by ref (chrome_read_page) needs no coordinates.`;
    }
    return { text: text + sideNotes(shown.id), image: { media_type: "image/jpeg", data: image.data } };
  },

  async computer(params, session) {
    const tab = await ownTab(session, params.tab);
    const action = params.action;
    let point = null;
    if (["left_click", "right_click", "double_click", "triple_click", "hover"].includes(action)) {
      if (params.ref || params.locator) {
        point = await chromePage.locate(tab.id, { ref: params.ref, locator: params.locator }, () => ownTab(session, tab.id));
      } else if (params.coordinate) {
        point = await target(tab.id, params);
        await ownTab(session, tab.id);
      } else {
        throw new Error("Give `ref`, `locator` or `coordinate`.");
      }
      if (action !== "hover") await click(tab.id, point.x, point.y, action === "right_click" ? "right" : "left", action === "double_click" ? 2 : action === "triple_click" ? 3 : 1, modifierBits(params.modifiers));
      else await mouse(tab.id, "mouseMoved", point.x, point.y);
      return { text: `${action} dispatched for tab ${tab.id}${sideNotes(tab.id)}`, action, tabId: tab.id, dispatched: true, point: { x: point.x, y: point.y } };
    }
    const text = await act(tab, params);
    await ownTab(session, tab.id);
    return { text: text + sideNotes(tab.id), action, tabId: tab.id, dispatched: action !== "wait" };
  },

  async form_input({ tab, ref, locator, value }, session) {
    const filling = await ownTab(session, tab);
    const text = await chromePage.fill(filling.id, { ref, locator, value }, () => ownTab(session, tab));
    return { text: `Set ${text}`, tabId: tab, value: text };
  },

  async javascript({ tab, code }, session) {
    const running = await ownTab(session, tab);
    const tabId = running.id;
    // The value stays in the page, as a handle, until it is known what it is.
    const objectGroup = "harness";
    try {
      const reply = await cdp(tabId, "Runtime.evaluate", {
        expression: code,
        objectGroup,
        awaitPromise: true,
        userGesture: true,
        replMode: true,
      });
      if (reply.exceptionDetails) throw new Error(thrown(reply.exceptionDetails));
      let result = reply.result || {};
      // REPL mode awaits a top-level `await`, not a promise the script ends
      // with, such as an async function's call.
      if (result.subtype === "promise") {
        const settled = await cdp(tabId, "Runtime.awaitPromise", { promiseObjectId: result.objectId });
        if (settled.exceptionDetails) throw new Error(thrown(settled.exceptionDetails, "The promise was rejected"));
        result = settled.result || {};
      }
      const value = await jsonOf(tabId, result);
      await ownTab(session, tabId);
      return { text: value + sideNotes(tabId), value, tabId };
    } finally {
      if (!openDialogs.has(tabId)) {
        void chrome.debugger.sendCommand({ tabId }, "Runtime.releaseObjectGroup", { objectGroup }).catch(() => {});
      }
    }
  },

  async console({ tab, pattern, only_errors, limit, clear }, session) {
    const watched = await ownTab(session, tab);
    const tabId = watched.id;
    let matching = null;
    if (pattern) {
      try {
        matching = new RegExp(pattern, "i");
      } catch (e) {
        throw new Error(`\`pattern\` is not a regular expression: ${e.message}`);
      }
    }
    // Enabling the Runtime domain replays what the page logged so far; it
    // is left on no longer than that takes.
    const collected = [];
    let messages = collected;
    collectors.set(tabId, collected);
    try {
      await cdp(tabId, "Runtime.enable");
      await sleep(150);
      collectors.delete(tabId);
      if (only_errors) messages = messages.filter((m) => ["error", "assert", "exception"].includes(m.level));
      // The latest are the ones asked for; reading each takes a moment.
      messages = messages.slice(-MAX_CONSOLE);
      for (const message of messages) message.text = await consoleText(tabId, message);
      if (clear) await cdp(tabId, "Runtime.discardConsoleEntries");
    } finally {
      collectors.delete(tabId);
      if (!openDialogs.has(tabId)) {
        void chrome.debugger.sendCommand({ tabId }, "Runtime.disable").catch(() => {});
      }
    }
    if (matching) messages = messages.filter((m) => matching.test(m.text));
    const most = Number.isInteger(limit) && limit > 0 ? limit : 100;
    const shown = messages.slice(-most);
    const cleared = clear ? " They are cleared now." : "";
    if (!shown.length) {
      return { text: `No ${only_errors ? "errors" : "console messages"}${pattern ? ` matching /${pattern}/` : ""} in tab ${tabId} (of ${collected.length} logged).${cleared}` };
    }
    const more = messages.length > shown.length ? `The last ${shown.length} of ${messages.length} messages` : `${shown.length} console ${shown.length === 1 ? "message" : "messages"}`;
    return { text: `${more} in tab ${tabId}:${cleared}\n${shown.map((m) => `[${m.level}] ${m.text}`).join("\n")}` };
  },
};

chrome.runtime.getPlatformInfo().then((info) => {
  mac = info.os === "mac";
});
