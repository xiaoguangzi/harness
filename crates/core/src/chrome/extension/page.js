// What the harness extension runs inside a page, in the extension's isolated
// world: reading the page as a tree of elements with refs, finding where an
// element is, and filling in form fields. Injected on first use; nothing is
// added to the page's own DOM or scripts.
(() => {
  if (globalThis.__harness) return;

  // "ref_<document id>7" -> WeakRef(element), and back. They last as long
  // as the document, with a fresh namespace after each navigation.
  const refs = new Map();
  const ids = new WeakMap();
  const nonce = new Uint32Array(4);
  crypto.getRandomValues(nonce);
  const letters = Array.from(nonce, (part) => part.toString(36)).join("");
  let next = 1;

  function refOf(el) {
    let ref = ids.get(el);
    if (!ref) {
      ref = `ref_${letters}${next++}`;
      ids.set(el, ref);
      refs.set(ref, new WeakRef(el));
    }
    return ref;
  }

  function currentDocument(doc) {
    let current = doc;
    const seen = new Set();
    while (current && !seen.has(current)) {
      seen.add(current);
      const win = current.defaultView;
      if (!win) return false;
      if (current === document) return true;
      let frame;
      try {
        frame = win.frameElement;
        if (!frame || !frame.isConnected || frame.contentDocument !== current) return false;
        current = frame.ownerDocument;
      } catch (_) {
        return false;
      }
    }
    return false;
  }

  function byRef(ref) {
    const el = refs.get(ref)?.deref();
    if (!el || !el.isConnected || !currentDocument(el.ownerDocument)) {
      throw new Error(`${ref} is not on the page (any more): read the page again with chrome_read_page for current refs.`);
    }
    return el;
  }

  const SKIPPED = new Set(["script", "style", "noscript", "template", "head", "meta", "link", "title", "br", "wbr"]);
  const TAG_ROLES = {
    a: "link", button: "button", select: "combobox", textarea: "textbox", img: "image", svg: "image", nav: "navigation",
    main: "main", header: "banner", footer: "contentinfo", aside: "complementary", form: "form", table: "table", tr: "row",
    td: "cell", th: "columnheader", ul: "list", ol: "list", li: "listitem", dialog: "dialog", summary: "button",
    iframe: "iframe", video: "video", audio: "audio", article: "article", section: "region", label: "label",
    p: "paragraph", progress: "progressbar", fieldset: "group", legend: "legend", canvas: "canvas",
    h1: "heading", h2: "heading", h3: "heading", h4: "heading", h5: "heading", h6: "heading",
  };
  const INPUT_ROLES = {
    checkbox: "checkbox", radio: "radio", button: "button", submit: "button", reset: "button", image: "button",
    range: "slider", search: "searchbox", number: "spinbutton", file: "file-input",
  };
  const INTERACTIVE_ROLES = new Set([
    "button", "link", "checkbox", "radio", "tab", "menuitem", "menuitemcheckbox", "menuitemradio", "option", "switch",
    "textbox", "searchbox", "combobox", "slider", "spinbutton", "treeitem", "gridcell",
  ]);
  // Listed in the whole tree even without text of their own.
  const STRUCTURAL = new Set([
    "heading", "image", "navigation", "main", "banner", "contentinfo", "complementary", "form", "table", "dialog",
    "iframe", "video", "audio", "article", "canvas", "alert", "status", "tablist", "menu", "listbox", "tree", "grid",
  ]);
  // Named by their whole text, which then stands for what is in them.
  const NAMED_BY_TEXT = new Set(["heading", "link", "button", "tab", "menuitem", "option", "label", "legend", "cell", "columnheader"]);

  function squeeze(text, max = 120) {
    const s = (text || "").replace(/\s+/g, " ").trim();
    return s.length > max ? s.slice(0, max - 1) + "…" : s;
  }

  function roleOf(el) {
    const explicit = el.getAttribute("role");
    if (explicit) return explicit.trim().split(/\s+/)[0];
    const tag = el.localName;
    if (tag === "input") return INPUT_ROLES[(el.type || "text").toLowerCase()] || "textbox";
    if (tag === "a") return el.hasAttribute("href") ? "link" : "generic";
    if (!TAG_ROLES[tag] && el.isContentEditable && !(el.parentElement && el.parentElement.isContentEditable)) return "textbox";
    return TAG_ROLES[tag] || "generic";
  }

  function styleOf(el) {
    return el.ownerDocument.defaultView.getComputedStyle(el);
  }

  function isInteractive(el) {
    const tag = el.localName;
    if (tag === "a") return el.hasAttribute("href");
    if (tag === "input") return el.type !== "hidden";
    if (tag === "button" || tag === "select" || tag === "textarea" || tag === "summary") return true;
    if (el.isContentEditable) return !el.parentElement || !el.parentElement.isContentEditable;
    const role = el.getAttribute("role");
    if (role && INTERACTIVE_ROLES.has(role.trim().split(/\s+/)[0])) return true;
    if (el.hasAttribute("onclick") || (el.hasAttribute("tabindex") && el.tabIndex >= 0)) return true;
    // A click handler added by script shows only in the cursor, which
    // descendants inherit: the outermost element with it is the target.
    if (styleOf(el).cursor === "pointer") {
      const parent = el.parentElement;
      return !parent || styleOf(parent).cursor !== "pointer";
    }
    return false;
  }

  function isVisible(el) {
    if (el.checkVisibility && el.checkVisibility({ visibilityProperty: true, checkVisibilityCSS: true })) return true;
    // display:contents has no box of its own, yet its children show.
    const style = styleOf(el);
    if (style.display === "contents") return true;
    return !el.checkVisibility && style.display !== "none" && style.visibility !== "hidden";
  }

  /// The elements under `el` as the page shows them: through open shadow
  /// roots, slots and same-origin frames.
  function childrenOf(el) {
    if (el.localName === "slot") {
      const assigned = el.assignedElements();
      if (assigned.length) return assigned;
    }
    if (el.localName === "iframe" || el.localName === "frame") {
      try {
        const body = el.contentDocument && el.contentDocument.body;
        return body ? [body] : [];
      } catch (_) {
        return [];
      }
    }
    return Array.from((el.shadowRoot || el).children);
  }

  function ownText(el) {
    let text = "";
    for (const node of el.childNodes) {
      if (node.nodeType === Node.TEXT_NODE) text += node.nodeValue;
    }
    return squeeze(text, 300);
  }

  function labelOf(el) {
    const aria = el.getAttribute("aria-label");
    if (aria && aria.trim()) return aria;
    const by = el.getAttribute("aria-labelledby");
    if (by) {
      const root = el.getRootNode();
      const text = by.split(/\s+/).map((id) => root.getElementById?.(id)?.textContent || "").join(" ");
      if (text.trim()) return text;
    }
    const tag = el.localName;
    if (tag === "img" || (tag === "input" && el.type === "image")) return el.alt || el.title || "";
    if (tag === "input" || tag === "select" || tag === "textarea") {
      if (el.labels && el.labels.length) return el.labels[0].textContent;
      if (tag === "input" && ["button", "submit", "reset"].includes(el.type)) return el.value || el.type;
      return el.placeholder || el.title || el.getAttribute("name") || "";
    }
    if (tag === "svg") return el.querySelector("title")?.textContent || "";
    return "";
  }

  function quote(text) {
    return JSON.stringify(text);
  }

  function normalized(text) {
    return String(text || "").replace(/\s+/g, " ").trim();
  }

  function accessibleName(el) {
    return squeeze(labelOf(el) || el.innerText || el.textContent || el.title || "", 300);
  }

  function elementsInTree() {
    const found = [];
    const seen = new Set();
    const visit = (parent) => {
      if (!parent || seen.has(parent)) return;
      seen.add(parent);
      for (const el of childrenOf(parent)) {
        if (SKIPPED.has(el.localName)) continue;
        found.push(el);
        visit(el);
      }
    };
    if (document.body) visit(document.body);
    return found;
  }

  function inaccessibleFrame() {
    for (const el of elementsInTree()) {
      if (el.localName !== "iframe" && el.localName !== "frame") continue;
      try {
        if (!el.contentDocument || !el.contentDocument.documentElement) return el;
        // Reading the child's URL proves same-origin access before its body is used.
        void el.contentDocument.location.href;
      } catch (_) {
        return el;
      }
    }
    return null;
  }

  function locatorMatches(el, locator) {
    if (locator.role && roleOf(el) !== locator.role) return false;
    if (locator.name !== undefined && normalized(accessibleName(el)) !== normalized(locator.name)) return false;
    return true;
  }

  function resolveLocator(locator, options = {}) {
    if (!locator || typeof locator !== "object" || Array.isArray(locator)) throw new Error("`locator` must be {role?, name?}.");
    const role = locator.role;
    const name = locator.name;
    if ((role !== undefined && (typeof role !== "string" || !role.trim())) || (name !== undefined && typeof name !== "string")) {
      throw new Error("`locator.role` and `locator.name` must be non-empty role and string name values.");
    }
    if (role === undefined && name === undefined) throw new Error("`locator` needs `role`, `name`, or both.");
    const query = { ...(role === undefined ? {} : { role: role.trim() }), ...(name === undefined ? {} : { name }) };
    const matches = elementsInTree().filter((el) => locatorMatches(el, query) && (options.includeHidden || isVisible(el)));
    if (matches.length > 1) {
      throw new Error(`The exact locator ${JSON.stringify(query)} matched ${matches.length} elements; make it more specific. No action was taken.`);
    }
    const frame = inaccessibleFrame();
    if (frame) throw new Error(`Cannot prove the exact locator ${JSON.stringify(query)} unique: frame ${frame.title ? quote(frame.title) : "<iframe>"} is cross-origin or inaccessible, so its elements cannot be inspected.`);
    if (!matches.length) return null;
    return matches[0];
  }

  function selectElement(params, options = {}) {
    const hasRef = typeof params.ref === "string" && Boolean(params.ref);
    const hasLocator = params.locator !== undefined && params.locator !== null;
    if (hasRef === hasLocator) throw new Error("Give exactly one of `ref` or `locator`.");
    return hasRef ? byRef(params.ref) : resolveLocator(params.locator, options);
  }

  function described(el) {
    return describe(el, accessibleName(el));
  }

  /// One line for `el`: its role, name, ref and state. `name` is the name
  /// the caller found for it already, which may be none.
  function describe(el, name) {
    const tag = el.localName;
    let role = roleOf(el);
    let label = squeeze(name ?? labelOf(el));
    // Only a click handler makes it something to act on (a custom
    // dropdown's options, say), which its role does not tell.
    let clickable = false;
    if (name === undefined) {
      if (!label && tag !== "input" && tag !== "select" && tag !== "textarea") label = squeeze(el.innerText || el.title || "");
      if (!INTERACTIVE_ROLES.has(role) && role !== "file-input" && isInteractive(el, getComputedStyle(el))) {
        if (role === "generic") role = "clickable";
        else clickable = true;
      }
    }
    let line = role;
    if (label) line += ` ${quote(label)}`;
    line += ` [${refOf(el)}]`;
    if (clickable) line += " clickable";
    if (role === "heading" && /^h[1-6]$/.test(tag)) line += ` level=${tag[1]}`;
    if (tag === "a" && el.hasAttribute("href")) line += ` href=${quote(squeeze(el.getAttribute("href"), 150))}`;
    if (tag === "input") {
      const type = (el.type || "text").toLowerCase();
      if (!["text", "checkbox", "radio", "button", "submit", "reset"].includes(type)) line += ` type=${type}`;
      if (type === "checkbox" || type === "radio") line += el.checked ? " checked" : " unchecked";
      else if (type === "password") line += el.value ? " value=(hidden)" : "";
      else if (!["button", "submit", "reset", "image", "file"].includes(type) && el.value) line += ` value=${quote(squeeze(el.value))}`;
      if (el.placeholder && squeeze(el.placeholder) !== label) line += ` placeholder=${quote(squeeze(el.placeholder))}`;
    } else if (tag === "textarea") {
      if (el.value) line += ` value=${quote(squeeze(el.value))}`;
    } else if (tag === "select") {
      const chosen = Array.from(el.selectedOptions).map((o) => squeeze(o.textContent, 60));
      line += ` value=${quote(chosen.join(", "))}`;
      const options = Array.from(el.options).slice(0, 30).map((o) => squeeze(o.textContent, 60));
      line += ` options=${JSON.stringify(options)}${el.options.length > 30 ? ` (+${el.options.length - 30} more)` : ""}`;
    } else if (el.isContentEditable) {
      const text = squeeze(el.innerText);
      line += text && text !== label ? ` value=${quote(text)}` : "";
    }
    const state = (attr) => el.getAttribute(`aria-${attr}`);
    if (tag !== "input" && state("checked")) line += state("checked") === "true" ? " checked" : " unchecked";
    if (state("expanded")) line += state("expanded") === "true" ? " expanded" : " collapsed";
    if (state("selected") === "true" || state("current") === "page" || state("current") === "true") line += " selected";
    if (el.disabled || state("disabled") === "true") line += " disabled";
    return line;
  }

  function header() {
    const doc = document.documentElement;
    return [
      `Page: ${document.title}`,
      `URL: ${location.href}`,
      `Viewport ${innerWidth}x${innerHeight}, scrolled to (${Math.round(scrollX)}, ${Math.round(scrollY)}) of a ${doc.scrollWidth}x${doc.scrollHeight} page`,
    ];
  }

  // Characters only the page's own font gives a look to.
  const PRIVATE_USE = "\\u{E000}-\\u{F8FF}\\u{F0000}-\\u{FFFFD}\\u{100000}-\\u{10FFFD}";
  // Several together, or beside digits, as a site that scrambles its numbers
  // writes them; an icon font's glyph stands alone.
  const SCRAMBLED = new RegExp(`[${PRIVATE_USE}](?=[${PRIVATE_USE}\\d.,\\-~/])|[\\d.,\\-~/](?=[${PRIVATE_USE}])`, "u");

  /// A line for the end of what `read` gives, if the page draws text with a font of its own.
  function scrambledNote(text) {
    if (!SCRAMBLED.test(text)) return "";
    const count = text.match(new RegExp(`[${PRIVATE_USE}]`, "gu")).length;
    return (
      `\n\nNote: ${count} characters above are private-use code points, which only the page's own font draws: ` +
      `text it scrambles on purpose (often prices or numbers), or icons. What they show is in a chrome_screenshot, ` +
      `or plain in the data the page loads (its own requests, through chrome_javascript).`
    );
  }

  function read(format, ref, query) {
    if (format === "text") {
      const root = ref ? byRef(ref) : document.body;
      const text = root ? root.innerText : "";
      return `${header().slice(0, 2).join("\n")}\n\n${text}${scrambledNote(text)}`;
    }
    const all = format === "all";
    const lines = [];
    // `covered`: an ancestor's line already gives this text.
    const walk = (parent, depth, covered) => {
      for (const el of childrenOf(parent)) {
        const tag = el.localName;
        if (SKIPPED.has(tag)) continue;
        if (!isVisible(el)) continue;
        const role = roleOf(el);
        let line = null;
        let covers = covered;
        if (isInteractive(el)) {
          line = describe(el);
          covers = true;
        } else if (all && !covered) {
          if (tag === "label" && el.control) {
            // The field it labels carries its text.
          } else if (NAMED_BY_TEXT.has(role)) {
            const name = squeeze(labelOf(el) || el.innerText, 300);
            if (name) {
              line = describe(el, name);
              covers = true;
            }
          } else {
            const own = ownText(el);
            if (STRUCTURAL.has(role)) line = describe(el, squeeze(labelOf(el)) || own);
            else if (own) line = `${role === "generic" ? "text" : role} ${quote(own)}`;
          }
        }
        if (line) lines.push("  ".repeat(depth) + line);
        if (tag === "select" || tag === "svg") continue;
        walk(el, depth + (line ? 1 : 0), covers);
      }
    };
    if (ref) {
      const root = byRef(ref);
      lines.push(describe(root));
      walk(root, 1, false);
    } else if (document.body) {
      walk(document.body, 0, false);
    }
    let shown = lines;
    let found = `${lines.length} ${all ? "elements" : "interactive elements"}`;
    if (query) {
      // `a|b`: either.
      const lower = query.toLowerCase();
      const parts = lower.split("|").map((part) => part.trim()).filter(Boolean);
      const needles = parts.length ? parts : [lower];
      shown = lines.filter((line) => needles.some((needle) => line.toLowerCase().includes(needle))).map((line) => line.trim());
      found = `${shown.length} of ${lines.length} ${all ? "elements" : "interactive elements"} match ${quote(query)}`;
    }
    const body = shown.join("\n");
    return [...header(), found + (shown.length ? ":" : "."), ...shown].join("\n") + scrambledNote(body);
  }

  function framePath(el) {
    const frames = [];
    let win = el.ownerDocument.defaultView;
    while (win && win !== window) {
      let frame;
      try {
        frame = win.frameElement;
        if (!frame || !frame.isConnected) throw new Error("The frame navigated or was removed.");
        // Accessing these values fails closed if a frame became inaccessible.
        void frame.contentDocument.location.href;
      } catch (_) {
        throw new Error("The element's frame is no longer accessible; read the page again for current refs.");
      }
      // Start at the element's innermost frame and walk outward, which is also
      // the order needed to translate coordinates and verify each parent hit.
      frames.push(frame);
      win = frame.ownerDocument.defaultView;
    }
    if (win !== window) throw new Error("The element is not in this tab's current frame tree.");
    return frames;
  }

  function composedContains(parent, child) {
    let node = child;
    while (node) {
      if (node === parent) return true;
      if (node.parentElement) node = node.parentElement;
      else {
        const root = node.getRootNode?.();
        node = root && root.host ? root.host : null;
      }
    }
    return false;
  }

  function framePointInParent(frame, x, y) {
    const rect = frame.getBoundingClientRect();
    const scaleX = frame.offsetWidth ? rect.width / frame.offsetWidth : 1;
    const scaleY = frame.offsetHeight ? rect.height / frame.offsetHeight : 1;
    return {
      x: rect.left + (frame.clientLeft + x) * scaleX,
      y: rect.top + (frame.clientTop + y) * scaleY,
    };
  }

  function deepHit(doc, x, y) {
    let hit = doc.elementFromPoint(x, y);
    for (let count = 0; hit && count < 20; count++) {
      const root = hit.shadowRoot;
      const inner = root && root.elementFromPoint(x, y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    return hit;
  }

  function hitTarget(el, point) {
    const frames = framePath(el);
    const rect = el.getBoundingClientRect();
    let x = point.x;
    let y = point.y;
    let doc = el.ownerDocument;
    let hit = deepHit(doc, x, y);
    if (hit !== el && !composedContains(el, hit)) return { ok: false, hit };
    while (frames.length) {
      const frame = frames.shift();
      const parentPoint = framePointInParent(frame, x, y);
      x = parentPoint.x;
      y = parentPoint.y;
      doc = frame.ownerDocument;
      hit = deepHit(doc, x, y);
      if (hit !== frame && !composedContains(frame, hit)) return { ok: false, hit };
    }
    return { ok: true, x, y, width: rect.width, height: rect.height };
  }

  function renderedPoint(el) {
    const rect = el.getClientRects()[0] || el.getBoundingClientRect();
    if (!(rect.width > 0 && rect.height > 0)) return null;
    const view = el.ownerDocument.defaultView;
    const left = Math.max(0, rect.left);
    const right = Math.min(view.innerWidth, rect.right);
    const top = Math.max(0, rect.top);
    const bottom = Math.min(view.innerHeight, rect.bottom);
    if (!(right > left && bottom > top)) return null;
    return { x: left + (right - left) / 2, y: top + (bottom - top) / 2 };
  }

  function enabled(el) {
    if (el.disabled || el.getAttribute("aria-disabled") === "true") return false;
    try {
      return !el.matches(":disabled");
    } catch (_) {
      return true;
    }
  }

  function editable(el) {
    if (!enabled(el) || el.readOnly || el.getAttribute("aria-readonly") === "true") return false;
    if (el.isContentEditable) return true;
    if (el.localName === "textarea") return true;
    if (el.localName === "input") return !new Set(["button", "submit", "reset", "image", "file", "hidden"]).has((el.type || "text").toLowerCase());
    return el.localName === "select";
  }

  function actionability(el, forFill = false) {
    if (!el || !el.isConnected || !currentDocument(el.ownerDocument)) throw new Error("The element became stale; read the page again for current refs.");
    if (!isVisible(el)) throw new Error(`${described(el)} is not visible; no action was taken.`);
    if (!enabled(el)) throw new Error(`${described(el)} is disabled; no action was taken.`);
    if (forFill && !editable(el)) throw new Error(`${described(el)} is not an enabled editable form control; no value was changed.`);
    const point = renderedPoint(el);
    if (!point) throw new Error(`${described(el)} has no rendered geometry; no action was taken.`);
    return point;
  }

  async function waitFrame() {
    await Promise.race([
      new Promise((resolve) => requestAnimationFrame(() => resolve())),
      new Promise((resolve) => setTimeout(resolve, 80)),
    ]);
  }

  async function stablePoint(el, forFill = false) {
    el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    let point = actionability(el, forFill);
    let previous = null;
    let stable = 0;
    for (let i = 0; i < 6; i++) {
      await waitFrame();
      point = actionability(el, forFill);
      const signature = `${point.x.toFixed(2)}:${point.y.toFixed(2)}:${el.getBoundingClientRect().width.toFixed(2)}:${el.getBoundingClientRect().height.toFixed(2)}`;
      stable = signature === previous ? stable + 1 : 0;
      previous = signature;
      if (stable >= 1) return point;
    }
    throw new Error(`${described(el)} did not settle to stable geometry; no action was taken.`);
  }

  /// Where the middle of `el` is in the top window's viewport.
  function centre(el) {
    const rect = el.getClientRects()[0] || el.getBoundingClientRect();
    let x = rect.left + rect.width / 2;
    let y = rect.top + rect.height / 2;
    let win = el.ownerDocument.defaultView;
    while (win && win !== window && win.frameElement) {
      const frame = win.frameElement.getBoundingClientRect();
      x += frame.left + win.frameElement.clientLeft;
      y += frame.top + win.frameElement.clientTop;
      win = win.parent;
    }
    return { x, y, width: rect.width, height: rect.height };
  }

  /// Scrolls `ref` into view if it is not, and says where its middle is.
  function locate(ref) {
    const el = byRef(ref);
    let at = centre(el);
    if (at.x < 0 || at.y < 0 || at.x > innerWidth || at.y > innerHeight) {
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
      at = centre(el);
    }
    if (!at.width && !at.height) throw new Error(`${ref} takes no room on the page (it is hidden or collapsed), so it cannot be pointed at.`);
    const result = { x: at.x, y: at.y, description: describe(el) };
    if (el.ownerDocument === document) {
      const top = document.elementFromPoint(at.x, at.y);
      let hit = top;
      while (hit && hit.shadowRoot && hit.shadowRoot.elementFromPoint(at.x, at.y) && hit.shadowRoot.elementFromPoint(at.x, at.y) !== hit) {
        hit = hit.shadowRoot.elementFromPoint(at.x, at.y);
      }
      if (hit && hit !== el && !el.contains(hit) && !hit.contains(el) && !(el.shadowRoot && el.shadowRoot.contains(hit))) {
        result.covered = describe(hit);
      }
    }
    return result;
  }

  function fire(el, type) {
    const EventType = el.ownerDocument.defaultView.Event;
    el.dispatchEvent(new EventType(type, { bubbles: true, composed: true }));
  }

  function setValue(ref, value) {
    const el = byRef(ref);
    const tag = el.localName;
    el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    const point = actionability(el, true);
    const hit = hitTarget(el, point);
    if (!hit.ok) throw new Error(`${described(el)} is covered by ${hit.hit ? described(hit.hit) : "another element"}; no action was taken.`);
    if (tag === "select") {
      const wanted = Array.isArray(value) ? value.map(String) : [String(value)];
      const options = Array.from(el.options);
      const chosen = wanted.map((want) => {
        const option =
          options.find((o) => o.value === want || o.textContent.trim() === want) ||
          options.find((o) => o.textContent.trim().toLowerCase() === want.trim().toLowerCase());
        if (!option) {
          const known = options.slice(0, 30).map((o) => o.textContent.trim());
          throw new Error(`${ref} has no option ${quote(want)}; its options: ${JSON.stringify(known)}`);
        }
        return option;
      });
      if (chosen.length > 1 && !el.multiple) throw new Error(`${ref} takes one option, not ${chosen.length}.`);
      for (const option of options) option.selected = chosen.includes(option);
    } else if (tag === "input" && (el.type === "checkbox" || el.type === "radio")) {
      const want = value === true || value === "true" || value === "on" || value === 1;
      if (!want && value !== false && value !== "false" && value !== "off" && value !== 0) {
        throw new Error(`${ref} is a ${el.type}: give true or false.`);
      }
      // A click runs the page's handlers as the user's would.
      if (el.checked !== want) el.click();
      return describe(el);
    } else if (tag === "input" && el.type === "file") {
      throw new Error(`${ref} is a file input, which chrome_form_input cannot fill.`);
    } else if (tag === "input" || tag === "textarea") {
      el.focus();
      // The element's own setter: frameworks that wrap `value` then see the
      // change when the event arrives.
      const view = el.ownerDocument.defaultView;
      const proto = tag === "input" ? view.HTMLInputElement.prototype : view.HTMLTextAreaElement.prototype;
      Object.getOwnPropertyDescriptor(proto, "value").set.call(el, String(value));
    } else if (el.isContentEditable) {
      el.focus();
      const selection = el.ownerDocument.defaultView.getSelection();
      selection.selectAllChildren(el);
      el.ownerDocument.execCommand("insertText", false, String(value));
      return describe(el);
    } else {
      throw new Error(
        `${ref} is a ${roleOf(el)}, not a form field: click it with chrome_computer instead. ` +
          `For a custom dropdown, click it open, read the page again and click the option's ref.`,
      );
    }
    fire(el, "input");
    fire(el, "change");
    return describe(el);
  }

  function scrollBy(dx, dy) {
    window.scrollBy({ left: dx, top: dy, behavior: "instant" });
    return true;
  }

  async function waitFor(params) {
    const keys = ["ref", "locator", "text"].filter((key) => params[key] !== undefined && params[key] !== null);
    if (keys.length !== 1) throw new Error("Give exactly one of `ref`, `locator`, or `text`.");
    const state = params.state || "visible";
    if (state !== "visible" && state !== "hidden") throw new Error("`state` must be `visible` or `hidden`.");
    if (keys[0] === "text" && (typeof params.text !== "string" || !params.text)) throw new Error("`text` must be a non-empty string.");
    if (keys[0] === "locator") resolveLocator(params.locator, { includeHidden: true });
    const timeout = Number.isFinite(params.timeout_ms) ? Math.max(0, Math.min(30_000, params.timeout_ms)) : 5_000;
    const start = performance.now();
    const check = () => {
      if (keys[0] === "text") {
        const present = (document.body?.innerText || "").includes(params.text);
        return { done: state === "visible" ? present : !present, value: null };
      }
      let el = params.ref ? byRef(params.ref) : resolveLocator(params.locator, { includeHidden: true });
      if (!el) return { done: state === "hidden", value: null };
      if (!el.isConnected || !currentDocument(el.ownerDocument)) {
        if (params.ref) throw new Error(`${params.ref} is stale; read the page again for current refs.`);
        return { done: state === "hidden", value: null };
      }
      const visible = isVisible(el) && Boolean(renderedPoint(el));
      return { done: state === "visible" ? visible : !visible, value: el };
    };
    while (true) {
      const result = check();
      if (result.done) return result.value ? described(result.value) : `${state} condition met.`;
      const remaining = timeout - (performance.now() - start);
      if (remaining <= 0) throw new Error(`Timed out after ${timeout} ms waiting for ${keys[0] === "text" ? `text ${quote(params.text)}` : keys[0] === "ref" ? params.ref : JSON.stringify(params.locator)} to become ${state}.`);
      await new Promise((resolve) => setTimeout(resolve, Math.min(100, remaining)));
    }
  }

  function driverRead(params = {}) {
    const format = params.format || "interactive";
    if (!["interactive", "all", "text"].includes(format)) throw new Error("`format` must be `interactive`, `all`, or `text`.");
    const hasRef = params.ref != null;
    const hasLocator = params.locator != null;
    if (hasRef && hasLocator) throw new Error("Give only one of `ref` or `locator`.");
    const root = hasRef ? byRef(params.ref) : hasLocator ? resolveLocator(params.locator) : null;
    if (format === "text") {
      const text = root ? root.innerText : document.body?.innerText || "";
      return `${header().slice(0, 2).join("\n")}\n\n${text}${scrambledNote(text)}`;
    }
    if (!root) return read(format, null, params.query || null);
    const lines = [];
    lines.push(describe(root));
    const all = format === "all";
    const walk = (parent, depth, covered) => {
      for (const el of childrenOf(parent)) {
        if (SKIPPED.has(el.localName) || !isVisible(el)) continue;
        const role = roleOf(el);
        let line = null;
        let covers = covered;
        if (isInteractive(el)) {
          line = describe(el);
          covers = true;
        } else if (all && !covered) {
          if (!(el.localName === "label" && el.control) && NAMED_BY_TEXT.has(role)) {
            const name = squeeze(labelOf(el) || el.innerText, 300);
            if (name) {
              line = describe(el, name);
              covers = true;
            }
          } else if (!(el.localName === "label" && el.control)) {
            const own = ownText(el);
            if (STRUCTURAL.has(role)) line = describe(el, squeeze(labelOf(el)) || own);
            else if (own) line = `${role === "generic" ? "text" : role} ${quote(own)}`;
          }
        }
        if (line) lines.push("  ".repeat(depth) + line);
        if (el.localName !== "select" && el.localName !== "svg") walk(el, depth + (line ? 1 : 0), covers);
      }
    };
    walk(root, 1, false);
    let shown = lines;
    let found = `${lines.length} ${all ? "elements" : "interactive elements"}`;
    if (params.query) {
      const lower = params.query.toLowerCase();
      const needles = lower.split("|").map((part) => part.trim()).filter(Boolean);
      shown = lines.filter((line) => needles.some((needle) => line.toLowerCase().includes(needle))).map((line) => line.trim());
      found = `${shown.length} of ${lines.length} ${all ? "elements" : "interactive elements"} match ${quote(params.query)}`;
    }
    const body = shown.join("\n");
    return [...header(), found + (shown.length ? ":" : "."), ...shown].join("\n") + scrambledNote(body);
  }

  async function driverCheck(params = {}, forFill = false) {
    const el = selectElement(params);
    if (!el) throw new Error(`The exact locator ${JSON.stringify(params.locator)} matched no visible element.`);
    await stablePoint(el, forFill);
    return true;
  }

  function driverLocate(params = {}) {
    const el = selectElement(params);
    if (!el) throw new Error(`The exact locator ${JSON.stringify(params.locator)} matched no visible element.`);
    const point = actionability(el);
    // driver.js checks stability, then rechecks tab ownership; this final
    // synchronous resolution and hit test follows that check without a yield.
    const result = hitTarget(el, point);
    if (!result.ok) throw new Error(`${described(el)} is covered by ${result.hit ? described(result.hit) : "another element"}; no action was taken.`);
    return { x: result.x, y: result.y, description: described(el) };
  }

  function driverFill(params = {}) {
    const el = selectElement(params);
    if (!el) throw new Error(`The exact locator ${JSON.stringify(params.locator)} matched no visible element.`);
    // driver.js waits for stable geometry, then rechecks ownership. This final
    // synchronous guard prevents an animation frame gap after that recheck.
    actionability(el, true);
    const point = renderedPoint(el);
    const hit = hitTarget(el, point);
    if (!hit.ok) throw new Error(`${described(el)} is covered by ${hit.hit ? described(hit.hit) : "another element"}; no action was taken.`);
    return setValue(refOf(el), params.value);
  }

  function driverWait(params = {}) {
    return waitFor(params);
  }

  function position() {
    return header()[2];
  }

  const api = { read, locate, setValue, scrollBy, position, driverRead, driverCheck, driverLocate, driverFill, driverWait };
  globalThis.__harness = {
    async call(name, args) {
      try {
        return { value: await api[name](...args) };
      } catch (e) {
        return { error: String((e && e.message) || e) };
      }
    },
  };
})();
