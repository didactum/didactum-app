//! Isolated-world DOM probe for Didactum's native WebKit control surface.
//!
//! Runs in `WKContentWorld("didactum-control")`, invisible to page scripts.
(function () {
  "use strict";

  const isTop = window === window.top;
  const prefix = isTop ? "m" : "s";
  const HIDDEN_TAGS = new Set(["SCRIPT", "STYLE", "TEMPLATE", "NOSCRIPT", "HEAD", "META", "LINK"]);
  const ALLOWED_ARIA_STATES = [
    "aria-checked",
    "aria-selected",
    "aria-expanded",
    "aria-current",
    "aria-pressed",
    "aria-disabled",
  ];

  function postHello() {
    try {
      if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.dctl) {
        window.webkit.messageHandlers.dctl.postMessage({
          hello: 1,
          top: isTop,
          href: String(location.href || ""),
        });
      }
    } catch (_) {
      // ignore
    }
  }

  if (window.__dctl && window.__dctl.__installed) {
    postHello();
    return;
  }

  let nextId = 1;
  const elToRef = new WeakMap();
  const refToEl = new Map();

  function getRef(el) {
    let ref = elToRef.get(el);
    if (!ref) {
      ref = prefix + String(nextId++);
      elToRef.set(el, ref);
      refToEl.set(ref, new WeakRef(el));
    }
    return ref;
  }

  function resolveRef(ref) {
    if (!ref || typeof ref !== "string") return null;
    if (ref.startsWith("#")) {
      const name = ref.slice(1);
      const found = document.querySelector('[data-control="' + CSS.escape(name) + '"]');
      if (found && found.isConnected) return found;
      return null;
    }
    const wr = refToEl.get(ref);
    if (!wr) return null;
    const el = wr.deref();
    if (!el || !el.isConnected) {
      refToEl.delete(ref);
      return null;
    }
    return el;
  }

  function canScrollIntoView(el) {
    const docEl = document.documentElement;
    if (
      docEl &&
      (docEl.scrollHeight > window.innerHeight + 1 || docEl.scrollWidth > window.innerWidth + 1)
    ) {
      return true;
    }
    let cur = el.parentElement;
    while (cur) {
      const cs = getComputedStyle(cur);
      const oy = cs.overflowY;
      const ox = cs.overflowX;
      if (
        ((oy === "auto" || oy === "scroll") && cur.scrollHeight > cur.clientHeight + 1) ||
        ((ox === "auto" || ox === "scroll") && cur.scrollWidth > cur.clientWidth + 1)
      ) {
        return true;
      }
      cur = cur.parentElement;
    }
    return false;
  }

  function isRendered(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.hidden) return false;
    if (el.getAttribute && el.getAttribute("aria-hidden") === "true") return false;
    const cs = getComputedStyle(el);
    if (!cs) return false;
    if (cs.display === "none" || cs.visibility === "hidden" || cs.visibility === "collapse") {
      return false;
    }
    if (cs.display === "contents") return true;
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return false;
    const outside =
      r.bottom <= 0 ||
      r.top >= window.innerHeight ||
      r.right <= 0 ||
      r.left >= window.innerWidth;
    if (outside && !canScrollIntoView(el)) return false;
    return true;
  }

  function isExternalHref(href) {
    if (!href) return false;
    try {
      const u = new URL(href, location.href);
      if (
        u.protocol === "about:" ||
        u.protocol === "blob:" ||
        u.protocol === "data:" ||
        u.protocol === "tauri:" ||
        u.protocol === "didactum-hot:"
      ) {
        return false;
      }
      if (location.origin && location.origin !== "null" && u.origin === location.origin) {
        return false;
      }
      if (u.hostname === "127.0.0.1" || u.hostname === "localhost" || u.hostname === "[::1]") {
        return false;
      }
      return (
        u.protocol === "http:" ||
        u.protocol === "https:" ||
        u.protocol === "mailto:" ||
        u.protocol === "tel:"
      );
    } catch (_) {
      return false;
    }
  }

  function collapseText(s) {
    if (!s) return "";
    return String(s).replace(/\s+/g, " ").trim();
  }

  function visibleText(el, includeSubtree) {
    if (!el) return "";
    let out = "";
    for (let node = el.firstChild; node; node = node.nextSibling) {
      if (node.nodeType === 3) {
        out += node.nodeValue || "";
      } else if (includeSubtree && node.nodeType === 1) {
        if (HIDDEN_TAGS.has(node.tagName)) continue;
        if (!isRendered(node)) continue;
        out += " " + visibleText(node, true);
      }
    }
    return collapseText(out);
  }

  function roleFor(el) {
    const explicit = el.getAttribute && el.getAttribute("role");
    if (explicit) {
      const r = explicit.trim().toLowerCase();
      if (r) return r;
    }
    const tag = el.tagName;
    if (tag === "BUTTON") return "button";
    if (tag === "A" && el.hasAttribute("href")) return "link";
    if (tag === "TEXTAREA") return "textbox";
    if (tag === "SELECT") return "combobox";
    if (tag === "INPUT") {
      const t = (el.getAttribute("type") || "text").toLowerCase();
      if (t === "button" || t === "submit" || t === "reset") return "button";
      if (t === "checkbox") return "checkbox";
      if (t === "radio") return "radio";
      if (t === "range") return "slider";
      return "textbox";
    }
    if (/^H[1-6]$/.test(tag)) return "heading";
    if (tag === "NAV") return "navigation";
    if (tag === "MAIN") return "main";
    if (tag === "ASIDE") return "complementary";
    if (tag === "HEADER") return "banner";
    if (tag === "FOOTER") return "contentinfo";
    if (tag === "FORM") return "form";
    if (tag === "SECTION") {
      if (el.getAttribute("aria-label") || el.classList.contains("stage")) return "region";
    }
    if (tag === "IMG" && collapseText(el.getAttribute("alt"))) return "img";
    if (tag === "IFRAME") return "iframe";
    return null;
  }

  const INTERACTIVE_ROLES = new Set([
    "button",
    "link",
    "textbox",
    "checkbox",
    "radio",
    "slider",
    "combobox",
    "tab",
    "menuitem",
    "option",
    "switch",
  ]);

  const LANDMARK_ROLES = new Set([
    "navigation",
    "main",
    "complementary",
    "banner",
    "contentinfo",
    "region",
    "form",
    "dialog",
    "iframe",
  ]);

  function nameFor(el, role) {
    const ariaLabel = collapseText(el.getAttribute && el.getAttribute("aria-label"));
    if (ariaLabel) return ariaLabel.slice(0, 120);

    const tag = el.tagName;
    if (tag === "INPUT") {
      const t = (el.getAttribute("type") || "text").toLowerCase();
      if (t === "button" || t === "submit" || t === "reset") {
        const v = collapseText(el.value);
        if (v) return v.slice(0, 120);
      }
      if (t !== "password") {
        const ph = collapseText(el.getAttribute("placeholder"));
        if (ph) return ph.slice(0, 120);
      } else {
        const ph = collapseText(el.getAttribute("placeholder"));
        if (ph) return ph.slice(0, 120);
      }
      return "";
    }
    if (tag === "TEXTAREA") {
      const ph = collapseText(el.getAttribute("placeholder"));
      if (ph) return ph.slice(0, 120);
      return "";
    }
    if (tag === "IMG") {
      return collapseText(el.getAttribute("alt")).slice(0, 120);
    }
    if (tag === "IFRAME") {
      return collapseText(el.getAttribute("title")).slice(0, 120);
    }
    if (role && (INTERACTIVE_ROLES.has(role) || role === "heading")) {
      const txt = visibleText(el, true);
      if (txt) return txt.slice(0, 120);
    }
    const direct = visibleText(el, false);
    if (direct) return direct.slice(0, 120);
    const alt = collapseText(el.getAttribute && el.getAttribute("alt"));
    if (alt) return alt.slice(0, 120);
    const ph = collapseText(el.getAttribute && el.getAttribute("placeholder"));
    if (ph) return ph.slice(0, 120);
    return "";
  }

  function isClipped(el, rect) {
    if (!rect || rect.width <= 0 || rect.height <= 0) return false;
    const eps = 4;
    if (
      (rect.left < -eps ||
        rect.top < -eps ||
        rect.right > window.innerWidth + eps ||
        rect.bottom > window.innerHeight + eps) &&
      !canScrollIntoView(el)
    ) {
      return true;
    }
    let cur = el.parentElement;
    while (cur && cur !== document.body && cur !== document.documentElement) {
      const cs = getComputedStyle(cur);
      const clipsY =
        (cs.overflowY === "hidden" || cs.overflowY === "clip") &&
        cur.scrollHeight <= cur.clientHeight + 1;
      const clipsX =
        (cs.overflowX === "hidden" || cs.overflowX === "clip") &&
        cur.scrollWidth <= cur.clientWidth + 1;
      if (clipsX || clipsY) {
        const cr = cur.getBoundingClientRect();
        if (clipsX && (rect.left < cr.left - eps || rect.right > cr.right + eps)) return true;
        if (clipsY && (rect.top < cr.top - eps || rect.bottom > cr.bottom + eps)) return true;
      }
      cur = cur.parentElement;
    }
    return false;
  }

  function isCovered(el, rect) {
    if (!rect || rect.width <= 0 || rect.height <= 0) return false;
    const cx = rect.left + rect.width / 2;
    const cy = rect.top + rect.height / 2;
    if (cx < 0 || cy < 0 || cx >= window.innerWidth || cy >= window.innerHeight) {
      return false;
    }
    const topEl = document.elementFromPoint(cx, cy);
    if (!topEl) return false;
    return topEl !== el && !el.contains(topEl);
  }

  function statesFor(el, role) {
    const states = [];
    if (el.checked === true) states.push("checked");
    if (el.disabled === true) states.push("disabled");
    for (const attr of ALLOWED_ARIA_STATES) {
      const v = el.getAttribute && el.getAttribute(attr);
      if (v != null && v !== "" && v !== "false") {
        if (v === "true") {
          states.push(attr.replace(/^aria-/, ""));
        } else {
          states.push(attr + "=" + v);
        }
      }
    }
    if (el.tagName === "A" && isExternalHref(el.getAttribute("href"))) {
      states.push("external");
    }
    const r = el.getBoundingClientRect();
    if (INTERACTIVE_ROLES.has(role) || role === "heading" || role === "text") {
      if (isClipped(el, r)) states.push("clipped");
      if (INTERACTIVE_ROLES.has(role) && isCovered(el, r)) states.push("covered");
    }
    return states;
  }

  function formatLine(depth, ref, role, name, states, controlName) {
    const indent = "  ".repeat(Math.min(depth, 10));
    const safeName = name.replace(/"/g, '\\"');
    let line = indent + ref + " " + role + ' "' + safeName + '"';
    if (states.length > 0) {
      line += " (" + states.join(", ") + ")";
    }
    if (controlName) {
      line += " #" + controlName;
    }
    return line;
  }

  function cmdOutline(args) {
    const max = typeof (args && args.max) === "number" && args.max > 0 ? Math.floor(args.max) : 400;
    let startEl = document.body || document.documentElement;
    if (args && args.root) {
      const resolved = resolveRef(args.root);
      if (!resolved) {
        throw new Error("stale ref: " + String(args.root));
      }
      startEl = resolved;
    }
    const lines = [];
    let truncated = false;

    function walk(el, depth) {
      if (lines.length >= max) {
        truncated = true;
        return;
      }
      if (!el || el.nodeType !== 1) return;
      if (HIDDEN_TAGS.has(el.tagName)) return;
      if (!isRendered(el)) return;

      const role = roleFor(el);
      const controlName = collapseText(el.getAttribute && el.getAttribute("data-control"));
      let emitted = false;
      let skipChildren = false;

      if (role) {
        const name = nameFor(el, role);
        const states = statesFor(el, role);
        if (INTERACTIVE_ROLES.has(role) || role === "heading" || role === "img" || role === "iframe" || LANDMARK_ROLES.has(role) || name || controlName) {
          const ref = getRef(el);
          lines.push(formatLine(depth, ref, role, name, states, controlName));
          emitted = true;
          if (INTERACTIVE_ROLES.has(role) || role === "heading" || role === "img") {
            skipChildren = true;
          }
        }
      } else {
        const direct = visibleText(el, false);
        if (direct || controlName) {
          const ref = getRef(el);
          const states = statesFor(el, "text");
          lines.push(formatLine(depth, ref, "text", direct.slice(0, 120), states, controlName));
          emitted = true;
        }
      }

      if (skipChildren) return;
      const nextDepth = emitted ? depth + 1 : depth;
      for (let child = el.firstElementChild; child; child = child.nextElementSibling) {
        walk(child, nextDepth);
        if (lines.length >= max) {
          truncated = true;
          return;
        }
      }
    }

    if (startEl) {
      walk(startEl, 0);
    }
    return { lines, truncated };
  }

  function findByText(needle) {
    const q = collapseText(needle).toLowerCase();
    if (!q) return null;
    let partial = null;
    const root = document.body || document.documentElement;
    if (!root) return null;

    function scan(el) {
      if (!el || el.nodeType !== 1) return null;
      if (HIDDEN_TAGS.has(el.tagName)) return null;
      if (!isRendered(el)) return null;
      const role = roleFor(el);
      const name = nameFor(el, role).toLowerCase();
      if (name === q) return el;
      if (!partial && name && name.includes(q)) {
        partial = el;
      }
      for (let c = el.firstElementChild; c; c = c.nextElementSibling) {
        const exact = scan(c);
        if (exact) return exact;
      }
      return null;
    }

    return scan(root) || partial;
  }

  function cmdLocate(args) {
    let el = null;
    if (args && args.ref) {
      el = resolveRef(args.ref);
      if (!el) {
        throw new Error("stale ref: " + String(args.ref));
      }
    } else if (args && args.text) {
      el = findByText(args.text);
      if (!el) {
        throw new Error("element not found for text: " + String(args.text));
      }
    } else {
      throw new Error("locate requires ref or text");
    }

    if (args && args.reveal && typeof el.scrollIntoView === "function") {
      el.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
    if (args && args.focus && typeof el.focus === "function") {
      el.focus();
    }
    const r = el.getBoundingClientRect();
    return {
      x: r.left,
      y: r.top,
      w: r.width,
      h: r.height,
      ref: getRef(el),
    };
  }

  function cmdGuard(args) {
    const active = document.activeElement;
    const activeChrome = Boolean(active && active.closest && active.closest("[data-control-chrome]"));
    const activeLink = active && active.closest ? active.closest("a[href], area[href]") : null;
    const activeExternal = Boolean(activeLink && isExternalHref(activeLink.getAttribute("href")));
    if (!args || typeof args.x !== "number" || typeof args.y !== "number") {
      return { chrome: activeChrome, external: activeExternal };
    }
    const hit = document.elementFromPoint(args.x, args.y);
    const chrome = Boolean(hit && hit.closest && hit.closest("[data-control-chrome]"));
    const link = hit && hit.closest ? hit.closest("a[href], area[href]") : null;
    const external = Boolean(link && isExternalHref(link.getAttribute("href")));
    return { chrome, external };
  }

  function cmdSettle(args) {
    const quietMs = typeof (args && args.quiet_ms) === "number" ? args.quiet_ms : 150;
    const capMs = typeof (args && args.cap_ms) === "number" ? args.cap_ms : 2000;

    return new Promise((resolve) => {
      let finished = false;
      let quietTimer = null;
      let observer = null;
      let frameTimer = null;
      let rafId = null;

      function done() {
        if (finished) return;
        finished = true;
        if (quietTimer) clearTimeout(quietTimer);
        if (capTimer) clearTimeout(capTimer);
        if (frameTimer) clearTimeout(frameTimer);
        if (rafId !== null && typeof cancelAnimationFrame === "function") {
          cancelAnimationFrame(rafId);
        }
        if (observer) observer.disconnect();
        window.removeEventListener("pagehide", done);
        window.removeEventListener("beforeunload", done);
        resolve({ settled: true });
      }

      window.addEventListener("pagehide", done, { once: true });
      window.addEventListener("beforeunload", done, { once: true });
      const capTimer = setTimeout(done, Math.max(50, capMs));

      // WebKit throttles or pauses requestAnimationFrame when a window is off-screen
      // or occluded; race each frame hop against a short timer so settle still finishes
      // after quiet_ms instead of stalling until cap_ms.
      function nextFrame(cb) {
        let called = false;
        const run = () => {
          if (called || finished) return;
          called = true;
          if (frameTimer) {
            clearTimeout(frameTimer);
            frameTimer = null;
          }
          if (rafId !== null && typeof cancelAnimationFrame === "function") {
            cancelAnimationFrame(rafId);
            rafId = null;
          }
          cb();
        };
        frameTimer = setTimeout(run, 32);
        if (typeof requestAnimationFrame === "function") {
          rafId = requestAnimationFrame(run);
        }
      }

      function afterFrames() {
        nextFrame(() => {
          nextFrame(() => {
            if (finished) return;
            const target = document.body || document.documentElement;
            if (target && typeof MutationObserver !== "undefined") {
              observer = new MutationObserver(() => {
                if (quietTimer) clearTimeout(quietTimer);
                quietTimer = setTimeout(done, Math.max(10, quietMs));
              });
              observer.observe(target, {
                childList: true,
                subtree: true,
                attributes: true,
                characterData: true,
              });
            }
            quietTimer = setTimeout(done, Math.max(10, quietMs));
          });
        });
      }

      if (document.readyState === "complete") {
        afterFrames();
      } else {
        window.addEventListener("load", afterFrames, { once: true });
      }
    });
  }

  function isStageCovered(stage, rect) {
    if (!stage || !rect || rect.width <= 0 || rect.height <= 0) return false;
    const rawLeft = Math.max(0, rect.left);
    const rawTop = Math.max(0, rect.top);
    const rawRight = Math.min(window.innerWidth, rect.right);
    const rawBottom = Math.min(window.innerHeight, rect.bottom);
    const rawW = rawRight - rawLeft;
    const rawH = rawBottom - rawTop;
    if (rawW <= 0 || rawH <= 0) return false;
    const left = rawW > 4 ? rawLeft + 2 : rawLeft;
    const right = rawW > 4 ? rawRight - 2 : rawRight;
    const top = rawH > 4 ? rawTop + 2 : rawTop;
    const bottom = rawH > 4 ? rawBottom - 2 : rawBottom;
    const w = right - left;
    const h = bottom - top;
    const stops = [0.02, 0.15, 0.3, 0.5, 0.7, 0.85, 0.98];
    for (const fy of stops) {
      const py = top + h * fy;
      for (const fx of stops) {
        const px = left + w * fx;
        const hit = document.elementFromPoint(px, py);
        if (hit && hit !== stage && !stage.contains(hit)) {
          return true;
        }
      }
    }
    return false;
  }

  function cmdStage() {
    const stage = document.querySelector("section.stage");
    if (!stage) {
      return { x: 0, y: 0, w: 0, h: 0, src: null, iframe: null, hasStage: false, covered: false };
    }
    const sr = stage.getBoundingClientRect();
    const iframe = stage.querySelector("iframe");
    let ir = null;
    let src = null;
    if (iframe) {
      const r = iframe.getBoundingClientRect();
      ir = { x: r.left, y: r.top, w: r.width, h: r.height };
      const rawSrc = iframe.getAttribute("src");
      if (rawSrc && rawSrc.trim()) {
        src = iframe.src || rawSrc.trim();
      }
    }
    const covered = isStageCovered(stage, sr);
    return {
      x: sr.left,
      y: sr.top,
      w: sr.width,
      h: sr.height,
      src,
      iframe: ir,
      hasStage: true,
      covered,
    };
  }

  function cmdScroll(args) {
    const dx = typeof (args && args.dx) === "number" ? args.dx : 0;
    const dy = typeof (args && args.dy) === "number" ? args.dy : 0;
    if (args && args.ref) {
      const el = resolveRef(args.ref);
      if (!el) {
        throw new Error("stale ref: " + String(args.ref));
      }
      el.scrollBy(dx, dy);
    } else {
      window.scrollBy(dx, dy);
    }
    return { ok: true };
  }

  window.__dctl = {
    __installed: true,
    run(command, args) {
      switch (command) {
        case "outline":
          return cmdOutline(args || {});
        case "locate":
          return cmdLocate(args || {});
        case "guard":
          return cmdGuard(args || {});
        case "settle":
          return cmdSettle(args || {});
        case "stage":
          return cmdStage();
        case "scroll":
          return cmdScroll(args || {});
        default:
          throw new Error("unknown control probe command: " + String(command));
      }
    },
  };

  postHello();
})();
