// ----- welcome splash (runs first so the animation starts right away) -----
(function splash() {
  // apply the saved theme now so the splash isn't the wrong color for a moment
  try { document.documentElement.setAttribute("data-theme", localStorage.getItem("decoy-theme") || "signal"); } catch {}

  const sp = document.getElementById("splash");
  if (!sp) return;
  const title = document.getElementById("sp-title");
  const text = title.textContent;
  title.textContent = "";
  [...text].forEach((ch, i) => {
    const s = document.createElement("span");
    s.textContent = ch === " " ? "\u00a0" : ch;
    s.style.setProperty("--i", i);
    title.appendChild(s);
  });

  let done = false;
  const leave = () => {
    if (done) return;
    done = true;
    sp.classList.add("leaving");
    setTimeout(() => sp.classList.add("gone"), 800);
  };
  setTimeout(leave, 3100);                 // auto-dismiss
  sp.addEventListener("click", leave);     // click anywhere to skip
  document.addEventListener("keydown", leave, { once: true });
})();

// ----- in-app logging (so the Logs tab shows what's breaking) -----
const LOG = [];
function fmt(x) { if (typeof x === "string") return x; try { return JSON.stringify(x); } catch { return String(x); } }
function pushLog(src, level, msg) {
  const line = { t: new Date().toLocaleTimeString(), src, level, msg };
  LOG.push(line);
  if (LOG.length > 1000) LOG.shift();
  const body = document.getElementById("log-body");
  if (body) {
    const d = document.createElement("div");
    d.className = `log-line src-${src} log-${level}`;
    d.textContent = `${line.t}  ${src}  ${msg}`;
    body.appendChild(d);
    while (body.children.length > 1000) body.removeChild(body.firstChild);
    body.scrollTop = body.scrollHeight;
  }
}
["log", "info", "warn", "error"].forEach((k) => {
  const orig = console[k].bind(console);
  console[k] = (...a) => { orig(...a); pushLog("js", k === "info" ? "log" : k, a.map(fmt).join(" ")); };
});
window.addEventListener("error", (e) => pushLog("js", "error", `${e.message}${e.filename ? ` (${e.filename.split("/").pop()}:${e.lineno})` : ""}`));
window.addEventListener("unhandledrejection", (e) => pushLog("js", "error", "promise: " + fmt(e.reason && e.reason.message || e.reason)));

// ----- bridge to the native side (falls back to a mock so the ui also opens in a plain browser) -----
// desktop: pywebview exposes api.py as window.pywebview.api.<name>(...)
// iphone:  the swift app answers window.webkit.messageHandlers.decoy.postMessage({name, args})
const iosBridge = () => window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.decoy;
const IS_IOS = !!iosBridge();
// rust desktop app (wry): window.ipc.postMessage({id,name,args}), answered by window.__decoyReply
const IS_RUST = !IS_IOS && !!(window.__DECOY_RUST__ && window.ipc && window.ipc.postMessage);
if (IS_RUST) document.documentElement.classList.add("rust");
let rustSeq = 0;
const rustWaiting = new Map();
window.__decoyReply = (id, result) => {
  const done = rustWaiting.get(id);
  if (done) { rustWaiting.delete(id); done(result); }
};
const hasNative = () => IS_IOS || IS_RUST || (window.pywebview && window.pywebview.api);
const NOISY = new Set(["status", "logs", "jitter", "last_location", "setup_status", "iphone_status", "iphone_answer"]);  // skip these in the log, too chatty
const bridge = new Proxy({}, {
  get(_t, name) {
    return (...args) => {
      let p;
      if (IS_IOS) {
        p = iosBridge().postMessage({ name, args });
      } else if (IS_RUST) {
        p = new Promise((resolve) => {
          const id = ++rustSeq;
          rustWaiting.set(id, resolve);
          window.ipc.postMessage(JSON.stringify({ id, name, args }));
        });
      } else if (hasNative()) {
        p = window.pywebview.api[name](...args);
      } else {
        let r = { ok: true };
        if (name === "status") r = { state: "disconnected", info: {} };
        else if (name === "list_spots") r = [];
        else if (name === "last_location") r = lastFix;
        else if (name === "logs") r = [];
        p = Promise.resolve(r);
      }
      if (!NOISY.has(name)) {
        Promise.resolve(p)
          .then((r) => pushLog("call", "log", `${name}(${args.map(fmt).join(", ")}) -> ${fmt(r)}`))
          .catch((e) => pushLog("call", "error", `${name} failed: ${fmt(e)}`));
      }
      return p;
    };
  },
});

