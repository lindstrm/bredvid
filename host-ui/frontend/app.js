// Bredvid's window: renders the host's Status (plan/host-ui.md) in the
// mock's design and calls its commands. Plain script, no build step.
//
// Inside the app it talks to window.__TAURI__. Outside (a browser, for
// screenshots) it loads fake.js, which serves fixtures/<name>.json:
//   index.html?fixture=streaming|two-devices|wrong-size|waiting|nodriver|pairing|port-in-use
//   &stats=0     no fake bitrate stream (on by default while a session runs)
//   &reject=1    set_settings rejects, to show the inline error
"use strict";

(() => {
  const $ = (id) => document.getElementById(id);
  const ESC = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
  // Device and host names come from the network: everything goes through esc().
  const esc = (v) => String(v ?? "").replace(/[&<>"']/g, (c) => ESC[c]);
  const cap = (t) => (t ? t.charAt(0).toUpperCase() + t.slice(1) : t);
  const short = (dev) => String(dev || "").replace(/^\\\\\.\\/, ""); // \\.\DISPLAY11 -> DISPLAY11
  const size = (w, h) => `${w}×${h}`;
  const ORD = ["first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth"];
  const ordinal = (n) => ORD[n - 1] || `${n}th`;
  const how = (t) => (t === "usb" ? "USB" : "Wi-Fi");

  const PAIRED_FOR_MS = 4000; // how long "<Device> is paired." stays
  const SAMPLES = 60; // the bitrate trace: the last minute at one sample a second

  let api = null; // { invoke(cmd, args), listen(name, cb) }
  let S = null; // the last Status
  let clockOffsetMs = 0; // fake.js pins "now" so fixture times read the same every run
  const busy = new Set(); // commands running: their buttons are disabled
  const errs = {}; // inline errors by place: now, devices, settings, foot
  let pending = null; // { device, code, deadline, eventAt }: the code on screen
  let paired = null; // { device, code, until }: "<Device> is paired."
  let confirmForget = null; // device_id whose Forget asks for confirmation
  // Per streaming device: { since, samples (Mbit/s from "stats"), fps }. A
  // new session for a device (a different since) starts its trace over.
  let rates = {};
  let desk = null; // what layoutDesk() places

  // ---------------------------------------------------------------- commands

  // `key` marks what is busy (default the command; per device for Disconnect).
  async function run(cmd, args, place, key = cmd) {
    if (busy.has(key)) return undefined;
    busy.add(key);
    delete errs[place];
    render();
    try {
      return await api.invoke(cmd, args);
    } catch (e) {
      errs[place] = String(e?.message ?? e);
      return undefined;
    } finally {
      busy.delete(key);
      render();
    }
  }

  async function refresh() {
    try {
      apply(await api.invoke("get_state"));
    } catch (e) {
      console.warn("get_state failed:", e);
    }
  }

  const ACTIONS = {
    // With a data-id: that device; without: every device.
    disconnect: async (el) => {
      const id = el.dataset.id;
      await run("disconnect", id ? { device_id: id } : undefined, "now", id ? `disconnect:${id}` : "disconnect");
      refresh();
    },
    open_display_settings: (el) => run("open_display_settings", undefined, el.closest(".desk") ? "desk" : "now"),
    open_driver_help: () => run("open_driver_help", undefined, "now"),
    open_log: () => run("open_log", undefined, "foot"),
    forget: (el) => {
      confirmForget = el.dataset.id;
      render();
      document.querySelector(`[data-f="forget_yes:${CSS.escape(el.dataset.id)}"]`)?.focus();
    },
    forget_cancel: (el) => {
      confirmForget = null;
      render();
      document.querySelector(`[data-f="forget:${CSS.escape(el.dataset.id)}"]`)?.focus();
    },
    forget_yes: async (el) => {
      const ok = await run("forget_device", { device_id: el.dataset.id }, "devices");
      if (ok !== undefined) confirmForget = null;
      render();
      refresh();
    },
  };

  document.addEventListener("click", (e) => {
    const el = e.target.closest("[data-act]");
    if (!el || el.disabled || !api) return;
    ACTIONS[el.dataset.act]?.(el);
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && confirmForget) {
      const id = confirmForget;
      confirmForget = null;
      render();
      document.querySelector(`[data-f="forget:${CSS.escape(id)}"]`)?.focus();
    }
  });

  // ----------------------------------------------------------------- helpers

  // Replaces a section only when its markup changed, and keeps keyboard focus
  // on the same control (data-f) across the swap.
  function setHTML(el, html) {
    if (el.__html === html) return;
    const active = document.activeElement;
    const f = el.contains(active) ? active.closest("[data-f]")?.dataset.f : null;
    el.innerHTML = html;
    el.__html = html;
    if (f) el.querySelector(`[data-f="${CSS.escape(f)}"]`)?.focus();
  }

  function button(act, label, { cls = "btn", cmd = act, id = "", attrs = "" } = {}) {
    const dis = busy.has(cmd) ? " disabled aria-busy=\"true\"" : "";
    const data = id ? ` data-id="${esc(id)}"` : "";
    return `<button type="button" class="${cls}" data-act="${act}" data-f="${act}${id ? `:${esc(id)}` : ""}"${data}${dis}${attrs}>${label}</button>`;
  }

  const nowSec = () => (Date.now() + clockOffsetMs) / 1000;

  function ago(t) {
    const s = Math.max(0, nowSec() - t);
    if (s < 60) return "just now";
    const rtf = new Intl.RelativeTimeFormat("en", { numeric: "auto" });
    if (s < 3600) return rtf.format(-Math.round(s / 60), "minute");
    if (s < 86400) return rtf.format(-Math.round(s / 3600), "hour");
    if (s < 86400 * 7) return rtf.format(-Math.round(s / 86400), "day");
    return `on ${new Date(t * 1000).toLocaleDateString("en-GB", { day: "numeric", month: "short", year: "numeric" })}`;
  }

  // ------------------------------------------------------------ derived state

  // "Galaxy Tab S6", "Galaxy Tab S6 and Pixel 10 Pro", "A, B and C".
  const and = (list) => (list.length < 2 ? list.join("") : `${list.slice(0, -1).join(", ")} and ${list[list.length - 1]}`);
  const pendingLeft = () => (pending ? Math.max(0, Math.ceil((pending.deadline - Date.now()) / 1000)) : 0);
  const pairedNow = () => paired && Date.now() < paired.until;

  // plan/host-ui.md "States the frontend derives"; the code also shows while
  // something else is the main state (in the band above it). There's no
  // wrong-size state: Bredvid's driver makes each display at its device's
  // size, and a session Windows shows at another size ends with a reason.
  function derive(s) {
    if (s.server_error) return "server";
    if (s.sessions.length) return "streaming";
    if (!s.driver.found) return "nodriver";
    if (pendingLeft() > 0) return "pairing";
    if (pairedNow()) return "paired";
    return "waiting";
  }

  // The display a session shows (null for the test pattern).
  const shownOn = (s, x) => (x.display ? s.displays.find((d) => d.device_name === x.display) || null : null);
  // The session showing display d, if any.
  const showing = (s, d) => s.sessions.find((x) => x.display && x.display === d.device_name) || null;
  // With one device: the display it shows (Bredvid's displays exist only
  // while their device is connected, so none without a session).
  function target(s) {
    return s.sessions.length === 1 ? shownOn(s, s.sessions[0]) : null;
  }

  // ------------------------------------------------------------ desk geometry
  //
  // The desk draws monitors at their desktop coordinates (pixels), like
  // Windows display settings, and a display of Bredvid's at its device's real
  // size (millimetres, measured against the main monitor) beside the display
  // it touches, so a tablet looks like a tablet next to a 27" monitor. Those
  // are "desk units"; layoutDesk() scales them into the window.

  const TOL = 8; // desktop pixels: closer than this counts as touching
  const px = (d) => ({ x: d.x, y: d.y, w: d.width, h: d.height });
  const across = (side) => side === "right" || side === "left";
  const overlaps = (a, b) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;

  // Which side of b rect a touches, and the length of edge they share; null if they don't.
  function touch(a, b) {
    const v = Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y);
    const h = Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x);
    if (v > 0 && Math.abs(a.x - (b.x + b.w)) <= TOL) return { side: "right", len: v };
    if (v > 0 && Math.abs(a.x + a.w - b.x) <= TOL) return { side: "left", len: v };
    if (h > 0 && Math.abs(a.y - (b.y + b.h)) <= TOL) return { side: "below", len: h };
    if (h > 0 && Math.abs(a.y + a.h - b.y) <= TOL) return { side: "above", len: h };
    return null;
  }

  // The side of b rect a is on, by the direction between their centres.
  function direction(a, b) {
    const dx = a.x + a.w / 2 - (b.x + b.w / 2);
    const dy = a.y + a.h / 2 - (b.y + b.h / 2);
    if (Math.abs(dx) >= Math.abs(dy)) return dx > 0 ? "right" : "left";
    return dy > 0 ? "below" : "above";
  }

  // How far along b's edge a sits, from 0 (level with b's top or left end)
  // to 1 (level with the other end); 0.5 is centred. One that reaches past
  // an end counts as level with that end.
  function along(a, b, side) {
    const [a0, al, b0, bl] = across(side) ? [a.y, a.h, b.y, b.h] : [a.x, a.w, b.x, b.w];
    if (al === bl) return a0 === b0 ? 0.5 : a0 < b0 ? 0 : 1;
    const f = (a0 - b0) / (bl - al);
    if (f >= 0 && f <= 1) return f;
    return a0 < b0 ? 0 : 1;
  }

  // A w×h rect on `side` of rect b, `f` along its edge.
  function beside(b, side, f, w, h) {
    if (across(side)) return { x: side === "right" ? b.x + b.w : b.x - w, y: b.y + f * (b.h - h), w, h };
    return { x: b.x + f * (b.w - w), y: side === "below" ? b.y + b.h : b.y - h, w, h };
  }

  // Desk units per millimetre: the main monitor's pixels per millimetre (or
  // another monitor's); 0 if no monitor says its size.
  function density(all) {
    const m = [...all].sort((a, b) => b.primary - a.primary).find((d) => !d.is_virtual && d.width_mm > 0);
    return m ? m.width / m.width_mm : 0;
  }

  // Each display's rect on the desk, in s.displays order: { d, x, y, w, h }.
  function deskRects(s) {
    const k = density(s.displays);
    const placed = new Map();
    const todo = [];
    for (const d of s.displays) {
      if (d.is_virtual && k && d.width_mm > 0 && d.height_mm > 0) todo.push(d);
      else placed.set(d, px(d));
    }
    while (todo.length) {
      // Next: the one sharing the longest edge with a display already placed.
      let next = null;
      for (const d of todo) {
        for (const o of placed.keys()) {
          const t = touch(px(d), px(o));
          if (t && (!next || t.len > next.len)) next = { d, o, side: t.side, len: t.len };
        }
      }
      if (!next) {
        // Touching none: beside the nearest one, on the side it's on.
        const d = todo[0];
        const c = (r) => [r.x + r.w / 2, r.y + r.h / 2];
        const [tx, ty] = c(px(d));
        const o = [...placed.keys()].reduce((a, b) => (Math.hypot(c(px(a))[0] - tx, c(px(a))[1] - ty) <= Math.hypot(c(px(b))[0] - tx, c(px(b))[1] - ty) ? a : b));
        next = { d, o, side: direction(px(d), px(o)) };
      }
      const { d, o, side } = next;
      placed.set(d, beside(placed.get(o), side, along(px(d), px(o), side), d.width_mm * k, d.height_mm * k));
      todo.splice(todo.indexOf(d), 1);
    }
    return s.displays.map((d) => ({ d, ...placed.get(d) }));
  }

  // "right of display 2", "below displays 1 and 2", from desktop coordinates:
  // the side sharing the most edge with other displays.
  function where(t, all) {
    const others = all.filter((d) => d !== t);
    if (!others.length) return "the only display";
    const sides = { right: [], left: [], below: [], above: [] };
    const len = { right: 0, left: 0, below: 0, above: 0 };
    for (const o of others) {
      const tt = touch(px(t), px(o));
      if (tt) {
        sides[tt.side].push(o);
        len[tt.side] += tt.len;
      }
    }
    let side = null;
    for (const k of ["right", "left", "below", "above"]) {
      if (sides[k].length && (!side || len[k] > len[side])) side = k;
    }
    let list;
    if (side) list = sides[side];
    else {
      // Not touching any: the nearest one, by the direction between centres.
      const c = (d) => [d.x + d.width / 2, d.y + d.height / 2];
      const [tx, ty] = c(t);
      const o = others.reduce((a, b) => (Math.hypot(c(a)[0] - tx, c(a)[1] - ty) <= Math.hypot(c(b)[0] - tx, c(b)[1] - ty) ? a : b));
      side = direction(px(t), px(o));
      list = [o];
    }
    const n = list.map((d) => d.index).sort((a, b) => a - b);
    const what = n.length === 1 ? `display ${n[0]}` : `displays ${n.slice(0, -1).join(", ")} and ${n[n.length - 1]}`;
    return `${{ right: "right of", left: "left of", below: "below", above: "above" }[side]} ${what}`;
  }

  const SNAP = 12; // screen pixels: this close to level or centred snaps to it

  // Where display r.d goes when dropped at r (desk units): the nearest place
  // touching another display, level with its top or left end, centred or
  // level with the other end when close to one of those. Returns the
  // desktop corner { x, y }, or null if every place overlaps a display.
  function snap(r, rects, sc) {
    const d = r.d;
    let best = null;
    for (const o of rects) {
      if (o.d === d) continue;
      for (const side of ["right", "left", "below", "above"]) {
        const room = across(side) ? o.h - r.h : o.w - r.w;
        let f = room === 0 ? 0.5 : Math.min(1, Math.max(0, ((across(side) ? r.y - o.y : r.x - o.x)) / room));
        for (const stop of [0, 0.5, 1]) {
          if (Math.abs((f - stop) * room) * sc <= SNAP) {
            f = stop;
            break;
          }
        }
        const c = beside(o, side, f, r.w, r.h);
        const at = beside(px(o.d), side, f, d.width, d.height);
        at.x = Math.round(at.x);
        at.y = Math.round(at.y);
        if (rects.some((q) => q.d !== d && overlaps(at, px(q.d)))) continue;
        const dist = Math.hypot(c.x - r.x, c.y - r.y);
        if (!best || dist < best.dist) best = { dist, x: at.x, y: at.y };
      }
    }
    return best && { x: best.x, y: best.y };
  }

  // "NVIDIA H.264 Encoder MFT on RTX 4070 SUPER": the adapter loses the vendor
  // word the encoder already says (and NVIDIA's "GeForce"); the title has both in full.
  function encoderOn(x) {
    let a = x.adapter;
    if (a && x.encoder) {
      const vendor = x.encoder.split(" ")[0];
      if (a.startsWith(`${vendor} `)) a = a.slice(vendor.length + 1).replace(/^GeForce /, "");
    }
    if (x.encoder && a) return `${x.encoder} on ${a}`;
    return x.encoder || a || null;
  }

  // -------------------------------------------------------------------- render

  function render() {
    if (!S) return;
    const s = S;
    const state = derive(s);
    document.body.dataset.state = state;
    renderHead(s);
    renderDesk(s, state);
    renderNow(s, state);
    renderDevices(s);
    renderSettings(s);
    renderFoot(s);
    updateRate();
    updateCountdown();
  }

  function renderHead(s) {
    const h = s.host;
    const addr = h.addresses.length ? `${esc(h.addresses[0])}:${h.port}` : `port ${h.port}, no network address`;
    setHTML($("addr"), `This PC&ensp;<b>${esc(h.name)}</b> · ${addr}`);
    $("addr").title = h.addresses.length > 1 ? `What a device connects to: ${h.addresses.join(", ")} (port ${h.port})` : "What a device connects to";
  }

  function renderDesk(s, state) {
    if (drag) return; // after the drop
    const t = target(s);
    const rects = deskRects(s);
    const boxes = [];
    for (const r of rects) {
      const d = r.d;
      const x = showing(s, d);
      let cls = "d";
      let line1;
      let line2;
      let aria;
      let attrs = "";
      if (x) {
        cls += " v lit";
        line1 = `<span class="nm">${esc(x.device)}</span>`;
        line2 = size(d.width, d.height);
        aria = `Display ${d.index}: ${x.device}, ${size(d.width, d.height)}`;
        attrs = ` data-i="${boxes.length}" title="Drag to move ${esc(x.device)}"`;
      } else if (d.is_virtual) {
        // A display of Bredvid's whose device just left (it goes in a moment).
        cls += " v off";
        line1 = '<span class="nm">Nothing connected</span>';
        line2 = `${esc(short(d.device_name))} · ${size(d.width, d.height)}`;
        aria = `Display ${d.index}: a Bredvid display, ${size(d.width, d.height)}, nothing connected`;
      } else {
        if (d.is_virtual) cls += " v off";
        const nm = d.name || (d.is_virtual ? "Virtual display" : short(d.device_name));
        // "LG ULTRAGEAR · DISPLAY1" / "2560×1440"; in a narrow box the DISPLAYn part moves to line 2 (see layoutDesk).
        const dn = esc(short(d.device_name));
        const named = d.name || d.is_virtual;
        line1 = named ? `<span class="nm">${esc(nm)}</span><span class="dn1"> · ${dn}</span>` : `<span class="nm">${esc(nm)}</span>`;
        line2 = `${named ? `<span class="dn2">${dn} · </span>` : ""}${size(d.width, d.height)}${d.primary ? " · main" : ""}`;
        aria = `Display ${d.index}: ${nm}, ${size(d.width, d.height)}${d.primary ? ", main display" : ""}`;
      }
      boxes.push({ r, html: `<div class="${cls}" role="img" aria-label="${esc(aria)}"${attrs}><span class="n" aria-hidden="true">${d.index}</span><span class="lbl" aria-hidden="true"><span>${line1}</span><span>${line2}</span></span></div>` });
    }
    // No display driver: a dashed amber place where a device's display would go.
    if (!s.driver.found && !t && rects.length) {
      const right = rects.reduce((a, b) => (a.x + a.w >= b.x + b.w ? a : b));
      const g = { x: right.x + right.w, y: right.y, w: right.w, h: Math.round((right.w * 10) / 16), gone: true };
      const n = Math.max(...s.displays.map((d) => d.index)) + 1;
      boxes.push({ r: g, html: `<div class="d v gone" role="img" aria-label="No display driver"><span class="n" aria-hidden="true">${n}</span><span class="lbl" aria-hidden="true"><span><span class="nm">No display driver</span></span></span></div>` });
    }
    let hint = "";
    const change = `${button("open_display_settings", "Change in Windows display settings", { cls: "link quiet" })}${errs.desk ? `<span class="err">${esc(errs.desk)}</span>` : ""}`;
    if (t) {
      hint = `<p class="where"><span>Now: ${esc(where(t, s.displays))}</span>${change}</p>`;
    } else if (s.sessions.length > 1) {
      // One line per device: "Pixel 10 Pro: right of display 3".
      const lines = s.sessions
        .map((x) => [x, shownOn(s, x)])
        .filter(([, d]) => d)
        .map(([x, d]) => `<span>${esc(x.device)}: <span class="nw">${esc(where(d, s.displays))}</span></span>`);
      if (lines.length) hint = `<p class="where">${lines.join("")}${change}</p>`;
    }
    const empty = !boxes.length ? '<p class="empty" style="position:absolute;left:0;top:50%;transform:translateY(-50%)">Windows reported no displays.</p>' : "";
    desk = { boxes, rects, state, map: null };
    const el = $("desk");
    setHTML(el, boxes.map((b) => b.html).join("") + hint + empty);
    layoutDesk();
  }

  const GAP = 3; // half the visual gap between displays that touch

  // Scales the desk units into the desk, flush left and centred vertically,
  // leaving the hint's column free.
  function layoutDesk() {
    if (!desk || drag) return;
    const el = $("desk");
    const nodes = el.querySelectorAll(".d");
    if (!nodes.length) return;
    const W = el.clientWidth;
    const H = el.clientHeight;
    const hint = el.querySelector(".where")?.offsetWidth + 24 || 0;
    const PAD = 22;
    const rs = desk.boxes.map((b) => b.r);
    const ext = (r) => [r.y, r.y + r.h];
    const minX = Math.min(...rs.map((r) => r.x));
    const maxX = Math.max(...rs.map((r) => r.x + r.w));
    const ys = rs.map(ext);
    const minY = Math.min(...ys.map((v) => v[0]));
    const maxY = Math.max(...ys.map((v) => v[1]));
    // At most 0.11: a 2560-pixel monitor ~280 px wide, which leaves a tablet
    // drawn to scale beside it room for its name.
    const sc = Math.max(0.005, Math.min((W - hint - 12) / (maxX - minX), (H - 2 * PAD) / (maxY - minY), 0.11));
    const top = Math.round((H - (maxY - minY) * sc) / 2);
    desk.map = { sc, minX, minY, top };
    rs.forEach((r, i) => {
      const n = nodes[i];
      if (!n) return;
      const w = r.w * sc - 2 * GAP;
      const h = r.h * sc - 2 * GAP;
      Object.assign(n.style, {
        left: `${Math.round((r.x - minX) * sc + GAP)}px`,
        top: `${Math.round(top + (r.y - minY) * sc + GAP)}px`,
        width: `${Math.round(w)}px`,
        height: `${Math.round(h)}px`,
      });
      n.classList.toggle("small", h < 92 || w < 130);
      n.classList.toggle("tiny", h < 58 || w < 96);
      n.classList.toggle("bare", h < 40 || w < 60);
      n.classList.remove("split");
      const first = n.querySelector(".lbl > span");
      if (first && n.querySelector(".dn1") && first.scrollWidth > first.clientWidth + 1) n.classList.add("split");
    });
  }

  // Dragging a device's display moves it in Windows (see snap()); Windows
  // keeps the arrangement for that set of displays.
  let drag = null; // { n, i, x0, y0, left, top, moved }

  document.addEventListener("pointerdown", (e) => {
    const n = e.target.closest("#desk .d[data-i]");
    if (!n || !api || !desk?.map || e.button !== 0 || busy.has("move_display")) return;
    drag = { n, i: Number(n.dataset.i), x0: e.clientX, y0: e.clientY, left: n.offsetLeft, top: n.offsetTop, moved: false };
    n.setPointerCapture(e.pointerId);
    n.classList.add("drag");
  });
  document.addEventListener("pointermove", (e) => {
    if (!drag) return;
    const dx = e.clientX - drag.x0;
    const dy = e.clientY - drag.y0;
    if (Math.hypot(dx, dy) > 4) drag.moved = true;
    drag.n.style.left = `${drag.left + dx}px`;
    drag.n.style.top = `${drag.top + dy}px`;
  });
  async function drop() {
    if (!drag) return;
    const { n, i, moved } = drag;
    drag = null;
    n.classList.remove("drag");
    const r = desk.boxes[i]?.r;
    const m = desk.map;
    const spot = moved && r ? snap({ ...r, x: (n.offsetLeft - GAP) / m.sc + m.minX, y: (n.offsetTop - m.top - GAP) / m.sc + m.minY }, desk.rects, m.sc) : null;
    if (!spot || (spot.x === r.d.x && spot.y === r.d.y)) {
      render(); // back where it was
      return;
    }
    // Drawn at its new place straight away; the next status has Windows' own.
    Object.assign(r.d, spot);
    await run("move_display", { device_name: r.d.device_name, x: spot.x, y: spot.y }, "desk");
    refresh();
  }
  document.addEventListener("pointerup", drop);
  // A cancelled gesture puts the display back instead of moving it.
  document.addEventListener("pointercancel", () => {
    if (drag) drag.moved = false;
    drop();
  });

  // Two or more devices: a line each, with its own Disconnect.
  function manyHTML(s, h1, err) {
    const say = `${esc(and(s.sessions.map((x) => x.device)))} are connected.`;
    const encs = [...new Set(s.sessions.map(encoderOn).filter(Boolean))];
    const facts = [`${s.sessions.length} Bredvid displays`, encs.length === 1 ? encs[0] : null].filter(Boolean).map((p) => `<span class="nw">${esc(p)}</span>`).join(" · ");
    const rows = s.sessions.map((x) => {
      const d = shownOn(s, x);
      const parts = [d ? `display ${d.index}` : null, how(x.transport), size(x.width, x.height), x.fps ? `${x.fps} fps` : null];
      const st = parts.filter(Boolean).map((p) => `<span class="nw">${esc(p)}</span>`).join(" · ");
      const label = `Disconnect ${x.device}`;
      return `<div class="ses"><i class="dot" aria-hidden="true"></i><span class="nm" title="${esc(x.device)}">${esc(x.device)}</span><span class="st" title="${esc([x.encoder, x.adapter && `on ${x.adapter}`].filter(Boolean).join(" "))}">${st}</span><b class="mb" data-rate="${esc(x.device_id)}"></b>${button("disconnect", "Disconnect", { cls: "btn sm", cmd: `disconnect:${x.device_id}`, id: x.device_id, attrs: ` aria-label="${esc(label)}"` })}</div>`;
    }).join("");
    return {
      cls: "many",
      html: `${h1(say)}<div class="a1">${button("disconnect", "Disconnect all")}</div>
<p class="facts">${facts}</p>
<div class="sessions" role="list" aria-label="Connected devices">${rows}</div>${err}`,
    };
  }

  function nowHTML(s, state) {
    const x = s.sessions[0];
    const err = errs.now ? `<p class="err" role="alert">${esc(errs.now)}</p>` : "";
    const h1 = (text) => `<h1><i class="dot" aria-hidden="true"></i><span aria-live="polite">${text}</span></h1>`;
    if (state === "streaming" && s.sessions.length > 1) return manyHTML(s, h1, err);
    // One device: Disconnect names it, so a second one connecting meanwhile keeps streaming.
    const off = (label, cls = "btn") => button("disconnect", label, { cls, cmd: x ? `disconnect:${x.device_id}` : "disconnect", id: x?.device_id || "" });
    switch (state) {
      case "streaming": {
        const t = target(s);
        const say = t ? `${esc(x.device)} is your ${ordinal(t.index)} display.` : `${esc(x.device)} is connected.`;
        const enc = encoderOn(x);
        // Lines break only between the parts.
        const facts = [how(x.transport), size(x.width, x.height), x.fps ? `${x.fps} fps` : null, enc].filter(Boolean).map((p) => `<span class="nw">${esc(p)}</span>`).join(" · ");
        const full = [x.encoder, x.adapter && `on ${x.adapter}`].filter(Boolean).join(" ");
        return {
          cls: "",
          html: `${h1(say)}<div class="a1">${off("Disconnect")}</div>
<p class="facts" title="${esc(full)}">${facts}</p>
<div class="a2 rate" title="Frames are only sent when the screen changes, so this falls to about 0.2 Mbit/s when nothing moves."><b id="mbps"></b><svg id="trace" viewBox="0 0 ${SAMPLES - 1} 32" preserveAspectRatio="none" role="img" aria-label="Bitrate over the last minute"><polygon fill="currentColor" opacity=".1" points=""/><polyline fill="none" stroke="currentColor" stroke-width="1.5" vector-effect="non-scaling-stroke" points=""/></svg></div>${err}`,
        };
      }
      case "nodriver": {
        const le = s.last_end;
        const why = le && le.error ? `<p class="more">${esc(le.device)} couldn’t connect: ${esc(le.error)}</p>` : "";
        return {
          cls: "s-warn",
          html: `${h1("Bredvid’s display driver isn’t installed.")}
<p class="facts">It makes the extra display that the tablet shows. Run Bredvid Setup again to install it.</p>
<div class="a2 acts"><span>Setup couldn’t install it?</span>${button("open_driver_help", "Why that happens")}</div>${why}${err}`,
        };
      }
      case "server":
        return {
          cls: "s-warn",
          html: `${h1("Bredvid can’t listen for devices.")}
<p class="facts">${esc(cap(s.server_error))}</p>
<p class="more">It tries again by itself every few seconds.</p>${err}`,
        };
      case "pairing":
        return pairHTML();
      case "paired":
        return pairedHTML();
      default: {
        const le = s.last_end;
        const failed = le && le.reason === "failed" && le.error;
        // The host's reasons that ask for a change in Windows display settings (another
        // size, HDR, "Extend these displays") get the button that opens them.
        const fix = failed && /display settings/.test(le.error)
          ? `<div class="a2">${button("open_display_settings", "Open display settings", { cls: "btn" })}</div>`
          : "";
        const why = failed
          ? `<p class="more">${esc(le.device)} ${le.started ? "stopped" : "couldn’t connect"}: ${esc(le.error)}</p>`
          : "";
        return {
          cls: "s-wait",
          html: `${h1("Waiting for a device.")}
<p class="facts">Plug the tablet in over USB, or open Bredvid on it on the same Wi-Fi.</p>${fix}${why}${err}`,
        };
      }
    }
  }

  function pairHTML() {
    const c = esc(pending.code);
    const grouped = c.length === 6 ? `${c.slice(0, 3)}<span class="gap"></span>${c.slice(3)}` : c;
    return {
      cls: "s-ask",
      html: `<h1><i class="dot" aria-hidden="true"></i><span aria-live="polite">${esc(pending.device)} wants to pair.</span></h1>
<div class="a1 code"><span aria-hidden="true">${grouped}</span><span class="sr">Code ${c.split("").join(" ")}</span></div>
<p class="facts">Enter this code on it.</p>
<div class="a2 left" id="left"></div>`,
    };
  }

  function pairedHTML() {
    return {
      cls: "s-ask",
      html: `<h1><i class="dot" aria-hidden="true"></i><span aria-live="polite">${esc(paired.device)} is paired.</span></h1>
<p class="facts">It connects without a code from now on.</p>`,
    };
  }

  function renderNow(s, state) {
    const now = $("now");
    const main = nowHTML(s, state);
    now.className = `now ${main.cls}`.trim();
    setHTML(now, main.html);
    // The code (or "paired") shows in a band above when something else is the main state.
    const band = $("band");
    let b = null;
    if (state !== "pairing" && state !== "paired") {
      if (pendingLeft() > 0) b = pairHTML();
      else if (pairedNow()) b = pairedHTML();
    }
    band.hidden = !b;
    if (b) {
      band.className = `now band ${b.cls}`;
      setHTML(band, b.html);
    } else {
      setHTML(band, "");
    }
  }

  function renderDevices(s) {
    let html;
    if (!s.devices.length) {
      html = s.server_error
        ? '<p class="empty">Paired devices show here again once Bredvid can listen.</p>'
        : '<p class="empty">No paired devices yet.</p>';
    } else {
      html = s.devices.map((d) => {
        let st;
        const x = d.connected ? s.sessions.find((y) => y.device_id === d.device_id) : null;
        if (x) {
          const t = shownOn(s, x);
          st = `<span class="st live">${how(x.transport)} · ${t ? `showing display ${t.index}` : "connected"}</span>`;
        } else if (d.connected) {
          st = '<span class="st live">connected</span>';
        } else {
          st = `<span class="st">last seen ${esc(ago(d.last_seen))}</span>`;
        }
        const side = confirmForget === d.device_id
          ? `<span class="ask">Forget ${esc(d.name)}?</span>${button("forget_yes", "Forget", { cls: "btn sm", cmd: "forget_device", id: d.device_id })}${button("forget_cancel", "Keep", { cls: "link quiet", cmd: "-", id: d.device_id })}`
          : `${st}${button("forget", "Forget", { cls: "link quiet", cmd: "-", id: d.device_id, attrs: ` aria-label="Forget ${esc(d.name)}"` })}`;
        return `<div class="dev"><span class="nm" title="${esc(d.name)}">${esc(d.name)}</span><span class="side">${side}</span></div>`;
      }).join("");
    }
    setHTML($("devices"), html);
    const e = $("dev-err");
    e.hidden = !errs.devices;
    e.textContent = errs.devices || "";
  }

  function renderFoot(s) {
    // The displays it made right now (one per connected device), after "ready".
    const vs = s.displays.filter((v) => v.is_virtual).map((v) => short(v.device_name));
    const drv = !s.driver.found
      ? '<span class="drv bad"><i class="dot" aria-hidden="true"></i>Bredvid display driver · not installed</span>'
      : `<span class="drv"><i class="dot" aria-hidden="true"></i>Bredvid display driver · ready${vs.length ? ` · ${esc(vs.join(", "))}` : ""}</span>`;
    const err = errs.foot ? `<span class="err">${esc(errs.foot)}</span>` : "";
    setHTML($("foot"), `${drv}<span class="r">${err}${button("open_log", "Open log", { cls: "link quiet", attrs: ` title="${esc(s.log_path)}"` })}<span>bredvid ${esc(s.host.version)}</span></span>`);
  }

  // ------------------------------------------------------------------ settings

  const set = { busy: false, again: false, want: null, dragging: false };
  const ctl = { bitrate: $("bitrate"), out: $("bitrate-out"), fps: $("fps"), usb: $("usb"), login: $("login") };
  const mbit = (kbps) => `${Number.isInteger(kbps / 1000) ? kbps / 1000 : (kbps / 1000).toFixed(1)} Mbit/s`;

  function renderSettings(s) {
    // Mid-edit (a request in flight or the slider held), the controls show the user's choice.
    const v = set.want || s.settings;
    if (!set.dragging) {
      ctl.bitrate.value = String(Math.min(50, Math.max(5, Math.round(v.bitrate_kbps / 1000))));
      ctl.out.textContent = mbit(v.bitrate_kbps);
      ctl.bitrate.setAttribute("aria-valuetext", mbit(v.bitrate_kbps));
    }
    const match = s.sessions.length === 1 ? `Match the device (${s.sessions[0].client_fps} Hz)` : "Match the device";
    if (ctl.fps.options[0].textContent !== match) ctl.fps.options[0].textContent = match;
    let custom = ctl.fps.querySelector("option[data-custom]");
    const known = [...ctl.fps.options].some((o) => !o.dataset.custom && Number(o.value) === v.fps);
    if (!known) {
      if (!custom) {
        custom = document.createElement("option");
        custom.dataset.custom = "1";
        ctl.fps.append(custom);
      }
      custom.value = String(v.fps);
      custom.textContent = `${v.fps} fps`;
    } else if (custom) custom.remove();
    ctl.fps.value = String(v.fps);
    ctl.usb.checked = v.connect_on_usb;
    ctl.login.checked = v.start_with_windows;
    const e = $("set-err");
    e.hidden = !errs.settings;
    e.textContent = errs.settings || "";
  }

  function change(patch) {
    if (!S || !api) return;
    set.want = { ...(set.want || S.settings), ...patch };
    if (set.busy) {
      set.again = true;
      return;
    }
    send();
  }

  async function send() {
    set.busy = true;
    set.again = false;
    $("settings").setAttribute("aria-busy", "true");
    try {
      const got = await api.invoke("set_settings", { settings: set.want });
      delete errs.settings;
      if (!set.again) {
        set.want = null;
        if (got && S) S.settings = got;
      }
    } catch (e) {
      errs.settings = `Couldn’t save that: ${String(e?.message ?? e)}`;
      if (!set.again) set.want = null;
      refresh();
    } finally {
      set.busy = false;
      $("settings").removeAttribute("aria-busy");
      if (set.again) send();
      else render();
    }
  }

  ctl.bitrate.addEventListener("input", () => {
    ctl.out.textContent = `${ctl.bitrate.value} Mbit/s`;
    ctl.bitrate.setAttribute("aria-valuetext", `${ctl.bitrate.value} Mbit/s`);
  });
  ctl.bitrate.addEventListener("pointerdown", () => { set.dragging = true; });
  const endDrag = () => { set.dragging = false; };
  ctl.bitrate.addEventListener("pointerup", endDrag);
  ctl.bitrate.addEventListener("pointercancel", endDrag);
  ctl.bitrate.addEventListener("change", () => {
    set.dragging = false;
    change({ bitrate_kbps: Number(ctl.bitrate.value) * 1000 });
  });
  ctl.fps.addEventListener("change", () => change({ fps: Number(ctl.fps.value) }));
  ctl.usb.addEventListener("change", () => change({ connect_on_usb: ctl.usb.checked }));
  ctl.login.addEventListener("change", () => change({ start_with_windows: ctl.login.checked }));

  // ------------------------------------------------------- bitrate and countdown

  function updateRate() {
    // Several devices: each line has its own figure.
    for (const el of document.querySelectorAll("[data-rate]")) {
      const r = rates[el.dataset.rate];
      const v = r?.samples[r.samples.length - 1];
      el.textContent = v === undefined ? "– Mbit/s" : `${v.toFixed(1)} Mbit/s`;
      el.classList.toggle("none", v === undefined);
    }
    const b = $("mbps");
    if (!b || !S?.sessions.length) return;
    const one = rates[S.sessions[0].device_id] || { samples: [], fps: null };
    const samples = one.samples;
    const lastFps = one.fps;
    const last = samples[samples.length - 1];
    b.textContent = last === undefined ? "– Mbit/s" : `${last.toFixed(1)} Mbit/s`;
    b.classList.toggle("none", last === undefined);
    const rate = b.parentElement;
    if (lastFps !== null) rate.dataset.fps = lastFps;
    const svg = $("trace");
    const target = S.sessions[0].bitrate_kbps / 1000;
    const top = Math.max(target * 1.1, ...samples.map((v) => v * 1.05), 1);
    const off = SAMPLES - samples.length;
    const pts = samples.map((v, i) => `${off + i},${(30 - (v / top) * 28).toFixed(1)}`).join(" ");
    svg.querySelector("polyline").setAttribute("points", pts);
    svg.querySelector("polygon").setAttribute("points", samples.length ? `${off},32 ${pts} ${SAMPLES - 1},32` : "");
    const peak = samples.length ? Math.max(...samples).toFixed(1) : null;
    svg.setAttribute("aria-label", peak ? `Bitrate over the last minute, peak ${peak} Mbit/s` : "Bitrate over the last minute");
  }

  function updateCountdown() {
    const el = $("left");
    if (!el || !pending) return;
    const n = pendingLeft();
    el.textContent = `${Math.floor(n / 60)}:${String(n % 60).padStart(2, "0")} left`;
  }

  setInterval(() => {
    if (pending && pendingLeft() <= 0) {
      pending = null;
      render();
    } else updateCountdown();
    if (paired && !pairedNow()) {
      paired = null;
      render();
    }
  }, 250);
  // "last seen 5 minutes ago" ages without any status event.
  setInterval(render, 30000);

  // --------------------------------------------------------------- the events

  function syncPending(pc) {
    if (!pc) {
      // A snapshot taken just before a pair-request mustn't hide its code.
      if (pending && Date.now() - pending.eventAt < 1500) return;
      pending = null;
      return;
    }
    if (paired && paired.code === pc.code && pairedNow()) return; // stale, already paired
    if (pc.expires_in_s <= 0) {
      pending = null;
      return;
    }
    const deadline = Date.now() + pc.expires_in_s * 1000;
    if (!pending || pending.code !== pc.code || pending.device !== pc.device || Math.abs(pending.deadline - deadline) > 1500) {
      pending = { device: pc.device, code: pc.code, deadline, eventAt: pending?.code === pc.code ? pending.eventAt : 0 };
    }
  }

  function apply(s) {
    if (!s) return;
    const next = {};
    for (const x of s.sessions) {
      const r = rates[x.device_id];
      next[x.device_id] = r && r.since === x.since ? r : { since: x.since, samples: [], fps: null };
    }
    rates = next;
    if (confirmForget && !s.devices.some((d) => d.device_id === confirmForget)) confirmForget = null;
    syncPending(s.pending_code);
    S = s;
    render();
  }

  function onStats(p) {
    const r = rates[p.device_id];
    if (!r) return;
    r.samples.push(Number(p.mbps) || 0);
    if (r.samples.length > SAMPLES) r.samples.splice(0, r.samples.length - SAMPLES);
    r.fps = p.fps;
    updateRate();
  }

  function onPairRequest(p) {
    pending = { device: p.device, code: p.code, deadline: Date.now() + p.expires_in_s * 1000, eventAt: Date.now() };
    paired = null;
    render();
  }

  function onPaired(p) {
    paired = { device: p.device, code: pending?.code, until: Date.now() + PAIRED_FOR_MS };
    pending = null;
    render();
  }

  window.addEventListener("resize", layoutDesk);
  if (window.ResizeObserver) new ResizeObserver(layoutDesk).observe($("desk"));
  // No browser menu (Back, Reload, Inspect) on right-click, except to copy a selection.
  document.addEventListener("contextmenu", (e) => {
    if (!String(window.getSelection())) e.preventDefault();
  });

  // ------------------------------------------------------------------- start

  function loadScript(src) {
    return new Promise((resolve, reject) => {
      const el = document.createElement("script");
      el.src = src;
      el.onload = resolve;
      el.onerror = () => reject(new Error(`couldn't load ${src}`));
      document.head.append(el);
    });
  }

  function fatal(text) {
    const now = $("now");
    now.className = "now s-warn";
    now.innerHTML = `<h1><i class="dot"></i><span>Bredvid’s window couldn’t start.</span></h1><p class="facts">${esc(text)}</p>`;
  }

  async function start() {
    const T = window.__TAURI__;
    if (T) {
      api = { invoke: (c, a) => T.core.invoke(c, a), listen: (n, cb) => T.event.listen(n, cb) };
    } else {
      await loadScript("fake.js");
      const fake = window.__BREDVID_FAKE__;
      await fake.load();
      clockOffsetMs = fake.clockOffsetMs;
      api = fake;
    }
    // Listen first so nothing between the snapshot and the listeners is lost.
    await Promise.all([
      api.listen("status", (e) => apply(e.payload)),
      api.listen("stats", (e) => onStats(e.payload)),
      api.listen("pair-request", (e) => onPairRequest(e.payload)),
      api.listen("paired", (e) => onPaired(e.payload)),
    ]);
    apply(await api.invoke("get_state"));
  }

  start().catch((e) => {
    console.error("start failed:", e);
    fatal(String(e?.message ?? e));
  });
})();
