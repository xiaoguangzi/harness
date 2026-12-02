// The harness extension's service worker. It connects to the native host the
// harness installed (`harness chrome install`), takes requests from harness
// processes over it and answers each: `{id, method, params}` in,
// `{id, result}` or `{id, error}` out.
//
// It reaches only the tabs in a tab group named "harness". Pages are read
// and form fields filled from an isolated-world script (page.js); the
// debugger is attached to a tab only for what needs it (trusted mouse and
// key events, screenshots, running JavaScript, the console) and let go once
// the tab has been left alone for a while.

const HOST = "com.harness_agent.chrome";
// What the harness expects of the extension; `harness chrome install` writes
// the files again when it changes.
const PROTOCOL = 1;
const GROUP = "harness";
const DETACH_IDLE_MS = 60_000;
// What a screenshot is scaled down to: larger ones the model's API would
// scale down itself, and the coordinates would no longer match.
const MAX_EDGE = 1568;
const MAX_PIXELS = 1_150_000;
const LOAD_TIMEOUT_MS = 30_000;
/// The console messages looked at, at most: the latest.
const MAX_CONSOLE = 500;

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// ---------------------------------------------------------------------------
// The native host

let port = null;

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
  const brand = (navigator.userAgentData?.brands || []).find((b) => !/not.?a.?brand|chromium/i.test(b.brand));
  opened.postMessage({
    type: "hello",
    protocol: PROTOCOL,
    browser: brand ? `${brand.brand} ${brand.version}` : "Chromium",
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
    const handler = HANDLERS[message.method];
    if (!handler) throw new Error(`The extension does not know \`${message.method}\`: run \`harness chrome install\` and reload it.`);
    reply = { id: message.id, result: await handler(message.params || {}) };
  } catch (e) {
    reply = { id: message.id, error: String((e && e.message) || e) };
  }
  try {
    to.postMessage(reply);
  } catch (_) {
    // The host went away meanwhile.
  }
}

// ---------------------------------------------------------------------------
// Tabs: only those in a tab group named "harness"

async function groups() {
  return chrome.tabGroups.query({ title: GROUP });
}

async function groupTabs() {
  const tabs = [];
  for (const group of await groups()) tabs.push(...(await chrome.tabs.query({ groupId: group.id })));
  return tabs;
}

async function ownTab(id) {
  if (!Number.isInteger(id)) throw new Error("`tab` must be a tab id, as chrome_tabs lists them.");
  let tab;
  try {
    tab = await chrome.tabs.get(id);
  } catch (_) {
    throw new Error(`There is no tab ${id} (any more); chrome_tabs lists the tabs.`);
  }
  if (tab.groupId === -1 || !(await groups()).some((g) => g.id === tab.groupId)) {
    throw new Error(
      `Tab ${id} is not in the "${GROUP}" tab group, the only tabs these tools reach. ` +
        `Open the page with chrome_navigate, or ask the user to move the tab into that group.`,
    );
  }
  return tab;
}

function tabLine(tab) {
  return `Tab ${tab.id}: ${tab.title || "(no title)"}\nURL: ${tab.url || tab.pendingUrl || ""}`;
}