// ----- map (clamped so you can't scroll into a sea of repeated worlds) -----
const PORTLAND = [45.5152, -122.6784];
const WORLD = L.latLngBounds([-85, -180], [85, 180]);
const map = L.map("map", {
  zoomControl: true,
  attributionControl: true,
  minZoom: 3,
  maxBounds: WORLD,
  maxBoundsViscosity: 1.0,
  worldCopyJump: false,
}).setView(PORTLAND, 12);
map.zoomControl.setPosition("bottomright");

L.tileLayer("https://tile.openstreetmap.org/{z}/{x}/{y}.png", {
  maxZoom: 19,
  noWrap: true,          // don't tile the world sideways forever
  bounds: WORLD,
  attribution: "© OpenStreetMap contributors",
}).addTo(map);

// ----- state -----
let tab = "position";
let beacon = null;
let speedMode = "walk";
let route = [];
let routeLine = null;
let travelling = false;
let lastFix = null;          // last coords we committed (for mock + jitter base)
let jitterTimer = null, jitterBase = null;

const cssVar = (n) => getComputedStyle(document.documentElement).getPropertyValue(n).trim();

// ----- markers -----
function beaconIcon(drop) {
  return L.divIcon({
    className: "",
    html: `<div class="beacon ${drop ? "drop" : ""}"><div class="ring"></div><div class="core"></div></div>`,
    iconSize: [20, 20], iconAnchor: [10, 10],
  });
}
function placeBeacon(lat, lon, drop = true) {
  if (beacon) map.removeLayer(beacon);
  beacon = L.marker([lat, lon], { icon: beaconIcon(drop), interactive: false }).addTo(map);
  setReadout(lat, lon);
}

// ----- the main move -----
async function setLocation(lat, lon, { pan = true } = {}) {
  stopTravelUi();
  placeBeacon(lat, lon, true);
  jitterBase = { lat, lon };
  lastFix = { lat, lon };
  if (pan) map.panTo([lat, lon], { animate: true });
  setTelemetry("Placing", false);

  const res = await bridge.set_location(lat, lon);
  if (res.ok) {
    setTelemetry("Spoofing", true);
    enable("save-cur"); enable("restore"); enable("copy-cur");
  } else {
    setTelemetry("Idle", false);
    toast(res.error || "couldn't reach the phone", true);
  }
}

async function restore() {
  const res = await bridge.clear_location();
  if (res.ok) {
    if (beacon) { map.removeLayer(beacon); beacon = null; }
    setReadout(null, null);
    setTelemetry("Idle", false);
    el("jitter").checked = false; stopJitter(); jitterBase = null; lastFix = null;
    disable("restore"); disable("save-cur"); disable("copy-cur");
    toast("back on real GPS");
  } else {
    toast(res.error || "couldn't restore", true);
  }
}

// ----- readouts -----
function setReadout(lat, lon) {
  el("cur-lat").textContent = lat == null ? "—" : lat.toFixed(6);
  el("cur-lon").textContent = lon == null ? "—" : lon.toFixed(6);
  el("tele-lat").textContent = lat == null ? "--.----" : lat.toFixed(5);
  el("tele-lon").textContent = lon == null ? "--.----" : lon.toFixed(5);
}
function setTelemetry(label, active) {
  el("tele-label").textContent = label;
  el("tele-dot").classList.toggle("active", !!active);
}

// ----- manual coordinate entry -----
function goCoords() {
  const la = parseFloat(el("in-lat").value), lo = parseFloat(el("in-lon").value);
  if (!isFinite(la) || !isFinite(lo) || la < -90 || la > 90 || lo < -180 || lo > 180) {
    return toast("enter a valid lat (-90 to 90) and lon (-180 to 180)", true);
  }
  map.setView([la, lo], 15, { animate: true });
  setLocation(la, lo, { pan: false });
}
el("go-coord").onclick = goCoords;
["in-lat", "in-lon"].forEach((id) => el(id).addEventListener("keydown", (e) => { if (e.key === "Enter") goCoords(); }));

// ----- copy -----
el("copy-cur").onclick = async () => {
  const last = await bridge.last_location();
  if (!last) return;
  const txt = `${last.lat.toFixed(6)}, ${last.lon.toFixed(6)}`;
  try { await navigator.clipboard.writeText(txt); toast("copied " + txt); }
  catch { toast(txt); }
};

// ----- gps drift (jitter) -----
el("jitter").onchange = (e) => {
  if (e.target.checked) startJitter(); else stopJitter();
};
function startJitter() {
  if (!jitterBase) { toast("set a position first"); el("jitter").checked = false; return; }
  stopJitter();
  jitterTimer = setInterval(() => {
    if (travelling || !jitterBase) return;
    const d = () => (Math.random() - 0.5) * 0.00009;  // ~ up to ~5m wobble
    const la = jitterBase.lat + d(), lo = jitterBase.lon + d();
    placeBeacon(la, lo, false);
    lastFix = { lat: la, lon: lo };
    bridge.jitter(la, lo);
  }, 2500);
}
function stopJitter() { if (jitterTimer) { clearInterval(jitterTimer); jitterTimer = null; } }

