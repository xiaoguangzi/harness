// What the harness extension runs inside a page, in the extension's isolated
// world: reading the page as a tree of elements with refs, finding where an
// element is, and filling in form fields. Injected on first use; nothing is
// added to the page's own DOM or scripts.
(() => {
  if (globalThis.__harness) return;

  // "ref_b7" -> WeakRef(element), and back. They last as long as the
  // document, whose letters (given by the service worker) keep its refs
  // apart from those of the page the tab showed before.
  const refs = new Map();
  const ids = new WeakMap();
  const letters = globalThis.__harnessDocument || "x";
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

  function byRef(ref) {
    const el = refs.get(ref)?.deref();
    if (!el || !el.isConnected) {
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

  function isInteractive(el, style) {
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
    if (style.cursor === "pointer") {
      const parent = el.parentElement;
      return !parent || getComputedStyle(parent).cursor !== "pointer";
    }
    return false;
  }

  function isVisible(el, style) {
    if (style.display === "none") return false;
    // Without a box of its own, yet its children show.
    if (style.display === "contents") return true;
    if (el.checkVisibility) return el.checkVisibility({ visibilityProperty: true, checkVisibilityCSS: true });
    return style.visibility !== "hidden";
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
        const style = getComputedStyle(el);
        if (!isVisible(el, style)) continue;
        const role = roleOf(el);
        let line = null;
        let covers = covered;
        if (isInteractive(el, style)) {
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
    el.dispatchEvent(new Event(type, { bubbles: true, composed: true }));
  }

  function setValue(ref, value) {
    const el = byRef(ref);
    const tag = el.localName;
    if (el.disabled) throw new Error(`${ref} is disabled.`);
    el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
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
      const proto = tag === "input" ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
      Object.getOwnPropertyDescriptor(proto, "value").set.call(el, String(value));
    } else if (el.isContentEditable) {
      el.focus();
      const selection = getSelection();
      selection.selectAllChildren(el);
      document.execCommand("insertText", false, String(value));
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

  function position() {
    return header()[2];
  }

  const api = { read, locate, setValue, scrollBy, position };
  globalThis.__harness = {
    call(name, args) {
      try {
        return { value: api[name](...args) };
      } catch (e) {
        return { error: String((e && e.message) || e) };
      }
    },
  };
})();
