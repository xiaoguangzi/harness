const byId = (name) => document.getElementById(name);
const status = byId("status");

function node(tag, text, className) {
  const el = document.createElement(tag);
  if (text != null) el.textContent = text;
  if (className) el.className = className;
  return el;
}

async function message(type, values = {}) {
  const reply = await chrome.runtime.sendMessage({ type, ...values });
  if (!reply?.ok) throw new Error(reply?.error || "扩展没有响应；请在 chrome://extensions 重新加载它。");
  return reply.result;
}

async function run(statusText, fn) {
  status.textContent = statusText;
  try {
    await fn();
    await refresh();
  } catch (error) {
    status.textContent = error.message || String(error);
  }
}

function button(label, action, className) {
  const el = node("button", label, className);
  el.type = "button";
  el.addEventListener("click", action);
  return el;
}

function sessionCard(session) {
  const card = node("article");
  const heading = node("div", `对话 ${session.session}`);
  const state = node("span", session.paused ? "已暂停" : "已连接", "muted");
  const head = node("div", null, "row");
  head.append(heading, state);
  card.append(head);

  const shared = button("共享此 Chrome 窗口中的当前标签页", () => run("正在共享当前标签页…", async () => {
    const tab = await message("harness.shareActive", { session: session.session });
    status.textContent = `已共享标签页：${tab.title}\n${tab.url}`;
  }), "primary");
  shared.disabled = session.paused;
  const toggler = button(session.paused ? "恢复此对话的浏览器访问" : "暂停此对话的浏览器访问", () => run("正在更新浏览器权限…", async () => {
    await message(session.paused ? "harness.resume" : "harness.pause", { session: session.session });
  }));
  card.append(node("div", null, "row"));
  card.lastChild.append(shared, toggler);

  const tabs = node("div", null, "tabs");
  for (const tab of session.tabs || []) {
    const entry = node("div", null, "tab");
    const title = node("div", tab.title, "title");
    const url = node("div", tab.url, "url");
    entry.append(title, url);
    if (!tab.owned) {
      entry.append(button("取消共享", () => run("正在取消共享…", async () => {
        await message("harness.release", { session: session.session, tab: tab.id });
      }), "danger"));
    }
    tabs.append(entry);
  }
  if (!tabs.childElementCount) tabs.append(node("div", "还没有共享的标签页。" , "muted"));
  card.append(tabs);
  return card;
}

async function refresh() {
  try {
    const state = await message("harness.uiState");
    byId("sessions").replaceChildren(...(state.sessions || []).map(sessionCard));
    if (!(state.sessions || []).length) {
      byId("sessions").replaceChildren(node("p", "在已启用 Chrome 的 harness 对话中运行 /chrome，然后回来共享要用的标签页。", "muted"));
    }
    status.textContent = state.connected ? "已连接 harness" : "等待 harness 连接。需要诊断或选浏览器时，在对话中运行 /chrome。";
  } catch (error) {
    status.textContent = error.message || String(error);
  }
}

byId("refresh").addEventListener("click", refresh);
void refresh();