// ----- search (nominatim) -----
let searchTimer = null;
el("search").addEventListener("input", (e) => {
  const q = e.target.value.trim();
  clearTimeout(searchTimer);
  if (q.length < 3) return closeResults();
  searchTimer = setTimeout(() => runSearch(q), 350);
});
async function runSearch(q) {
  try {
    const url = `https://nominatim.openstreetmap.org/search?format=json&limit=5&q=${encodeURIComponent(q)}`;
    const r = await fetch(url, { headers: { "Accept-Language": "en" } });
    renderResults(await r.json());
  } catch { closeResults(); }
}
function renderResults(items) {
  const box = el("results");
  if (!items.length) return closeResults();
  box.innerHTML = items.map((it) => {
    const parts = it.display_name.split(",");
    const title = parts.shift();
    return `<div class="result" data-lat="${it.lat}" data-lon="${it.lon}">
      <div>${esc(title)}</div><div class="sub">${esc(parts.join(",").trim())}</div></div>`;
  }).join("");
  box.classList.add("open");
  box.querySelectorAll(".result").forEach((r) => {
    r.onclick = () => {
      const lat = parseFloat(r.dataset.lat), lon = parseFloat(r.dataset.lon);
      el("search").value = ""; closeResults();
      map.setView([lat, lon], 15, { animate: true });
      setLocation(lat, lon, { pan: false });
    };
  });
}
function closeResults() { el("results").classList.remove("open"); el("results").innerHTML = ""; }
document.addEventListener("click", (e) => { if (!e.target.closest(".search")) closeResults(); });

// ----- map clicks -----
map.on("click", (e) => {
  const { lat, lng } = e.latlng;
  if (tab === "travel") addWaypoint(lat, lng);
  else setLocation(lat, lng, { pan: false });
});

// ----- tabs -----
document.querySelectorAll(".tab").forEach((t) => {
  t.onclick = () => {
    tab = t.dataset.tab;
    document.querySelectorAll(".tab").forEach((x) => x.classList.toggle("is-active", x === t));
    document.querySelectorAll(".pane").forEach((p) => p.classList.toggle("is-active", p.dataset.pane === tab));
  };
});

// ----- collapse / reveal / recenter -----
el("collapse").onclick = () => { el("console").classList.add("hidden"); el("reveal").classList.add("show"); };
el("reveal").onclick = () => { el("console").classList.remove("hidden"); el("reveal").classList.remove("show"); };
el("recenter").onclick = () => {
  if (beacon) map.setView(beacon.getLatLng(), Math.max(map.getZoom(), 13), { animate: true });
  else toast("no decoy placed yet");
};

// ----- themes -----
function applyTheme(name) {
  document.documentElement.setAttribute("data-theme", name);
  try { localStorage.setItem("decoy-theme", name); } catch {}
  document.querySelectorAll(".swatch").forEach((s) => s.classList.toggle("on", s.dataset.theme === name));
  if (routeLine) routeLine.setStyle({ color: cssVar("--signal") || "#ff5c4d" });
}
document.querySelectorAll(".swatch").forEach((s) => { s.onclick = () => applyTheme(s.dataset.theme); });

// ----- position actions -----
el("restore").onclick = restore;
el("save-cur").onclick = async () => {
  const last = await bridge.last_location();
  if (!last) return toast("set a position first", true);
  const name = prompt("Name this spot", "My spot");
  if (name === null) return;
  await bridge.add_spot(name, last.lat, last.lon);
  loadSpots();
  toast("spot saved");
};

// ----- spots -----
async function loadSpots() {
  const spots = await bridge.list_spots();
  const box = el("spot-list");
  if (!spots.length) {
    box.innerHTML = `<div class="spot-empty">No saved spots yet.<br>Drop a decoy, then hit "Save this spot".</div>`;
    return;
  }
  box.innerHTML = spots.map((s) => `
    <div class="spot" data-id="${s.id}" data-lat="${s.lat}" data-lon="${s.lon}">
      <span class="pin"></span>
      <span class="label"><span class="t">${esc(s.name)}</span>
        <span class="c">${s.lat.toFixed(4)}, ${s.lon.toFixed(4)}</span></span>
      <button class="del" title="Delete">×</button>
    </div>`).join("");
  box.querySelectorAll(".spot").forEach((row) => {
    const lat = parseFloat(row.dataset.lat), lon = parseFloat(row.dataset.lon);
    row.onclick = (e) => {
      if (e.target.classList.contains("del")) return;
      map.setView([lat, lon], 15, { animate: true });
      setLocation(lat, lon, { pan: false });
    };
    row.querySelector(".del").onclick = async () => { await bridge.remove_spot(row.dataset.id); loadSpots(); };
  });
}

