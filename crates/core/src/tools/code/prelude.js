// What scripts see, built on what the engine puts on the global object, which
// this then hides: `__send` (starts a tool call), `__print`, `__timer` (asks to
// be called back) and `__tools`.
(() => {
  const take = (name) => {
    const value = globalThis[name];
    delete globalThis[name];
    return value;
  };
  const send = take("__send"), write = take("__print"), timer = take("__timer"), listed = take("__tools");
  const fixed = (name, value) => Object.defineProperty(globalThis, name, { value, enumerable: false });
  // What scripts are told of. One may use such a name for a variable of its
  // own (`const view = ...`, which would silently keep the old value were it
  // read-only); the next script has the original back.
  const shared = new Map();
  const share = (name, value) => { shared.set(name, value); };
  const restore = () => {
    for (const [name, value] of shared)
      Object.defineProperty(globalThis, name, { value, enumerable: false, writable: true, configurable: true });
  };

  // Calls and timers under way, by id. A new script forgets an earlier one's.
  let pending = new Map();
  let timers = new Map();
  fixed("__forget", () => { pending = new Map(); timers = new Map(); restore(); });

  // --- Tool calls ---

  fixed("__settle", (id, ok, text, json) => {
    const call = pending.get(id);
    if (!call) return;
    pending.delete(id);
    const value = json === undefined ? undefined : JSON.parse(json);
    if (ok) return call.resolve({ text, value });
    // What a failed command printed and its exit code, for `catch`.
    call.reject(Object.assign(new Error(text), value?.exitCode === undefined ? {} : value));
  });
  const call = (name, input, selection = []) => new Promise((resolve, reject) => {
    const id = send(name, JSON.stringify(input === undefined ? {} : input), JSON.stringify(selection));
    pending.set(id, { resolve, reject });
  });

  const names = new Set(listed.map((tool) => tool.name));
  const table = {};
  for (const name of names) {
    table[name] = async (input) => {
      const { text, value } = await call(name, input);
      return value === undefined ? text : value;
    };
  }
  // A command's text; `$` gives its streams and exit code apart. The note a
  // silent command gets is for the model: a script tests for "".
  if (names.has("bash")) {
    table.bash = async (input) => {
      const { text, value } = await call("bash", input);
      return value && !value.stdout && !value.stderr ? "" : text;
    };
  }
  // Positional forms, made into named arguments before the call, so that
  // permissions, hooks and schemas only ever see those.
  const positional = (name, convert) => {
    if (!names.has(name)) return;
    const invoke = table[name];
    table[name] = (input, ...rest) => invoke(typeof input === "string" ? convert(input, ...rest) : input);
  };
  positional("read", (path, offset, limit) => ({ path, offset, limit }));
  positional("glob", (pattern, path, head_limit) => ({ pattern, path, head_limit }));
  positional("grep", (pattern, path, options) => ({ pattern, path, ...options }));
  positional("bash", (command, options) => ({ command, ...options }));
  positional("edit", (path, old_string, new_string, options) => ({ path, old_string, new_string, ...options }));
  positional("write", (path, content) => ({ path, content }));
  positional("deepseek_search", (query, options) =>
    typeof options === "number" ? { query, count: options } : { query, ...options });
  positional("deepseek_fetch", (url) => ({ url }));
  positional("web_fetch", (url) => ({ url }));
  if (names.has("wait_tasks")) {
    const invoke = table.wait_tasks;
    table.wait_tasks = (input) => invoke(Array.isArray(input) ? { task_ids: input } : input);
  }

  // --- Helpers ---

  class ShellResult {
    constructor({ stdout = "", stderr = "", exitCode = 0 }) {
      Object.assign(this, { stdout, stderr, exitCode, ok: exitCode === 0 });
    }
    toString() { return this.stdout; }
  }
  if (names.has("bash")) {
    // The quote a command's text leaves open, for what comes after it.
    const openQuote = (text) => {
      let open = "";
      for (let i = 0; i < text.length; i++) {
        const c = text[i];
        if (open === "'") { if (c === "'") open = ""; }
        else if (c === "\\") i++;
        else if (open) { if (c === '"') open = ""; }
        else if (c === "'" || c === '"') open = c;
      }
      return open;
    };
    // A value as one word (an array as several), whatever is in it, also
    // where the command already has quotes around it.
    const quote = (value, open) => {
      if (Array.isArray(value)) return value.map((v) => quote(v, open)).join(" ");
      if (value instanceof ShellResult) value = value.stdout.trimEnd();
      if (value === undefined || value === null || (typeof value === "object" && !(value instanceof String)))
        throw new TypeError(`$ cannot put ${value === null ? "null" : typeof value} in a command; pass a string, a number or an array of them`);
      value = String(value);
      if (open === '"') return value.replace(/[\\"$`]/g, "\\$&");
      // Plain words stay as they are, as permission rules are written.
      if (!open && /^[\w@%+:,./-]+$/.test(value)) return value;
      value = value.replaceAll("'", "'\\''");
      return open ? value : "'" + value + "'";
    };
    // The command starts once the options chained on it are known.
    class Command {
      #options = {};
      #nothrow = false;
      #result;
      constructor(command) {
        this.#result = Promise.resolve().then(async () => {
          try {
            const { text, value } = await call("bash", { command, ...this.#options });
            return new ShellResult(value ?? { stdout: text });
          } catch (error) {
            // Only an exit code is the command's own answer: a call that was
            // denied or timed out never gave one.
            if (this.#nothrow && error.exitCode !== undefined) return new ShellResult(error);
            throw error;
          }
        });
      }
      nothrow() { this.#nothrow = true; return this; }
      quiet() { return this; }
      timeout(timeout_ms) { this.#options.timeout_ms = timeout_ms; return this; }
      then(resolve, reject) { return this.#result.then(resolve, reject); }
      catch(reject) { return this.#result.catch(reject); }
      finally(done) { return this.#result.finally(done); }
      text() { return this.#result.then((r) => r.stdout); }
      json() { return this.#result.then((r) => JSON.parse(r.stdout)); }
      lines() { return this.#result.then((r) => r.stdout.split("\n").filter((line, i, all) => line || i < all.length - 1)); }
    }
    share("$", (strings, ...values) => {
      if (!strings || !strings.raw) return new Command(String(strings));
      // The text as written, but for the two escapes a template itself needs.
      const parts = strings.raw.map((part) => part.replace(/\\(`|\$\{)/g, "$1"));
      return new Command(parts.reduce((all, part, i) => all + quote(values[i - 1], openQuote(all)) + part));
    });
    share("bash", table.bash);
  }
  if (names.has("read")) {
    const view = (path, offset = 1, limit = 200) =>
      table.read(typeof path === "string" ? { path, offset, limit } : { limit: 200, ...path });
    share("view", view);
    // A missing file should not discard the other reads.
    share("views", async (items) => {
      if (!Array.isArray(items)) throw new TypeError("views expects an array of paths or [path, offset, limit]");
      const parts = await Promise.all(items.map(async (item) => {
        const [path, offset, limit] = Array.isArray(item) ? item : [item];
        const label = typeof path === "string" ? path : path?.path;
        try { return label + ":\n" + await view(path, offset, limit); }
        catch (error) { return label + ": " + error; }
      }));
      return Object.defineProperty(parts, "toString", { value: () => parts.join("\n\n") });
    });
  }
  if (names.has("glob")) share("glob", (pattern, path = ".", head_limit = 100) =>
    table.glob(typeof pattern === "string" ? { pattern, path, head_limit } : { head_limit: 100, ...pattern }));
  if (names.has("grep")) share("search", async (pattern, path = ".", context = 2, head_limit = 80) => {
    const options = typeof pattern === "object" ? pattern
      : typeof path === "object" ? { pattern, ...path }
      : typeof context === "object" ? { pattern, path, ...context }
      : { pattern, path, context, head_limit };
    return await table.grep({ context: 2, head_limit: 80, ...options, output_mode: "content" }) || "No matches found";
  });

  // `tools.X` also takes a name in another tool's spelling (`WebFetch`), and
  // an MCP tool's with what an identifier cannot hold replaced.
  const spelled = new Map(listed.map((tool) => [tool.identifier, tool.name]));
  const snake = (name) => name.replace(/([a-z])([A-Z])/g, "$1_$2").toLowerCase();
  // Select attachments by their 1-based position without putting base64 in JS.
  share("showMedia", async (name, input, indices = null) => {
    name = spelled.get(name) ?? name;
    if (!names.has(name)) throw new TypeError("unknown tool " + name);
    if (indices !== null && (!Array.isArray(indices) || indices.some(n => !Number.isSafeInteger(n) || n < 1)))
      throw new TypeError("showMedia indices must be positive integers");
    const { text, value } = await call(name, input, indices);
    return value === undefined ? text : value;
  });
  share("tools", new Proxy(Object.freeze(table), {
    get(target, name) {
      if (typeof name !== "string" || Object.hasOwn(target, name)) return target[name];
      if (name === "then" || name === "toJSON") return undefined;
      const known = [spelled.get(name), snake(name)].find((n) => n && Object.hasOwn(target, n));
      if (known) return target[known];
      if (["view", "views", "search"].includes(name) && shared.has(name)) return shared.get(name);
      throw new TypeError(`no tool named ${name}; there are ${[...names].join(", ")}`);
    },
  }));
  share("ALL_TOOLS", Object.freeze(listed.map(({ identifier, ...tool }) => Object.freeze(tool))));

  // --- Timers ---

  let nextTimer = 0;
  share("setTimeout", (callback, ms = 0, ...args) => {
    const id = ++nextTimer;
    timers.set(id, () => callback(...args));
    timer(id, Math.max(0, Number(ms) || 0));
    return id;
  });
  share("clearTimeout", (id) => { timers.delete(id); });
  fixed("__fire", (id) => {
    const callback = timers.get(id);
    timers.delete(id);
    callback?.();
  });
  share("sleep", (ms) => new Promise((resolve) => shared.get("setTimeout")(resolve, ms)));

  // --- Output ---

  const thenable = (value) => value !== null && typeof value === "object" && typeof value.then === "function";
  // Whether text of several lines is somewhere inside, which JSON would turn
  // into one long line of escapes.
  const holdsText = (value, depth = 0) => typeof value === "string" ? value.includes("\n")
    : depth < 4 && value !== null && typeof value === "object" && Object.values(value).some((v) => holdsText(v, depth + 1));
  const show = (value, depth = 0) => {
    if (typeof value === "string") return value;
    if (value === null || typeof value !== "object") return String(value);
    // Printed as `{}` these would look like an empty result.
    if (thenable(value)) return "[a promise: `await` it to see its value]";
    if (value instanceof Error) return String(value);
    if (value instanceof ShellResult) {
      const stderr = value.stderr && "[stderr]\n" + value.stderr;
      return [value.stdout, stderr, value.ok ? "" : `[exit code ${value.exitCode}]`].filter(Boolean).join("\n") || "(no output)";
    }
    if (value instanceof Map) return show(Object.fromEntries(value), depth);
    if (value instanceof Set) return show([...value], depth);
    if (depth < 4 && holdsText(value)) {
      return Array.isArray(value)
        ? value.map((v) => show(v, depth + 1)).join("\n\n")
        : Object.entries(value).map(([k, v]) => `${k}:${holdsText(v) ? "\n" : " "}${show(v, depth + 1)}`).join("\n");
    }
    try {
      const line = JSON.stringify(value);
      return line === undefined ? String(value) : line.length <= 120 ? line : JSON.stringify(value, null, 1);
    } catch { return String(value); }
  };
  // Cutting a string can halve a character, which no UTF-8 text can hold.
  const text = (value) => show(value).toWellFormed();
  const print = (...values) => write(values.map(text).join(" "));
  share("print", print);
  share("console", Object.freeze({ log: print, info: print, warn: print, error: print, debug: print }));
  // The text of a script's last value, its promises awaited, also those it
  // holds: `({ tests: $`./run-tests` })`.
  fixed("__finish", async (value) => {
    value = await value;
    if (Array.isArray(value) && value.some(thenable)) value = await Promise.all(value);
    else if (value && Object.getPrototypeOf(value) === Object.prototype && Object.values(value).some(thenable))
      value = Object.fromEntries(await Promise.all(Object.entries(value).map(async ([k, v]) => [k, await v])));
    return value === undefined ? "" : text(value);
  });
  restore();
})();
