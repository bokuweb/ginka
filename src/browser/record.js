(() => {
  window.__ginkaStopRecording?.();
  const controller = new AbortController();
  const listen = (type, fn) => document.addEventListener(type, event => {
    if (event.isTrusted) fn(event);
  }, { capture: true, passive: true, signal: controller.signal });
  const send = (action, fields) => window.__ginkaPost("record:" + JSON.stringify({ action, ...fields }));
  function selector(el) {
    if (!(el instanceof Element)) return null;
    const path = [];
    for (let node = el; node; node = node.parentElement) {
      if (node === el) {
        const id = node.getAttribute("data-testid");
        if (id && /^[\w-]+$/.test(id)) {
          const key = '[data-testid="' + id + '"]';
          if (document.querySelectorAll(key).length === 1) return key;
        }
        if (/^[a-zA-Z_][\w-]*$/.test(node.id) &&
            document.querySelectorAll("#" + node.id).length === 1) return "#" + node.id;
      }
      let i = 1;
      for (let prev = node.previousElementSibling; prev; prev = prev.previousElementSibling)
        if (prev.localName === node.localName) i++;
      path.unshift(node.localName + ":nth-of-type(" + i + ")");
    }
    return path.join(">");
  }
  const point = e => ({ x: Math.round(e.clientX), y: Math.round(e.clientY) });
  let down, dragged = false;
  listen("pointerdown", e => {
    dragged = false;
    down = e.button === 0 ? { ...point(e), target: selector(e.target) } : null;
  });
  listen("pointerup", e => {
    if (down && Math.hypot(e.clientX - down.x, e.clientY - down.y) > 6) {
      dragged = true;
      send("drag", { ...down, endX: Math.round(e.clientX), endY: Math.round(e.clientY) });
    }
    down = null;
  });
  listen("click", e => {
    if (dragged || !e.detail || e.target instanceof HTMLSelectElement) return;
    const el = e.target.closest?.("button,a,[role=button],[data-testid]") || e.target;
    send("click", { ...point(e), target: el.localName === 'canvas' ? null : selector(el) });
  });
  listen("input", e => {
    const el = e.target;
    if (el instanceof HTMLInputElement && /^(checkbox|radio|file|range|color)$/.test(el.type)) return;
    send(el instanceof HTMLSelectElement ? "select" : "fill", { target: selector(el) });
  });
  listen("keydown", e => {
    if (["Enter", "Escape", "Tab", "ArrowUp", "ArrowDown"].includes(e.key) &&
        !(e.target instanceof HTMLSelectElement))
      send("press", { key: e.key, target: selector(e.target) });
  });
  listen("scroll", e => {
    const el = e.target === document ? document.scrollingElement : e.target;
    if (el) send("scroll", { target: selector(e.target), x: Math.round(el.scrollLeft), y: Math.round(el.scrollTop) });
  });
  window.__ginkaStopRecording = () => controller.abort();
  // Let the confirmation row collapse before measuring the viewport.
  requestAnimationFrame(() => requestAnimationFrame(() => {
    if (!controller.signal.aborted) send("viewport", { width: innerWidth, height: innerHeight });
  }));
})();