/// Opens `url` in a new tab of the group, making the group if there is none.
/// It opens behind the tab the user is looking at, which stays in front.
async function newTab(url) {
  const existing = await groups();
  let windowId = existing[0]?.windowId;
  if (windowId === undefined) {
    const last = await chrome.windows.getLastFocused().catch(() => null);
    if (last && last.type === "normal" && !last.incognito) windowId = last.id;
  }
  let tab;
  if (windowId === undefined) {
    const created = await chrome.windows.create({ url, focused: false });
    tab = created.tabs[0];
  } else {
    tab = await chrome.tabs.create({ windowId, url, active: false });
  }
  if (existing.length) {
    await chrome.tabs.group({ tabIds: tab.id, groupId: existing[0].id });
  } else {
    const groupId = await chrome.tabs.group({ tabIds: tab.id, createProperties: { windowId: tab.windowId } });
    await chrome.tabGroups.update(groupId, { title: GROUP, color: "orange" });
  }
  return tab;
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

/// Waits until the tab has loaded: it may take a moment to start loading.
async function loaded(tabId) {
  const start = Date.now();
  let began = false;
  for (;;) {
    const tab = await chrome.tabs.get(tabId);
    if (tab.status === "loading") began = true;
    else if (began || Date.now() - start > 1000) return { tab, done: true };
    if (Date.now() - start > LOAD_TIMEOUT_MS) return { tab, done: false };
    await sleep(100);
  }
}

// ---------------------------------------------------------------------------
// The page script

function pageError(e) {
  const message = String((e && e.message) || e);
  if (/cannot access|cannot be scripted|extensions gallery|chrome:\/\//i.test(message)) {
    return `The extension cannot reach into this page (${message}). Browser pages (chrome://…), the Web Store and blocked sites stay closed to it.`;
  }
  return message;
}

let documents = 0;

/// Letters for the next document the page script goes into: a, b, …, z, ba, …
function documentLetters() {
  let n = documents++;
  let letters = "";
  do {
    letters = String.fromCharCode(97 + (n % 26)) + letters;
    n = Math.floor(n / 26);
  } while (n > 0);
  return letters;
}

/// Calls `name` of page.js in the tab's top frame, putting the script there first if it is not.
async function inPage(tabId, name, ...args) {
  const call = async () => {
    const results = await chrome.scripting.executeScript({
      target: { tabId },
      func: (method, params) => (globalThis.__harness ? globalThis.__harness.call(method, params) : { missing: true }),
      args: [name, args],
    });
    return results && results[0] ? results[0].result : null;
  };
  let reply;
  try {
    reply = await call();
    if (reply && reply.missing) {
      const set = (letters) => {
        globalThis.__harnessDocument = letters;
      };
      await chrome.scripting.executeScript({ target: { tabId }, func: set, args: [documentLetters()] });
      await chrome.scripting.executeScript({ target: { tabId }, files: ["page.js"] });
      reply = await call();
    }
  } catch (e) {
    throw new Error(pageError(e));
  }
  if (!reply || reply.missing) throw new Error("The page gave no answer; it may still be loading.");
  if (reply.error) throw new Error(reply.error);
  return reply.value;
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
  await attach(tabId);
  return chrome.debugger.sendCommand({ tabId }, method, params);
}

chrome.debugger.onDetach.addListener((source, reason) => {
  const session = sessions.get(source.tabId);
  if (!session) return;
  clearTimeout(session.timer);
  sessions.delete(source.tabId);
  if (reason === "canceled_by_user") cancelled.add(source.tabId);
});

chrome.tabs.onRemoved.addListener((tabId) => {
  const session = sessions.get(tabId);
  if (session) clearTimeout(session.timer);
  for (const map of [sessions, scales, notes, collectors]) map.delete(tabId);
  cancelled.delete(tabId);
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
    const said = JSON.stringify(params.message || "");
    const list = notes.get(tabId) || [];
    list.push(`The page opened ${params.type === "alert" ? "an alert" : `a ${params.type} dialog`} saying ${said}; it was accepted.`);
    notes.set(tabId, list);
    const reply = { accept: true, promptText: params.defaultPrompt || "" };
    chrome.debugger.sendCommand({ tabId }, "Page.handleJavaScriptDialog", reply).catch(() => {});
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
  const shoot = () => cdp(tab.id, "Page.captureScreenshot", { format: "png" }).then((shot) => shot.data);
  const window = await chrome.windows.get(tab.windowId).catch(() => null);
  if (tab.active && window?.state !== "minimized") return shoot();
  const drawn = await Promise.race([shoot().catch(() => null), sleep(5000).then(() => null)]);
  if (drawn) return drawn;
  // A screencast asks a page Chrome stopped drawing for frames, without showing
  // or activating it; at 16x16 it costs next to nothing.
  const nudging = await cdp(tab.id, "Page.startScreencast", { format: "jpeg", quality: 1, maxWidth: 16, maxHeight: 16 }).catch(() => false);
  if (nudging) {
    const nudged = await Promise.race([shoot().catch(() => null), sleep(5000).then(() => null)]);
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
  const png = await (await fetch(`data:image/png;base64,${data}`)).blob();
  const bitmap = await createImageBitmap(png);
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

async function press(tabId, key, modifiers = 0) {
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
  await cdp(tabId, "Input.dispatchKeyEvent", down);
  await cdp(tabId, "Input.dispatchKeyEvent", { ...event, type: "keyUp" });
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
  const insert = async (run) => {
    if (run) await cdp(tabId, "Input.insertText", { text: run });
  };
  // Key by key, as pages that watch the keyboard expect; a long text goes
  // in a line at a time, as pasting would.
  const byKey = text.length <= 500;
  let run = "";
  for (const ch of text.replace(/\r\n?/g, "\n")) {
    const key = ch === "\n" ? namedKey("enter") : ch === "\t" ? namedKey("tab") : byKey ? charKey(ch) : null;
    if (!key) {
      run += ch;
      continue;
    }
    await insert(run);
    run = "";
    await press(tabId, key);
  }
  await insert(run);
}

async function mouse(tabId, type, x, y, more = {}) {
  await cdp(tabId, "Input.dispatchMouseEvent", { type, x, y, button: "none", ...more });
}

async function click(tabId, x, y, button, count, modifiers) {
  await mouse(tabId, "mouseMoved", x, y, { modifiers });
  const buttons = button === "right" ? 2 : 1;
  for (let n = 1; n <= count; n++) {
    await mouse(tabId, "mousePressed", x, y, { button, buttons, clickCount: n, modifiers });
    await mouse(tabId, "mouseReleased", x, y, { button, clickCount: n, modifiers });
  }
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
    await click(tabId, at.x, at.y, button, count, modifierBits(params.modifiers));
    return `${done} ${at.what}`;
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
      await mouse(tabId, "mouseMoved", from.x, from.y);
      await mouse(tabId, "mousePressed", from.x, from.y, { button: "left", buttons: 1, clickCount: 1 });
      for (let step = 1; step <= 8; step++) {
        const part = step / 8;
        await mouse(tabId, "mouseMoved", from.x + (to.x - from.x) * part, from.y + (to.y - from.y) * part, { button: "left", buttons: 1 });
        await sleep(15);
      }
      await mouse(tabId, "mouseReleased", to.x, to.y, { button: "left", clickCount: 1 });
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
      const turned = await Promise.race([wheel, sleep(2000).then(() => false)]);
      if (!turned) await inPage(tabId, "scrollBy", delta[0], delta[1]);
      await sleep(150);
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
  async tabs() {
    const tabs = await groupTabs();
    if (!tabs.length) {
      return {
        text:
          `No tabs yet. chrome_navigate without \`tab\` opens a page in a new one; these tools reach only the tabs ` +
          `in the "${GROUP}" tab group, which the user can also move a tab into.`,
      };
    }
    const lines = tabs.map((t) => `- tab ${t.id}${t.active ? " (showing)" : ""}: ${t.title || "(no title)"}\n  ${t.url || t.pendingUrl || ""}`);
    return { text: `Tabs in the "${GROUP}" tab group:\n${lines.join("\n")}` };
  },

  async navigate({ tab, url }) {
    const move = { back: "goBack", forward: "goForward", reload: "reload" }[String(url).trim().toLowerCase()];
    let opened;
    if (tab == null) {
      if (move) throw new Error(`\`${url}\` needs \`tab\`.`);
      opened = await newTab(address(url));
    } else {
      opened = await ownTab(tab);
      if (move) await chrome.tabs[move](opened.id);
      else await chrome.tabs.update(opened.id, { url: address(url) });
    }
    const { tab: now, done } = await loaded(opened.id);
    scales.delete(now.id);
    return { text: `${tabLine(now)}${done ? "" : `\nIt is still loading after ${LOAD_TIMEOUT_MS / 1000} s.`}${sideNotes(now.id)}` };
  },

  async close_tab({ tab }) {
    const closing = await ownTab(tab);
    await chrome.tabs.remove(closing.id);
    return { text: `Closed tab ${closing.id}` };
  },

  async read_page({ tab, format, ref, query }) {
    const reading = await ownTab(tab);
    return { text: await inPage(reading.id, "read", format || "interactive", ref || null, query || null) };
  },

  async screenshot({ tab, region }) {
    const shown = await ownTab(tab);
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

  async computer(params) {
    const tab = await ownTab(params.tab);
    const text = await act(tab, params);
    return { text: text + sideNotes(tab.id) };
  },

  async form_input({ tab, ref, value }) {
    const filling = await ownTab(tab);
    return { text: `Set ${await inPage(filling.id, "setValue", ref, value)}` };
  },

  async javascript({ tab, code }) {
    const running = await ownTab(tab);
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
      return { text: (await jsonOf(tabId, result)) + sideNotes(tabId) };
    } finally {
      await chrome.debugger.sendCommand({ tabId }, "Runtime.releaseObjectGroup", { objectGroup }).catch(() => {});
    }
  },

  async console({ tab, pattern, only_errors, limit, clear }) {
    const watched = await ownTab(tab);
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
      await chrome.debugger.sendCommand({ tabId }, "Runtime.disable").catch(() => {});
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
