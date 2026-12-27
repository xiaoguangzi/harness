const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

function fixture() {
  const tabs = new Map([[4, { id: 4, windowId: 7, groupId: -1, active: true, url: "https://user.test/", title: "User page", incognito: false }]]);
  const groups = new Map();
  let nextTab = 5;
  let nextGroup = 2;
  let session = {};
  const api = {
    storage: { session: {
      async get(key) { return { [key]: session[key] }; },
      async set(value) { session = { ...session, ...value }; },
    } },
    tabs: {
      async get(id) { const tab = tabs.get(id); if (!tab) throw new Error("missing"); return { ...tab }; },
      async query(query) {
        return [...tabs.values()].filter((tab) => query.groupId === undefined ? tab.active : tab.groupId === query.groupId).map((tab) => ({ ...tab }));
      },
      async create(options) {
        const tab = { id: nextTab++, windowId: options.windowId, groupId: -1, active: Boolean(options.active), url: options.url, title: "", incognito: false };
        tabs.set(tab.id, tab);
        return { ...tab };
      },
      async group({ tabIds, createProperties, groupId }) {
        const list = Array.isArray(tabIds) ? tabIds : [tabIds];
        const id = groupId || nextGroup++;
        const first = tabs.get(list[0]);
        if (!groups.has(id)) groups.set(id, { id, windowId: createProperties?.windowId || first?.windowId || 7, title: "" });
        for (const tabId of list) tabs.get(tabId).groupId = id;
        return id;
      },
      async remove(id) { tabs.delete(id); },
    },
    tabGroups: {
      async get(id) { const group = groups.get(id); if (!group) throw new Error("missing"); return { ...group }; },
      async update(id, data) { Object.assign(groups.get(id), data); },
    },
    windows: { async getLastFocused() { return { id: 7, type: "normal", incognito: false }; } },
  };
  const context = { chrome: api };
  context.globalThis = context;
  vm.runInNewContext(fs.readFileSync(path.join(__dirname, "ownership.js"), "utf8"), context);
  return { owner: context.__harnessOwnership, tabs };
}

test("a conversation can control only its explicit pages", async () => {
  const { owner } = fixture();
  await owner.register("session-a");
  await owner.register("session-b");
  const claimed = await owner.shareActive("session-a");
  assert.equal(claimed.id, 4);
  assert.equal((await owner.ownTab("session-a", 4)).url, "https://user.test/");
  await assert.rejects(owner.ownTab("session-b", 4), /does not belong/);
  assert.equal((await owner.tabs("session-a")).length, 1);
  assert.equal((await owner.tabs("session-b")).length, 0);
  await assert.rejects(owner.shareActive("session-b"), /another harness conversation/);
});

test("closing is limited to secondary tabs; shared pages and the group anchor stay open", async () => {
  const { owner, tabs } = fixture();
  await owner.register("session-a");
  const claimed = await owner.shareActive("session-a");
  // The first private tab becomes the session's retained group anchor: navigated,
  // but never closed by the conversation.
  const anchor = await owner.newTab("session-a");
  tabs.get(anchor.id).url = "https://agent.test/";
  tabs.get(anchor.id).title = "Agent page";
  await assert.rejects(owner.closeTab("session-a", anchor.id), /secondary tab/);
  // A second one is a secondary tab the conversation may close.
  const secondary = await owner.newTab("session-a");
  tabs.get(secondary.id).url = "https://agent.test/";
  await owner.closeTab("session-a", secondary.id);
  assert.equal(tabs.has(secondary.id), false);
  await assert.rejects(owner.closeTab("session-a", claimed.id), /secondary tab/);
  await owner.release("session-a", claimed.id);
  await assert.rejects(owner.ownTab("session-a", claimed.id), /does not belong/);
  assert.equal(tabs.has(claimed.id), true);
});

test("a paused conversation cannot keep acting until the user resumes it", async () => {
  const { owner } = fixture();
  await owner.register("session-a");
  await owner.shareActive("session-a");
  await owner.pause("session-a", true);
  await assert.rejects(owner.tabs("session-a"), /paused/);
  await assert.rejects(owner.newTab("session-a"), /paused/);
  await owner.pause("session-a", false);
  assert.equal((await owner.ownTab("session-a", 4)).id, 4);
});