// ----- travel -----
document.querySelectorAll("#speed button").forEach((b) => {
  b.onclick = () => {
    speedMode = b.dataset.mode;
    document.querySelectorAll("#speed button").forEach((x) => x.classList.toggle("is-active", x === b));
  };
});
function addWaypoint(lat, lon) {
  const m = L.marker([lat, lon], {
    icon: L.divIcon({ className: "", html: `<div class="waypoint"></div>`, iconSize: [10, 10], iconAnchor: [5, 5] }),
  }).addTo(map);
  route.push({ lat, lon, marker: m });
  drawRoute();
  el("route-pts").textContent = `${route.length} point${route.length === 1 ? "" : "s"}`;
  el("travel-go").disabled = route.length < 2 || travelling;
}
function drawRoute() {
  if (routeLine) map.removeLayer(routeLine);
  if (route.length < 2) return;
  routeLine = L.polyline(route.map((p) => [p.lat, p.lon]), {
    color: cssVar("--signal") || "#ff5c4d", weight: 2.5, opacity: .85, dashArray: "1 8", lineCap: "round",
  }).addTo(map);
}
el("route-clear").onclick = clearRoute;
function clearRoute() {
  route.forEach((p) => map.removeLayer(p.marker));
  route = [];
  if (routeLine) { map.removeLayer(routeLine); routeLine = null; }
  el("route-pts").textContent = "0 points";
  el("travel-go").disabled = true;
  el("progress-fill").style.width = "0%";
}
el("travel-go").onclick = async () => {
  if (route.length < 2) return;
  travelling = true;
  el("travel-go").disabled = true; el("travel-stop").disabled = false;
  setTelemetry("Travelling", true);
  const res = await bridge.start_travel(route.map((p) => [p.lat, p.lon]), speedMode);
  if (!res.ok) { toast(res.error, true); stopTravelUi(); }
};
el("travel-stop").onclick = async () => { await bridge.stop_travel(); stopTravelUi(); };
function stopTravelUi() {
  travelling = false;
  el("travel-stop").disabled = true;
  el("travel-go").disabled = route.length < 2;
}

// pushed from python every tick while moving
window.decoy = {
  onTravel(d) {
    if (d.lat != null) { placeBeacon(d.lat, d.lon, false); lastFix = { lat: d.lat, lon: d.lon }; }
    el("progress-fill").style.width = `${Math.round((d.done || 0) * 100)}%`;
    if (d.finished || d.stopped) {
      stopTravelUi();
      setTelemetry(d.finished ? "Spoofing" : "Idle", d.finished);
      if (d.finished) {
        enable("restore"); enable("copy-cur");
        if (route.length) jitterBase = { lat: route[route.length - 1].lat, lon: route[route.length - 1].lon };
        toast("arrived");
      }
    }
  },
  onToast(d) { toast(d.msg, d.kind === "error"); },
  onIphone(ev) { iphoneEvent(ev); },
  // "Restore real GPS" from the tray menu
  onRestored(r) {
    if (r.ok) {
      if (beacon) { map.removeLayer(beacon); beacon = null; }
      setReadout(null, null);
      setTelemetry("Idle", false);
      el("jitter").checked = false; stopJitter(); jitterBase = null; lastFix = null;
      disable("restore"); disable("save-cur"); disable("copy-cur");
    }
    toast(r.msg, !r.ok);
  },
  // a scheduled move just ran on the native side; mirror it on the map
  onScheduled(it) {
    if (it.action === "restore") {
      if (beacon) { map.removeLayer(beacon); beacon = null; }
      setReadout(null, null);
      el("jitter").checked = false; stopJitter(); lastFix = null; jitterBase = null;
      setTelemetry("Idle", false);
      disable("restore"); disable("save-cur"); disable("copy-cur");
    } else {
      stopTravelUi();
      placeBeacon(it.lat, it.lon, true);
      lastFix = { lat: it.lat, lon: it.lon }; jitterBase = { ...lastFix };
      map.panTo([it.lat, it.lon], { animate: true });
      setTelemetry("Spoofing", true);
      enable("restore"); enable("copy-cur"); enable("save-cur");
    }
    toast(`${it.name}: done`);
    if (tab === "schedule") loadSchedule();
  },
};

