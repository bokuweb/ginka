// Run in the page for one action an agent asked for. `browser::agent_script`
// fills in the names between underscores: the action, what the answer is
// matched by, and the statement that sends `reply` to the window.
(async () => {
  const action = __ACTION__;
  const TEXT = 24000;
  const VALUE = 16000;
  const squeeze = (text, most) => {
    const flat = String(text ?? "").replace(/\s+/g, " ").trim();
    return flat.length > most ? flat.slice(0, most) + "…" : flat;
  };
  const shown = (element) => {
    if (element.closest("[aria-hidden=true]")) return false;
    const style = getComputedStyle(element);
    if (style.display === "contents") return true;
    return style.visibility !== "hidden" && element.getClientRects().length > 0;
  };
  const ROLES = {
    A: "link", BUTTON: "button", SELECT: "select", TEXTAREA: "textbox", SUMMARY: "toggle",
  };
  const ACTIVE = /^(button|link|checkbox|radio|switch|tab|menuitem\w*|option|textbox|combobox|searchbox|slider|spinbutton|treeitem)$/;
  const role = (element) => {
    const named = element.getAttribute("role");
    if (named && ACTIVE.test(named)) return named;
    if (element.tagName === "A") return element.hasAttribute("href") ? "link" : null;
    if (element.tagName === "INPUT") {
      if (element.type === "hidden") return null;
      if (/^(checkbox|radio|range|file|color)$/.test(element.type)) return element.type;
      return /^(submit|button|reset|image)$/.test(element.type) ? "button" : "textbox";
    }
    if (ROLES[element.tagName]) return ROLES[element.tagName];
    return element.isContentEditable && !element.parentElement?.isContentEditable
      ? "textbox" : null;
  };
  const name = (element) => {
    const by = (element.getAttribute("aria-labelledby") || "").split(/\s+/).filter(Boolean)
      .map((id) => element.getRootNode().getElementById?.(id)?.textContent).join(" ");
    const field = /^(INPUT|SELECT|TEXTAREA)$/.test(element.tagName);
    const label = field && element.labels?.length
      ? [...element.labels].map((one) => one.innerText).join(" ") : "";
    const button = element.tagName === "INPUT" && role(element) === "button" ? element.value : "";
    return squeeze(element.getAttribute("aria-label") || by || label || button
      || (field || element.isContentEditable ? "" : element.innerText)
      || element.getAttribute("placeholder") || element.title
      || element.querySelector?.("img[alt]")?.alt || element.getAttribute("name"), 120);
  };
  // What is on the page, in reading order: text, headings, and a number for
  // everything that can be acted on.
  const outline = () => {
    const refs = [];
    const lines = [];
    let length = 0;
    let more = false;
    let run = "";
    const push = (line) => {
      if (!line) return;
      if (length + line.length > TEXT) { more = true; return; }
      length += line.length + 1;
      lines.push(line);
    };
    const flush = () => { push(squeeze(run, 2000)); run = ""; };
    const walk = (node) => {
      if (more) return;
      if (node.nodeType === Node.TEXT_NODE) { run += node.data; return; }
      if (node.nodeType !== Node.ELEMENT_NODE) return;
      if (/^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE|HEAD|SVG)$/i.test(node.tagName)) return;
      if (!shown(node)) return;
      const acts = role(node);
      if (acts) {
        flush();
        refs.push(node);
        let line = `[${refs.length}] ${acts} ${JSON.stringify(name(node))}`;
        if (node.type === "password") line += node.value ? " (filled in)" : "";
        else if (node.tagName === "SELECT") {
          const choices = [...node.options].slice(0, 20).map((one) => squeeze(one.label, 60));
          line += ` = ${JSON.stringify(squeeze(node.selectedOptions[0]?.label, 60))} of ${JSON.stringify(choices)}`;
        } else if (acts === "textbox" && ("value" in node ? node.value : node.textContent)) {
          line += ` = ${JSON.stringify(squeeze("value" in node ? node.value : node.textContent, 200))}`;
        }
        if (node.checked || node.getAttribute("aria-checked") === "true") line += " (checked)";
        if (node.getAttribute("aria-selected") === "true") line += " (selected)";
        if (node.disabled || node.getAttribute("aria-disabled") === "true") line += " (disabled)";
        if (acts === "link") line += ` -> ${squeeze(node.getAttribute("href"), 200)}`;
        push(line);
        return;
      }
      if (/^H[1-6]$/.test(node.tagName)) {
        flush();
        push(`${"#".repeat(Number(node.tagName[1]))} ${squeeze(node.innerText, 300)}`);
        // A heading is often a link itself.
        for (const inner of node.querySelectorAll("a[href],button")) walk(inner);
        return;
      }
      if (node.tagName === "IMG") { if (node.alt) run += ` (image: ${node.alt}) `; return; }
      if (node.tagName === "BR") { flush(); return; }
      const block = !/^(inline|contents)/.test(getComputedStyle(node).display);
      if (block) flush();
      const inside = node.shadowRoot || node;
      const children = node.tagName === "SLOT" && node.assignedNodes().length
        ? node.assignedNodes() : inside.childNodes;
      for (const child of children) walk(child);
      if (node.tagName === "IFRAME") {
        // The browser returns null for cross-origin or sandboxed documents.
        flush();
        const body = node.contentDocument?.body;
        if (body) {
          push("(frame)");
          walk(body);
          flush();
          push("(end frame)");
        } else push("(inaccessible frame)");
      }
      if (block) flush();
    };
    if (document.body) walk(document.body);
    flush();
    if (more) lines.push("(cut here: the page goes on)");
    window.__ginkaRefs = refs;
    return lines.join("\n");
  };
  const find = (target) => {
    if (/^\[?\d+\]?$/.test(target)) {
      const element = (window.__ginkaRefs || [])[Number(target.replace(/\D/g, "")) - 1];
      if (!element?.isConnected) throw new Error(`there is no [${target.replace(/\D/g, "")}] on the page now; read it again`);
      return element;
    }
    // Each >>> crosses exactly one open shadow root or same-origin frame.
    let root = document;
    let element;
    for (const selector of target.split(/\s+>>>\s+/)) {
      element = root?.querySelector(selector);
      root = element?.shadowRoot || element?.contentDocument;
    }
    if (!element) throw new Error(`nothing on the page matches ${target}`);
    return element;
  };
  const press = (element, key) => {
    const options = { key, bubbles: true, cancelable: true, composed: true };
    const wanted = element.dispatchEvent(new KeyboardEvent("keydown", options));
    // A key made by a script moves nothing by itself, so Enter does here
    // what the browser would have done.
    if (wanted && key === "Enter") {
      if (element.form && element.tagName === "INPUT") element.form.requestSubmit();
      else if (/^(A|BUTTON|SUMMARY)$/.test(element.tagName)) element.click();
    }
    element.dispatchEvent(new KeyboardEvent("keyup", options));
  };
  const type = (element, text) => {
    element.focus();
    if (element.tagName === "SELECT") {
      const option = [...element.options].find((one) => one.label.trim() === text || one.value === text);
      if (!option) throw new Error(`there is no choice called ${text}`);
      element.value = option.value;
    } else if (/^(INPUT|TEXTAREA)$/.test(element.tagName)) {
      if (element.disabled || element.readOnly) throw new Error("that field cannot be written in");
      // The prototype's setter: frameworks watch the element's own.
      const view = element.ownerDocument.defaultView;
      const owner = element.tagName === "INPUT" ? view.HTMLInputElement : view.HTMLTextAreaElement;
      Object.getOwnPropertyDescriptor(owner.prototype, "value").set.call(element, text);
    } else if (element.isContentEditable) {
      element.ownerDocument.getSelection().selectAllChildren(element);
      element.ownerDocument.execCommand("insertText", false, text);
      return;
    } else throw new Error("that is not something to type in");
    element.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
    element.dispatchEvent(new Event("change", { bubbles: true }));
  };
  const highlight = (element) => {
    const box = element.getBoundingClientRect();
    const doc = element.ownerDocument;
    const dot = doc.createElement("div");
    dot.setAttribute("aria-hidden", "true");
    dot.style.cssText = "position:fixed;pointer-events:none;z-index:2147483647;" +
      "width:14px;height:14px;border-radius:100%;background:Highlight;border:2px solid Canvas;" +
      `left:${box.left + box.width / 2 - 9}px;top:${box.top + box.height / 2 - 9}px`;
    doc.documentElement.appendChild(dot);
    setTimeout(() => dot.remove(), 260);
  };
  const act = async () => {
    const { target } = action;
    switch (action.action) {
      case "click": {
        const element = find(target);
        if (element.disabled) throw new Error("that is disabled");
        element.scrollIntoView({ block: "center" });
        highlight(element);
        const box = element.getBoundingClientRect();
        const options = {
          bubbles: true, cancelable: true, composed: true, view: window, button: 0,
          clientX: box.x + box.width / 2, clientY: box.y + box.height / 2,
        };
        element.dispatchEvent(new PointerEvent("pointerdown", { ...options, isPrimary: true, pointerType: "mouse" }));
        element.dispatchEvent(new MouseEvent("mousedown", options));
        element.focus?.();
        element.dispatchEvent(new PointerEvent("pointerup", { ...options, isPrimary: true, pointerType: "mouse" }));
        element.dispatchEvent(new MouseEvent("mouseup", options));
        // A link for a new window would open outside this one.
        const link = element.closest("a[target]");
        if (link) link.target = "_self";
        element.click();
        return;
      }
      case "type": {
        const element = find(target);
        type(element, action.text);
        highlight(element);
        if (action.submit) press(element, "Enter");
        return;
      }
      case "press":
        press(target ? find(target) : document.activeElement || document.body, action.key);
        return;
      case "scroll":
        if (target) find(target).scrollIntoView({ block: "center" });
        else scrollBy(0, innerHeight * 0.8 * (action.up ? -1 : 1));
        return;
      // Asked again until it does.
      case "wait":
        if (!document.body?.innerText.includes(action.text) && !outline().includes(action.text)) {
          throw new Error(`the page never showed ${JSON.stringify(action.text)}`);
        }
        return;
      case "evaluate": {
        const value = await (__SCRIPT__);
        let text;
        try { text = typeof value === "string" ? value : JSON.stringify(value, null, 2); } catch { /* a cycle */ }
        return (text ?? String(value)).slice(0, VALUE);
      }
    }
  };
  const answer = { kind: "ginka-agent", call: __CALL__ };
  try {
    const value = await act();
    answer.page = {
      url: location.href.slice(0, 4096), title: document.title.slice(0, 512),
      width: innerWidth, height: innerHeight, text: __READS__ ? outline() : "", value: value ?? null,
    };
  } catch (error) {
    answer.error = squeeze(error?.message ?? error, 1000);
  }
  const reply = JSON.stringify(answer);
  __POST__;
})();
