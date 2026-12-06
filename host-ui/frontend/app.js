// Bredvid's window: renders the host's Status (plan/host-ui.md) in the
// mock's design and calls its commands. Plain script, no build step.
//
// Inside the app it talks to window.__TAURI__. Outside (a browser, for
// screenshots) it loads fake.js, which serves fixtures/<name>.json:
//   index.html?fixture=streaming|mismatch|waiting|nodriver|pairing|port-in-use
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
  let samples = []; // Mbit/s from "stats"
  let lastFps = null;
  let sessionKey = null; // device_id + since: a new session clears the trace
  let desk = null; // what layoutDesk() places

  // ---------------------------------------------------------------- commands

  async function run(cmd, args, place) {
    if (busy.has(cmd)) return undefined;
    busy.add(cmd);
    delete errs[place];
    render();
    try {
      return await api.invoke(cmd, args);
    } catch (e) {
      errs[place] = String(e?.message ?? e);
      return undefined;
    } finally {
      busy.delete(cmd);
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
    disconnect: async () => {
      await run("disconnect", undefined, "now");
      refresh();
    },
    open_display_settings: (el) => run("open_display_settings", undefined, el.closest(".desk") ? "desk" : "now"),
    open_vdd_page: () => run("open_vdd_page", undefined, "now"),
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

  const fits = (x) => !x.display || (x.width === x.client_width && x.height === x.client_height);
  const pendingLeft = () => (pending ? Math.max(0, Math.ceil((pending.deadline - Date.now()) / 1000)) : 0);
  const pairedNow = () => paired && Date.now() < paired.until;

  // plan/host-ui.md "States the frontend derives"; the code also shows while
  // something else is the main state (in the band above it).
  function derive(s) {
    if (s.server_error) return "server";
    if (s.session) return fits(s.session) ? "streaming" : "mismatch";
    if (!s.driver.found) return "nodriver";
    if (pendingLeft() > 0) return "pairing";
    if (pairedNow()) return "paired";
    return "waiting";
  }

  // The display the tablet shows: the session's, or (idle) the virtual one.
  function target(s) {
    if (s.session) return s.session.display ? s.displays.find((d) => d.device_name === s.session.display) || null : null;
    return s.displays.find((d) => d.is_virtual) || null;
  }

  // "right of display 2", "below displays 1 and 2", from desktop coordinates.
  function where(t, all) {
    const others = all.filter((d) => d !== t);
    if (!others.length) return "the only display";
    const TOL = 8;
    const sides = { right: [], left: [], below: [], above: [] };
    for (const o of others) {
      const v = Math.min(t.y + t.height, o.y + o.height) - Math.max(t.y, o.y);
      const h = Math.min(t.x + t.width, o.x + o.width) - Math.max(t.x, o.x);
      if (v > 0 && Math.abs(t.x - (o.x + o.width)) <= TOL) sides.right.push(o);
      else if (v > 0 && Math.abs(t.x + t.width - o.x) <= TOL) sides.left.push(o);
      else if (h > 0 && Math.abs(t.y - (o.y + o.height)) <= TOL) sides.below.push(o);
      else if (h > 0 && Math.abs(t.y + t.height - o.y) <= TOL) sides.above.push(o);
    }
    let side = null;
    for (const k of ["right", "left", "below", "above"]) {
      if (sides[k].length && (!side || sides[k].length > sides[side].length)) side = k;
    }
    let list;
    if (side) list = sides[side];
    else {
      // Not touching any: the nearest one, by the direction between centres.
      const c = (d) => [d.x + d.width / 2, d.y + d.height / 2];
      const [tx, ty] = c(t);
      const o = others.reduce((a, b) => (Math.hypot(c(a)[0] - tx, c(a)[1] - ty) <= Math.hypot(c(b)[0] - tx, c(b)[1] - ty) ? a : b));
      const [dx, dy] = [tx - c(o)[0], ty - c(o)[1]];
      side = Math.abs(dx) >= Math.abs(dy) ? (dx > 0 ? "right" : "left") : dy > 0 ? "below" : "above";
      list = [o];
    }
    const n = list.map((d) => d.index).sort((a, b) => a - b);
    const what = n.length === 1 ? `display ${n[0]}` : `displays ${n.slice(0, -1).join(", ")} and ${n[n.length - 1]}`;
    return `${{ right: "right of", left: "left of", below: "below", above: "above" }[side]} ${what}`;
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
    const t = target(s);
    const x = s.session;
    const rects = s.displays.map((d) => ({ d, x: d.x, y: d.y, w: d.width, h: d.height }));
    const boxes = [];
    for (const r of rects) {
      const d = r.d;
      let cls = "d";
      let line1;
      let line2;
      let ghost = "";
      let aria;
      if (d === t && x) {
        cls += " v lit";
        line1 = `<span class="nm">${esc(x.device)}</span>`;
        line2 = fits(x) ? size(d.width, d.height) : `${size(d.width, d.height)}, stretched to fit`;
        aria = `Display ${d.index}: ${x.device}, ${size(d.width, d.height)}${fits(x) ? "" : `, stretched to the tablet's ${size(x.client_width, x.client_height)}`}`;
        if (!fits(x)) {
          // The tablet's real shape at this width, dashed amber.
          r.ghost = x.client_height / x.client_width;
          ghost = '<span class="ghost"></span>';
        }
      } else if (d === t) {
        cls += " v off";
        line1 = '<span class="nm">Nothing connected</span>';
        line2 = `${esc(short(d.device_name))} · ${size(d.width, d.height)}`;
        aria = `Display ${d.index}: the virtual display, ${size(d.width, d.height)}, nothing connected`;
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
      boxes.push({ r, html: `<div class="${cls}" role="img" aria-label="${esc(aria)}">${ghost}<span class="n" aria-hidden="true">${d.index}</span><span class="lbl" aria-hidden="true"><span>${line1}</span><span>${line2}</span></span></div>` });
    }
    // No virtual display: a dashed amber place where it would be.
    if (!s.driver.found && !t && rects.length) {
      const right = rects.reduce((a, b) => (a.x + a.w >= b.x + b.w ? a : b));
      const g = { x: right.x + right.w, y: right.y, w: right.w, h: Math.round((right.w * 10) / 16), gone: true };
      const n = Math.max(...s.displays.map((d) => d.index)) + 1;
      boxes.push({ r: g, html: `<div class="d v gone" role="img" aria-label="No virtual display"><span class="n" aria-hidden="true">${n}</span><span class="lbl" aria-hidden="true"><span><span class="nm">No virtual display</span></span></span></div>` });
    }
    let hint = "";
    if (t) {
      hint = `<p class="where"><span>Now: ${esc(where(t, s.displays))}</span>${button("open_display_settings", "Change in Windows display settings", { cls: "link quiet" })}${errs.desk ? `<span class="err">${esc(errs.desk)}</span>` : ""}</p>`;
    }
    const empty = !boxes.length ? '<p class="empty" style="position:absolute;left:0;top:50%;transform:translateY(-50%)">Windows reported no displays.</p>' : "";
    desk = { boxes, up: false, state };
    const el = $("desk");
    setHTML(el, boxes.map((b) => b.html).join("") + hint + empty);
    layoutDesk();
  }

  // Scales the real desktop coordinates into the desk, flush left and centred
  // vertically, leaving the hint's column free.
  function layoutDesk() {
    if (!desk) return;
    const el = $("desk");
    const nodes = el.querySelectorAll(".d");
    if (!nodes.length) return;
    const W = el.clientWidth;
    const H = el.clientHeight;
    const hint = el.querySelector(".where")?.offsetWidth + 24 || 0;
    const PAD = 22;
    const rs = desk.boxes.map((b) => b.r);
    // A ghost hangs off the bottom of its display (or the top, if it's above the rest).
    const ext = (r) => {
      if (!r.ghost) return [r.y, r.y + r.h];
      const gh = r.w * r.ghost;
      const others = rs.filter((o) => o !== r);
      r.up = others.length > 0 && others.every((o) => r.y + r.h <= o.y + 1);
      return r.up ? [Math.min(r.y, r.y + r.h - gh), r.y + r.h] : [r.y, Math.max(r.y + r.h, r.y + gh)];
    };
    const minX = Math.min(...rs.map((r) => r.x));
    const maxX = Math.max(...rs.map((r) => r.x + r.w));
    const ys = rs.map(ext);
    const minY = Math.min(...ys.map((v) => v[0]));
    const maxY = Math.max(...ys.map((v) => v[1]));
    const sc = Math.max(0.005, Math.min((W - hint - 12) / (maxX - minX), (H - 2 * PAD) / (maxY - minY), 0.09));
    const top = Math.round((H - (maxY - minY) * sc) / 2);
    const GAP = 3; // half the visual gap between displays that touch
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
      n.classList.remove("split");
      const first = n.querySelector(".lbl > span");
      if (first && n.querySelector(".dn1") && first.scrollWidth > first.clientWidth + 1) n.classList.add("split");
      const g = n.querySelector(".ghost");
      if (g) {
        g.style.height = `${Math.round(r.w * r.ghost * sc - 2 * GAP + 2)}px`;
        g.classList.toggle("up", !!r.up);
      }
    });
  }

  function nowHTML(s, state) {
    const x = s.session;
    const err = errs.now ? `<p class="err" role="alert">${esc(errs.now)}</p>` : "";
    const h1 = (text) => `<h1><i class="dot" aria-hidden="true"></i><span aria-live="polite">${text}</span></h1>`;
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
          html: `${h1(say)}<div class="a1">${button("disconnect", "Disconnect")}</div>
<p class="facts" title="${esc(full)}">${facts}</p>
<div class="a2 rate" title="Frames are only sent when the screen changes, so this falls to about 0.2 Mbit/s when nothing moves."><b id="mbps"></b><svg id="trace" viewBox="0 0 ${SAMPLES - 1} 32" preserveAspectRatio="none" role="img" aria-label="Bitrate over the last minute"><polygon fill="currentColor" opacity=".1" points=""/><polyline fill="none" stroke="currentColor" stroke-width="1.5" vector-effect="non-scaling-stroke" points=""/></svg></div>${err}`,
        };
      }
      case "mismatch": {
        const disp = esc(short(x.display));
        const want = size(x.client_width, x.client_height);
        // Matching on: it was tried and didn't work (the log says why). Off: the user's choice.
        const more = s.settings.match_resolution
          ? `Bredvid couldn’t switch ${disp} to ${want} by itself (Open log says why). Set it there, or connect again to retry.`
          : `Set ${disp} to ${want} there, or turn on “Match the device’s resolution” below and connect again.`;
        return {
          cls: "s-warn",
          html: `${h1(`${esc(x.device)} is showing a stretched picture.`)}<div class="a1">${button("disconnect", "Disconnect")}</div>
<p class="facts">${disp} is ${size(x.width, x.height)} and the tablet is ${want}, so text looks soft.</p>
<div class="a2">${button("open_display_settings", "Open display settings", { cls: "btn pri" })}</div>
<p class="more">${more}</p>${err}`,
        };
      }
      case "nodriver": {
        const le = s.last_end;
        const why = le && le.error ? `<p class="more">${esc(le.device)} couldn’t connect: ${esc(le.error)}</p>` : "";
        return {
          cls: "s-warn",
          html: `${h1("Bredvid’s virtual display isn’t installed.")}
<p class="facts">It makes the extra display that the tablet shows. Run Bredvid Setup again to install it.</p>
<div class="a2 acts"><span>installing it by hand?</span>${button("open_vdd_page", "Driver download page")}</div>${why}${err}`,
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
        const failed = le && le.reason === "failed" && le.error
          ? `<p class="more">${esc(le.device)} ${le.started ? "stopped" : "couldn’t connect"}: ${esc(le.error)}</p>`
          : "";
        return {
          cls: "s-wait",
          html: `${h1("Waiting for a device.")}
<p class="facts">Plug the tablet in over USB, or open Bredvid on it on the same Wi-Fi.</p>${failed}${err}`,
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
    const x = s.session;
    let html;
    if (!s.devices.length) {
      html = s.server_error
        ? '<p class="empty">Paired devices show here again once Bredvid can listen.</p>'
        : '<p class="empty">No paired devices yet.</p>';
    } else {
      html = s.devices.map((d) => {
        let st;
        if (d.connected && x && x.device_id === d.device_id) {
          const t = target(s);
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
    const d = s.driver;
    const drv = d.found
      ? `<span class="drv"><i class="dot" aria-hidden="true"></i>Virtual display · ready · ${esc(short(d.device_name))}</span>`
      : '<span class="drv bad"><i class="dot" aria-hidden="true"></i>Virtual display · not found</span>';
    const err = errs.foot ? `<span class="err">${esc(errs.foot)}</span>` : "";
    setHTML($("foot"), `${drv}<span class="r">${err}${button("open_log", "Open log", { cls: "link quiet", attrs: ` title="${esc(s.log_path)}"` })}<span>bredvid ${esc(s.host.version)}</span></span>`);
  }

  // ------------------------------------------------------------------ settings

  const set = { busy: false, again: false, want: null, dragging: false };
  const ctl = { bitrate: $("bitrate"), out: $("bitrate-out"), fps: $("fps"), match: $("match"), usb: $("usb"), login: $("login") };
  const mbit = (kbps) => `${Number.isInteger(kbps / 1000) ? kbps / 1000 : (kbps / 1000).toFixed(1)} Mbit/s`;

  function renderSettings(s) {
    // Mid-edit (a request in flight or the slider held), the controls show the user's choice.
    const v = set.want || s.settings;
    if (!set.dragging) {
      ctl.bitrate.value = String(Math.min(50, Math.max(5, Math.round(v.bitrate_kbps / 1000))));
      ctl.out.textContent = mbit(v.bitrate_kbps);
      ctl.bitrate.setAttribute("aria-valuetext", mbit(v.bitrate_kbps));
    }
    const match = s.session ? `Match the device (${s.session.client_fps} Hz)` : "Match the device";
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
    ctl.match.checked = v.match_resolution;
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
  ctl.match.addEventListener("change", () => change({ match_resolution: ctl.match.checked }));
  ctl.usb.addEventListener("change", () => change({ connect_on_usb: ctl.usb.checked }));
  ctl.login.addEventListener("change", () => change({ start_with_windows: ctl.login.checked }));

  // ------------------------------------------------------- bitrate and countdown

  function updateRate() {
    const b = $("mbps");
    if (!b) return;
    const last = samples[samples.length - 1];
    b.textContent = last === undefined ? "– Mbit/s" : `${last.toFixed(1)} Mbit/s`;
    b.classList.toggle("none", last === undefined);
    const rate = b.parentElement;
    if (lastFps !== null) rate.dataset.fps = lastFps;
    const svg = $("trace");
    const target = S?.session ? S.session.bitrate_kbps / 1000 : 20;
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
    const key = s.session ? `${s.session.device_id}@${s.session.since}` : null;
    if (key !== sessionKey) {
      samples = [];
      lastFps = null;
      sessionKey = key;
    }
    if (confirmForget && !s.devices.some((d) => d.device_id === confirmForget)) confirmForget = null;
    syncPending(s.pending_code);
    S = s;
    render();
  }

  function onStats(p) {
    if (!S?.session) return;
    samples.push(Number(p.mbps) || 0);
    if (samples.length > SAMPLES) samples.splice(0, samples.length - SAMPLES);
    lastFps = p.fps;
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