// ----- connection status -----
let lastState = null;
async function refreshStatus() {
  const s = await bridge.status();
  if (s.state !== lastState) {
    lastState = s.state;
    pushLog("sys", s.state === "connected" ? "log" : "warn", `device: ${s.state}${s.detail ? " — " + s.detail : ""}`);
  }
  const chip = el("conn"), txt = el("conn-text");
  chip.classList.remove("live", "busy");
  if (s.state === "connected") {
    chip.classList.add("live");
    const info = s.info || {};
    txt.textContent = info.ios ? `${info.name || "iPhone"} · iOS ${info.ios}` : (info.name || "Connected");
  } else if (s.state === "no_lib") {
    txt.textContent = "Device library error (click)";
  } else {
    txt.textContent = "Tap to connect";
  }
}
el("conn").onclick = async () => {
  if (el("conn").classList.contains("live")) return;
  el("conn").classList.add("busy");
  el("conn-text").textContent = "Connecting…";
  const res = await bridge.connect();
  if (!res.ok) toast(res.error || "couldn't connect", true);
  refreshStatus();
};

// ----- toast -----
let toastTimer = null;
function toast(msg, isError = false) {
  const t = el("toast");
  t.textContent = msg;
  t.classList.toggle("error", isError);
  t.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.remove("show"), 3200);
}

// ----- keyboard -----
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    if (el("results").classList.contains("open")) closeResults();
    else if (travelling) el("travel-stop").click();
  }
});

// ----- helpers -----
function el(id) { return document.getElementById(id); }
function enable(id) { el(id).disabled = false; }
function disable(id) { el(id).disabled = true; }
function esc(s) { return (s || "").replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c])); }

// ----- background tunnel service toggle -----
async function loadTunnelSvc() {
  try { const r = await bridge.tunnel_service_status(); el("tunnel-svc").checked = !!(r && r.installed); } catch {}
}
el("tunnel-svc").onchange = async (e) => {
  const box = e.target, want = box.checked;
  box.disabled = true;
  toast(want ? "approve the password prompt..." : "removing background tunnel...");
  const res = await (want ? bridge.install_tunnel_service() : bridge.remove_tunnel_service());
  box.disabled = false;
  if (!res || !res.ok) {
    box.checked = !want;               // flip back, it didn't take
    toast((res && res.error) || "that didn't work", true);
  } else {
    toast(want ? (res.up ? "tunnel will now start at boot" : "installed, but the tunnel isn't answering yet") : "background tunnel removed");
    refreshStatus();
  }
};

// ----- iphone setup: pairing file + LocalDevVPN -----
async function refreshSetup() {
  if (!IS_IOS) return;
  const s = await bridge.setup_status();
  if (!s) return;
  if (s.adopted) toast("pairing file from your computer imported");
  el("pair-dot").classList.toggle("ok", !!s.pairing);
  el("pair-sub").textContent = s.pairing ? "imported" : "not imported yet";
  el("pair-import").textContent = s.pairing ? "Replace" : "Import";
  el("vpn-dot").classList.toggle("ok", !!s.vpn);
  el("vpn-sub").textContent = s.vpn ? "connected" : "off - turn it on in the app";
  el("vpn-open").style.display = s.vpn ? "none" : "";
}
if (IS_IOS) {
  el("pair-import").onclick = async () => {
    const res = await bridge.import_pairing();
    if (res && res.ok) toast("pairing file imported");
    else if (res && res.error !== "no file picked") toast((res && res.error) || "import failed", true);
    refreshSetup();
  };
  el("vpn-open").onclick = () => bridge.open_vpn_app();
  document.addEventListener("visibilitychange", () => { if (!document.hidden) { refreshSetup(); refreshStatus(); } });
}

