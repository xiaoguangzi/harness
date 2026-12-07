// Page-level helpers for the extension's classic service worker. background.js
// imports this file after defining inPage(); keep the page implementation in
// page.js so refs remain in the page's isolated world.
(() => {
  if (globalThis.chromePage) return;

  function guardFor(tabId, beforeDispatch) {
    if (typeof beforeDispatch !== "function") return async () => {};
    return async () => {
      await beforeDispatch(tabId);
    };
  }

  async function invoke(tabId, method, params, beforeDispatch) {
    if (!Number.isInteger(tabId)) throw new Error("`tab` must be a tab id, as chrome_tabs lists them.");
    if (typeof inPage !== "function") throw new Error("The Chrome page bridge is not ready.");
    const guard = guardFor(tabId, beforeDispatch);
    if (method === "driverLocate" || method === "driverFill") {
      // The separate check waits for stable geometry; the final page operation
      // resolves the element and synchronously rechecks it after the tab guard.
      await inPage(tabId, "driverCheck", params);
      await guard();
    }
    return inPage(tabId, method, params);
  }

  globalThis.chromePage = Object.freeze({
    read(tabId, params = {}) {
      return invoke(tabId, "driverRead", params);
    },
    locate(tabId, params = {}, beforeDispatch) {
      return invoke(tabId, "driverLocate", params, beforeDispatch);
    },
    fill(tabId, params = {}, beforeDispatch) {
      return invoke(tabId, "driverFill", params, beforeDispatch);
    },
    wait(tabId, params = {}) {
      return invoke(tabId, "driverWait", params);
    },
  });
})();