// ----- schedule: move (or restore real GPS) at a set time -----
let scRepeat = "once";
const DAY = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const pad2 = (n) => String(n).padStart(2, "0");
function scDescribe(it) {
  const t = it.time;
  const when = it.repeat === "once" ? `${it.date} at ${t}`
    : it.repeat === "daily" ? `Every day at ${t}`
    : it.repeat === "weekdays" ? `Weekdays at ${t}` : `Weekends at ${t}`;
  let next = "";
  if (it.next) {
    const d = new Date(it.next);
    const today = new Date(); today.setHours(0, 0, 0, 0);
    const days = Math.round((new Date(d.getFullYear(), d.getMonth(), d.getDate()) - today) / 86400000);
    const hm = `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
    next = ` · next ${days === 0 ? "today" : days === 1 ? "tomorrow" : DAY[d.getDay()]} ${hm}`;
  } else if (!it.enabled) next = it.repeat === "once" && it.last ? " · done" : " · off";
  return when + next;
}
async function loadScheduleTargets() {
  const spots = await bridge.list_spots();
  const sel = el("sc-target");
  const keep = sel.value;
  const pinOpt = lastFix ? `<option value="pin">Current pin (${lastFix.lat.toFixed(4)}, ${lastFix.lon.toFixed(4)})</option>` : "";
  sel.innerHTML = pinOpt
    + (spots || []).map((s) => `<option value="spot:${esc(s.id)}" data-lat="${s.lat}" data-lon="${s.lon}" data-name="${esc(s.name)}">${esc(s.name)}</option>`).join("")
    + `<option value="restore">Restore real GPS</option>`;
  if (keep && [...sel.options].some((o) => o.value === keep)) sel.value = keep;
}
async function loadSchedule() {
  const items = await bridge.list_schedule();
  const box = el("sc-list");
  if (!items || !items.length) {
    box.innerHTML = `<div class="spot-empty">Nothing scheduled yet.</div>`;
    return;
  }
  box.innerHTML = items.map((it) => `
    <div class="spot sc ${it.enabled ? "" : "off"}" data-id="${esc(it.id)}">
      <span class="pin"></span>
      <span class="label"><span class="t">${esc(it.name)}</span><span class="c">${esc(scDescribe(it))}</span></span>
      <label class="switch" title="On/off"><input type="checkbox" ${it.enabled ? "checked" : ""} /><span class="track"></span></label>
      <button class="del" title="Delete">×</button>
    </div>`).join("");
  box.querySelectorAll(".spot.sc").forEach((row) => {
    row.querySelector("input").onchange = async (e) => { await bridge.toggle_schedule(row.dataset.id, e.target.checked); loadSchedule(); };
    row.querySelector(".del").onclick = async () => { await bridge.remove_schedule(row.dataset.id); loadSchedule(); };
  });
}
function scResetWhen() {
  const d = new Date(Date.now() + 5 * 60000);
  el("sc-date").value = `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
  el("sc-time").value = `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}
document.querySelectorAll("#sc-repeat button").forEach((b) => {
  b.onclick = () => {
    scRepeat = b.dataset.repeat;
    document.querySelectorAll("#sc-repeat button").forEach((x) => x.classList.toggle("is-active", x === b));
    el("sc-date").disabled = scRepeat !== "once";
  };
});
el("sc-add").onclick = async () => {
  const sel = el("sc-target");
  const opt = sel.selectedOptions[0];
  if (!opt) return toast("pick where to go", true);
  if (!el("sc-time").value) return toast("pick a time", true);
  const item = { time: el("sc-time").value, date: el("sc-date").value, repeat: scRepeat };
  if (opt.value === "restore") { item.action = "restore"; }
  else if (opt.value === "pin") { item.action = "move"; item.lat = lastFix.lat; item.lon = lastFix.lon; item.name = "Pinned spot"; }
  else { item.action = "move"; item.lat = parseFloat(opt.dataset.lat); item.lon = parseFloat(opt.dataset.lon); item.name = opt.dataset.name; }
  if (scRepeat === "once" && new Date(`${item.date}T${item.time}`) < new Date(Date.now() - 60000)) return toast("that time has already passed", true);
  const res = await bridge.add_schedule(item);
  if (res && res.ok) { toast("scheduled"); loadSchedule(); }
  else toast((res && res.error) || "couldn't schedule that", true);
};
document.querySelector('.tab[data-tab="schedule"]').addEventListener("click", () => { loadScheduleTargets(); loadSchedule(); });
scResetWhen();
setInterval(() => { if (tab === "schedule") loadSchedule(); }, 30000);

// ----- background / start with windows (desktop, windows only) -----
async function loadAppSettings() {
  if (IS_IOS || !hasNative()) return;
  const s = await bridge.app_settings();
  if (!s) return;
  if (s.platform === "win32" || s.platform === "windows") document.documentElement.classList.add("win");
  el("bg-run").checked = !!s.background;
  el("bg-startup").checked = !!s.startup;
}
["bg-run", "bg-startup"].forEach((id) => {
  el(id).onchange = async (e) => {
    const res = await bridge.set_app_setting(id === "bg-run" ? "background" : "startup", e.target.checked);
    if (!res || !res.ok) { e.target.checked = !e.target.checked; toast((res && res.error) || "couldn't change that", true); }
  };
});

// ----- iPhone app tab (desktop): install + set up the iPhone app over USB -----
let ipBusy = false;
function ipSetBusy(b) {
  ipBusy = b;
  ["ip-install", "ip-pair", "ip-launch", "ip-appleid", "ip-ipa-pick", "ip-refresh"].forEach((id) => { el(id).disabled = b; });
  el("ip-cancel").hidden = !b;
}
function ipStep(msg, isError = false) {
  el("ip-step").textContent = msg || "";
  el("ip-step").classList.toggle("error", isError);
}
function ipProgress(f) { el("ip-progress").style.width = `${Math.round(Math.max(0, Math.min(1, f)) * 100)}%`; }

async function refreshIphone() {
  if (IS_IOS || ipBusy) return;
  el("ip-dev-sub").textContent = "looking…";
  const s = await bridge.iphone_status();
  if (!s || s.busy) return;
  const phone = (s.devices || []).find((d) => d.trusted);
  const untrusted = (s.devices || []).find((d) => !d.trusted);
  el("ip-dev-dot").classList.toggle("ok", !!phone);
  el("ip-dev-sub").textContent = phone ? `${phone.name}${phone.ios ? " · iOS " + phone.ios : ""}`
    : untrusted ? "unlock it and tap Trust"
    : (s.error || "plug in your iPhone with a cable");
  const app = s.app;
  const installed = !!(app && app.installed);
  el("ip-app-dot").classList.toggle("ok", installed);
  el("ip-app-sub").textContent = !phone ? "—" : installed ? `installed${app.version ? " · v" + app.version : ""}` : "not installed";
  el("ip-ipa-sub").textContent = s.ipa ? s.ipa.split(/[\\/]/).pop() : "none - choose the Decoy.ipa file";
  if (s.account && !el("ip-appleid").value) el("ip-appleid").value = s.account;
  el("ip-forget").hidden = !s.account;
  el("ip-pair").disabled = el("ip-launch").disabled = !installed;
}

function ipAsk(html, onAct) {
  const box = el("ip-ask");
  box.innerHTML = html;
  box.hidden = false;
  const first = box.querySelector("input");
  if (first) setTimeout(() => first.focus(), 30);
  box.querySelectorAll("[data-act]").forEach((b) => {
    b.onclick = () => { if (onAct(b.dataset.act, box) !== false) { box.hidden = true; box.innerHTML = ""; } };
  });
  box.querySelectorAll("input").forEach((i) => i.addEventListener("keydown", (e) => {
    if (e.key === "Enter") { const b = box.querySelector("[data-act=ok]"); if (b) b.click(); }
  }));
}
const ipReply = (payload) => bridge.iphone_answer(payload);

function iphoneEvent(ev) {
  switch (ev.event) {
    case "step": ipStep(ev.msg); break;
    case "progress": ipProgress(0.1 + 0.6 * ev.pct); break;
    case "log": pushLog("sys", "log", `iphone: ${ev.msg}`); break;
    case "installed": ipProgress(0.75); el("ip-app-dot").classList.add("ok"); el("ip-app-sub").textContent = "installed"; break;
    case "paired": ipProgress(0.9); el("ip-pair-dot").classList.add("ok"); el("ip-pair-sub").textContent = "sent to the phone"; break;
    case "ask": iphoneAsk(ev); break;
    case "done":
      ipProgress(1); ipSetBusy(false); el("ip-ask").hidden = true;
      ipStep(ev.launched ? "Done. Decoy is open on your iPhone: turn on LocalDevVPN, then tap the status chip there."
                         : "Done. Open Decoy on your iPhone, turn on LocalDevVPN, then tap the status chip.");
      toast("iPhone app is ready");
      refreshIphone();
      break;
    case "error": {
      const cancelled = ev.msg === "cancelled" || ev.msg === "setup stopped";
      ipSetBusy(false); el("ip-ask").hidden = true; ipProgress(0);
      ipStep(cancelled ? "Cancelled." : ev.msg, !cancelled);
      if (!cancelled) pushLog("sys", "error", `iphone: ${ev.msg}`);
      refreshIphone();
      break;
    }
  }
}

function iphoneAsk(ev) {
  const cancel = () => { bridge.iphone_cancel(); };
  if (ev.what === "password") {
    ipStep("Waiting for your Apple ID password");
    ipAsk(`<p>Password for <b>${esc(ev.apple_id)}</b>. It's sent only to Apple, to sign the app.</p>
      <div class="coord-input"><input id="ip-pw" type="password" placeholder="password" autocomplete="current-password" /></div>
      <label class="chk"><input type="checkbox" id="ip-remember" checked /> Remember it on this computer</label>
      <div class="row"><button class="btn mini" data-act="ok">Sign in</button><button class="link" data-act="cancel">Cancel</button></div>`,
      (act, box) => {
        if (act === "cancel") return cancel();
        const pw = box.querySelector("#ip-pw").value;
        if (!pw) return false;
        ipReply({ password: pw, remember: box.querySelector("#ip-remember").checked });
        ipStep("Signing in to your Apple ID");
      });
  } else if (ev.what === "2fa") {
    ipStep("Waiting for the two-factor code");
    const where = ev.sms ? "by text message" : "to your Apple devices";
    const other = (ev.numbers || []).map((n) => `<button class="link" data-act="sms:${n.id}">Text ${esc(n.number)}</button>`).join("");
    const intro = ev.unknown ? "That method didn't work. Pick another one below." : `Enter the 6-digit code Apple sent ${where}.`;
    ipAsk(`<p>${intro}${ev.error ? `<br>${esc(ev.error)}` : ""}</p>
      <div class="coord-input"><input id="ip-code" inputmode="numeric" maxlength="6" placeholder="123456" autocomplete="one-time-code" /></div>
      <div class="row"><button class="btn mini" data-act="ok">Verify</button>
        <button class="link" data-act="devices">Send to my devices</button>${ev.unknown ? "" : '<button class="link" data-act="resend">Resend</button>'}${other}
        <button class="link" data-act="cancel">Cancel</button></div>`,
      (act, box) => {
        if (act === "cancel") return cancel();
        if (act === "devices") { ipReply({ action: "devices" }); return; }
        if (act === "resend") { ipReply({ action: "resend" }); return; }
        if (act.startsWith("sms:")) { ipReply({ action: "sms", id: Number(act.slice(4)) }); return; }
        const code = box.querySelector("#ip-code").value.trim();
        if (!/^\d{6}$/.test(code)) return false;
        ipReply({ action: "code", code });
        ipStep("Checking the code");
      });
  } else if (ev.what === "revoke") {
    ipStep("Your Apple ID has too many signing certificates");
    const rows = (ev.certs || []).map((c, i) => `<label class="chk"><input type="checkbox" value="${esc(c.serial || "")}" ${i === 0 ? "checked" : ""} />
      ${esc(c.machine || c.name || "certificate")}</label>`).join("");
    ipAsk(`<p>A free Apple ID can only have a couple of signing certificates. Pick one to replace. Apps signed with it, on any device, stop opening until they're reinstalled.</p>
      ${rows}<div class="row"><button class="btn mini" data-act="ok">Replace</button><button class="link" data-act="cancel">Cancel</button></div>`,
      (act, box) => {
        if (act === "cancel") return cancel();
        const serials = [...box.querySelectorAll("input[type=checkbox]:checked")].map((c) => c.value).filter(Boolean);
        if (!serials.length) return false;
        ipReply({ serials });
      });
  }
}

async function ipStart(call, ...args) {
  ipStep("Starting…"); ipProgress(0.03); ipSetBusy(true);
  el("ip-pair-dot").classList.remove("ok");
  const res = await bridge[call](...args);
  if (!res || !res.ok) { ipSetBusy(false); ipProgress(0); ipStep((res && res.error) || "couldn't start", true); }
}
if (!IS_IOS) {
  el("ip-install").onclick = () => ipStart("iphone_install", el("ip-appleid").value);
  el("ip-pair").onclick = () => ipStart("iphone_pair");
  el("ip-launch").onclick = () => ipStart("iphone_launch");
  el("ip-cancel").onclick = () => bridge.iphone_cancel();
  el("ip-refresh").onclick = () => refreshIphone();
  el("ip-ipa-pick").onclick = async () => {
    const r = await bridge.iphone_choose_ipa();
    if (r && r.ok) refreshIphone();
  };
  el("ip-forget").onclick = async () => {
    const r = await bridge.iphone_forget(el("ip-appleid").value.trim());
    toast(r && r.ok ? "saved password removed" : (r && r.error) || "couldn't remove it", !(r && r.ok));
    refreshIphone();
  };
  document.querySelector('.tab[data-tab="iphone"]').addEventListener("click", () => refreshIphone());
}

// ----- logs tab controls + python log polling -----
el("log-copy").onclick = async () => {
  const txt = LOG.map((l) => `${l.t} ${l.src} ${l.msg}`).join("\n");
  try { await navigator.clipboard.writeText(txt); toast("logs copied"); }
  catch { toast("couldn't copy — select and copy manually"); }
};
el("log-clear").onclick = () => { LOG.length = 0; el("log-body").innerHTML = ""; };

let pyCursor = 0;
async function pollPy() {
  try {
    const rows = await bridge.logs(pyCursor);
    if (Array.isArray(rows)) rows.forEach((r) => { pyCursor = Math.max(pyCursor, r.id); pushLog("py", /error|fail|traceback/i.test(r.text) ? "error" : "log", r.text); });
  } catch {}
}

// ----- boot -----
function boot() {
  let saved = "signal";
  try { saved = localStorage.getItem("decoy-theme") || "signal"; } catch {}
  applyTheme(saved);
  pushLog("sys", "log", "Decoy ready");
  loadSpots();
  if (!IS_IOS) { loadTunnelSvc(); loadAppSettings(); }
  refreshSetup();
  refreshStatus();
  pollPy();
  setInterval(refreshStatus, 6000);
  if (IS_IOS) setInterval(refreshSetup, 4000);
  setInterval(pollPy, 1500);
}
let booted = false;
function bootOnce() { if (booted) return; booted = true; boot(); }
window.addEventListener("pywebviewready", bootOnce);
if (hasNative()) bootOnce();
else setTimeout(bootOnce, 1500);   // plain-browser preview: no python side, boot anyway
