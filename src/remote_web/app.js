// AMF Remote — the PWA served by `src/remote_server.rs`. Same origin as
// the API, so the server address is never typed or stored: the page talks
// to whichever AMF served it. Wire shapes mirror `RemoteStatusSnapshot`,
// `RemoteAction` and the terminal socket protocol in `src/remote_terminal.rs`.
"use strict";

const CREDENTIAL_KEY = "amf-remote-credential";
const TERM_MODE_KEY = "amf-remote-term-mode";
const TERM_WRAP_KEY = "amf-remote-term-wrap";
const TERM_FONT_KEY = "amf-remote-term-font";
const BRIEF_FONT_KEY = "amf-remote-brief-font";
const COLLAPSED_PROJECTS_KEY = "amf-remote-collapsed-projects";
const HIDE_STOPPED_KEY = "amf-remote-hide-stopped";
const OVERLAY_KEY = "amf-remote-overlay";
const OVERLAY_LAST_SESSION_KEY = "amf-remote-overlay-last-session";
const HISTORY_LINES = 2000;
const POLL_MS = 3000;
const XTERM_VERSION = "5.5.0";
// Subresource Integrity for the two files loaded from the CDN, which share
// an origin with the device token. Checked against the npm tarball for
// XTERM_VERSION — recompute both when bumping it.
const XTERM_JS_SRI = "sha384-M169f14mRZOXm3hD/v2Ti0ThIT/RnAQagXA9nlE15yHAtrW19gdePJh/HaTzUOe/";
const XTERM_CSS_SRI = "sha384-8Xk9wy/gzEDUKrXtrmCFa2bBuK3BpjpDuL/p0SeKQX19Khl/M+lHOgD/CyYf7efP";

const $ = (id) => document.getElementById(id);

// ---- Storage (every access guarded: private windows can throw) ----------

function storageGet(key) {
  try { return localStorage.getItem(key); } catch { return null; }
}
function storageSet(key, value) {
  try { localStorage.setItem(key, value); } catch { /* not kept */ }
}
function storageRemove(key) {
  try { localStorage.removeItem(key); } catch { /* nothing kept */ }
}

function loadCredential() {
  try {
    const raw = storageGet(CREDENTIAL_KEY);
    return raw ? JSON.parse(raw) : null;
  } catch {
    return null;
  }
}
const saveCredential = (c) => storageSet(CREDENTIAL_KEY, JSON.stringify(c));
const clearCredential = () => storageRemove(CREDENTIAL_KEY);

// ---- Small helpers -------------------------------------------------------

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text != null) node.textContent = text;
  return node;
}

let toastTimer = null;
function toast(message, isError = false) {
  const node = $("toast");
  node.textContent = message;
  node.classList.toggle("error", isError);
  node.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { node.hidden = true; }, isError ? 5000 : 2500);
}

function authHeaders(extra = {}) {
  return { Authorization: `Bearer ${loadCredential()?.token}`, ...extra };
}

async function responseError(response) {
  try {
    return (await response.json()).error ?? `HTTP ${response.status}`;
  } catch {
    return `HTTP ${response.status}`;
  }
}

// Any authenticated call that 401s means the device was revoked (or the
// token is otherwise gone): back to pairing.
function handleUnauthorized(response) {
  if (response.status !== 401) return false;
  clearCredential();
  route();
  return true;
}

async function action(body) {
  const response = await fetch("/actions", {
    method: "POST",
    headers: authHeaders({ "Content-Type": "application/json" }),
    body: JSON.stringify(body),
  });
  if (handleUnauthorized(response)) throw new Error("This device is no longer paired.");
  if (!response.ok) throw new Error(await responseError(response));
  return (await response.json()).message;
}

// ---- Routing -------------------------------------------------------------
//
// #/            home (the compact overlay list when overlay mode is on)
// #/f/<id>      a feature
// #/s/<id>      a live session
// #/d/<id>      a feature's changes
// #/t/<id>      a feature's TODO lists
// #/new         create a feature

const VIEWS = ["pairing", "home", "overlay", "feature", "new", "session", "diff", "todos"];

function showView(name, title) {
  for (const view of VIEWS) $(`view-${view}`).hidden = view !== name;
  $("title").textContent = title ?? "AMF Remote";
  const topLevel = name === "home" || name === "overlay" || name === "pairing";
  $("back").hidden = topLevel;
  $("unpair").hidden = name !== "home";
  document.body.classList.toggle("in-session", name === "session");
  renderAppNav(name);
}

// ---- AMF Overlay app controls ----------------------------------------------
//
// The app (`overlay/`) sets `window.amfOverlayApp`; a browser never shows
// these. Switching computer is the app's own screen, as this page belongs to
// one computer. Each computer keeps its own pairing.

function renderAppNav(view) {
  const inApp = Boolean(window.amfOverlayApp);
  $("app-nav").hidden = !inApp || !["pairing", "home", "overlay"].includes(view);
  $("app-layout").textContent = overlayOn() ? "Full view" : "Compact view";
  $("app-disconnect").hidden = view !== "overlay";
  $("om-computer").hidden = !inApp;
  // The app has its own Computers screen, and keeps its window on one AMF.
  $("computers").hidden = inApp;
}

function toggleLayout() {
  try {
    if (overlayOn()) sessionStorage.removeItem(OVERLAY_KEY);
    else sessionStorage.setItem(OVERLAY_KEY, "on");
  } catch { return; }
  location.reload();
}

function chooseComputer() {
  window.ipc?.postMessage("choose-computer");
}

// ---- Overlay mode ---------------------------------------------------------
//
// A compact, dark layout for the AMF Overlay desktop app (`overlay/`), a
// small always-on-top window beside a game or editor. The app loads
// `/?overlay=1`. The flag lives in sessionStorage, so it belongs to that one
// window: it survives in-page navigation and reloads there, and never leaks
// into an ordinary browser tab or the phone app.

function overlayOn() {
  try { return sessionStorage.getItem(OVERLAY_KEY) === "on"; } catch { return false; }
}

// Reads and strips `?overlay=`, keeping any other query (a pairing `code`)
// and the hash.
function applyOverlayParam() {
  const params = new URLSearchParams(location.search);
  if (!params.has("overlay")) return;
  const value = params.get("overlay");
  try {
    if (value === "1" || value === "on" || value === "true") sessionStorage.setItem(OVERLAY_KEY, "on");
    else sessionStorage.removeItem(OVERLAY_KEY);
  } catch { /* storage blocked: the layout just stays full */ }
  params.delete("overlay");
  const query = params.toString();
  history.replaceState(null, "", `${location.pathname}${query ? `?${query}` : ""}${location.hash}`);
}

function currentRoute() {
  const [, kind, id] = (location.hash || "#/").split("/");
  return { kind: kind || "", id: id ? decodeURIComponent(id) : "" };
}

function navigate(hash) {
  if (location.hash === hash) route();
  else location.hash = hash;
}

function route() {
  closeSheet();
  if (!loadCredential() || new URLSearchParams(location.search).has("code")) {
    closeTerminal();
    stopPolling();
    showPairing();
    return;
  }
  const { kind, id } = currentRoute();
  if (kind !== "s") closeTerminal();
  if (kind === "f") showFeature(id);
  else if (kind === "s") showSession(id);
  else if (kind === "new") showNewFeature();
  else if (kind === "d") showDiff(id);
  else if (kind === "t") showTodos(id);
  else if (overlayOn()) showOverlay();
  else showHome();
  startPolling();
}

// ---- Status snapshot ----------------------------------------------------

let snapshot = null;
let pollTimer = null;
let lastOk = 0;

function stopPolling() {
  clearTimeout(pollTimer);
  pollTimer = null;
}

function startPolling() {
  if (pollTimer === null) refresh();
}

async function refresh() {
  stopPolling();
  if (!loadCredential()) return;
  try {
    const response = await fetch("/status", { headers: authHeaders(), cache: "no-store" });
    if (handleUnauthorized(response)) return;
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    snapshot = await response.json();
    lastOk = Date.now();
    updateDocumentTitle();
    setConnection(true);
    renderCurrent();
  } catch (e) {
    setConnection(false, e.message);
  }
  // Polling only while visible: a backgrounded tab shouldn't keep the
  // desktop marking this device as seen.
  if (!document.hidden) pollTimer = setTimeout(refresh, POLL_MS);
}

// What to check when a request to AMF fails outright (no HTTP answer). The
// page itself may be the service worker's cached shell, so having loaded it
// says nothing about whether this device can reach AMF now. A tailnet
// address (MagicDNS name or 100.64.0.0/10) is only reachable while
// Tailscale on this device is connected, which is the usual cause.
function unreachableHint() {
  const host = location.hostname;
  const octets = host.split(".").map(Number);
  const tailnet = host.endsWith(".ts.net") ||
    (octets.length === 4 && octets[0] === 100 && octets[1] >= 64 && octets[1] <= 127);
  return tailnet ?
    "Check that Tailscale is on and connected on this device." :
    "Check that this device is on the same network as the computer and AMF Remote is on.";
}

function unreachableMessage() {
  return `Could not reach AMF. ${unreachableHint()}`;
}

function setConnection(ok, detail) {
  const node = $("conn");
  node.hidden = ok;
  node.classList.toggle("bad", !ok);
  node.textContent = ok ? "" : "offline";
  node.title = detail ?? "";
  if (!ok && !$("view-home").hidden) {
    // An HTTP status means something answered, so the network is fine.
    const hint = detail?.startsWith("HTTP ") ? "" : ` ${unreachableHint()}`;
    $("status-meta").textContent = `Can't reach AMF (${detail}) — retrying.${hint}`;
  }
  if (!ok && !$("view-overlay").hidden) {
    $("overlay-meta").textContent = `Can't reach AMF (${detail}) — retrying`;
  }
}

// The window title carries the attention count, so a desktop taskbar or
// window switcher shows "(2) AMF Remote" without the window in front.
function updateDocumentTitle() {
  const waiting = features().filter((f) => f.needs_attention).length;
  document.title = waiting ? `(${waiting}) AMF Remote` : "AMF Remote";
}

function renderCurrent() {
  const { kind, id } = currentRoute();
  if (!$("view-home").hidden) renderHome();
  else if (!$("view-overlay").hidden) renderOverlay();
  else if (!$("view-feature").hidden && kind === "f") renderFeature(id);
  else if (!$("view-new").hidden) renderNewProjects();
  else if (!$("view-session").hidden && kind === "s") renderSessionHeader(id);
  // Attention can arrive just after the brief that explains it.
  if (term) maybeSpeak(term);
}

const features = () => snapshot?.features ?? [];
const findFeature = (id) => features().find((f) => f.feature_id === id);
function findSession(id) {
  for (const feature of features()) {
    const session = (feature.sessions ?? []).find((s) => s.id === id);
    if (session) return { feature, session };
  }
  return null;
}

// The session a feature's row jumps to: its first live agent, else any
// live session.
function primarySession(feature) {
  const live = (feature.sessions ?? []).filter((s) => s.live);
  return live.find((s) => ["claude", "codex", "opencode", "pi", "antigravity"].includes(s.kind)) ?? live[0];
}

// ---- Pairing -------------------------------------------------------------

const PAIRING_ERRORS = {
  401: "Invalid code",
  410: "Code expired — get a new one on the desktop (r)",
  429: "Too many attempts — get a new code on the desktop",
  503: "AMF did not answer — is the pairing dialog still open?",
};

function defaultDeviceName() {
  if (overlayOn()) return "AMF Overlay";
  const ua = navigator.userAgent;
  if (/Android/i.test(ua)) return "Android phone";
  if (/iPhone|iPad/i.test(ua)) return "iPhone";
  return "Browser";
}

function showPairing() {
  showView("pairing");
  document.title = "AMF Remote";
  // A QR scan lands here as /?code=123456 — prefill it and drop it from
  // the URL so a reload or an installed-app launch doesn't resubmit it.
  const params = new URLSearchParams(location.search);
  const code = params.get("code");
  if (code) {
    $("code").value = code;
    history.replaceState(null, "", "/");
  }
  if (!$("device-name").value) $("device-name").value = defaultDeviceName();
  (code ? $("pair-submit") : $("code")).focus();
}

async function pair(event) {
  event.preventDefault();
  const error = $("pair-error");
  const submit = $("pair-submit");
  error.hidden = true;
  submit.disabled = true;

  try {
    const response = await fetch("/pair/exchange", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        code: $("code").value.trim(),
        device_name: $("device-name").value.trim(),
      }),
    });
    if (!response.ok) {
      error.textContent = PAIRING_ERRORS[response.status]
        ?? `Pairing failed (HTTP ${response.status})`;
      error.hidden = false;
      return;
    }
    const body = await response.json();
    saveCredential({ deviceId: body.device_id, token: body.token });
    $("code").value = "";
    navigate("#/");
    showPairedNote();
  } catch {
    error.textContent = unreachableMessage();
    error.hidden = false;
  } finally {
    submit.disabled = false;
  }
}

// A scanned QR usually opens in the browser, not the installed app; Android
// scanners rarely hand links to it, and a page can't launch it. On Android
// Chrome the two share this origin's storage, so the app is now paired as
// well: say so. Shown only when Chrome reports the app as installed (the
// manifest's `related_applications` names itself), since elsewhere, such as
// iOS, the installed app keeps separate storage and still needs pairing.
async function showPairedNote() {
  if (window.matchMedia("(display-mode: standalone)").matches) return;
  if (!("getInstalledRelatedApps" in navigator)) return;
  try {
    const apps = await navigator.getInstalledRelatedApps();
    if (apps.length > 0) $("paired-note").hidden = false;
  } catch { /* unknown: say nothing */ }
}

// ---- Home ----------------------------------------------------------------

function loadCollapsedProjects() {
  try {
    const names = JSON.parse(storageGet(COLLAPSED_PROJECTS_KEY));
    return new Set(Array.isArray(names) ? names.filter((name) => typeof name === "string") : []);
  } catch {
    return new Set();
  }
}

const collapsedProjects = loadCollapsedProjects();

// Per device, like collapsed projects: a phone may want only live work while
// the desktop shows everything. Attention rows and the stats ignore it.
let hideStopped = storageGet(HIDE_STOPPED_KEY) === "1";

function syncHideStoppedButton() {
  const button = $("hide-stopped");
  button.textContent = hideStopped ? "Show stopped" : "Hide stopped";
  button.setAttribute("aria-pressed", String(hideStopped));
}

function toggleHideStopped() {
  hideStopped = !hideStopped;
  if (hideStopped) storageSet(HIDE_STOPPED_KEY, "1");
  else storageRemove(HIDE_STOPPED_KEY);
  syncHideStoppedButton();
  if (snapshot) renderHome();
}

function showHome() {
  showView("home");
  refreshPush();
  if (snapshot) renderHome();
}

// A dot that is purely decorative: the row's text already says the same.
function statusDot(kind) {
  const dot = el("span", `status-dot ${kind}`);
  dot.setAttribute("aria-hidden", "true");
  return dot;
}

function featureItem(feature, { showProject, href }) {
  const li = el("li", "feature-row");
  if (feature.needs_attention) li.classList.add("attention");
  const text = el("div", "grow");
  text.append(el("div", "item-title", feature.feature_name));
  const sub = [showProject ? feature.project_name : null, feature.status]
    .filter(Boolean).join(" · ");
  text.append(el("div", "item-sub", sub));
  if (feature.needs_attention && feature.attention_reason) {
    text.append(el("div", "item-reason", feature.attention_detail
      ? `${feature.attention_reason}: ${feature.attention_detail}` : feature.attention_reason));
  }
  li.append(statusDot(feature.needs_attention ? "attention" : feature.status), text);
  if (feature.agent) li.append(el("span", "chip", feature.agent));
  li.addEventListener("click", () =>
    navigate(href ?? `#/f/${encodeURIComponent(feature.feature_id)}`));
  return li;
}

// Home-list order within a project: anything waiting on you, then what's
// running, then what isn't. Sort is stable, so ties keep the desk's order.
const STATUS_RANK = { active: 1, idle: 2, stopped: 3 };
function statusRank(feature) {
  return feature.needs_attention ? 0 : (STATUS_RANK[feature.status] ?? 2);
}

let lastProjectsSignature = null;

function renderHome() {
  const all = features();
  const attention = all.filter((f) => f.needs_attention);
  const running = all.filter((f) => f.status !== "stopped").length;
  $("stats").hidden = all.length === 0;
  $("stat-attention").textContent = attention.length;
  $("stat-attention").parentElement.classList.toggle("zero", attention.length === 0);
  $("stat-running").textContent = running;
  $("stat-stopped").textContent = all.length - running;
  $("status-meta").textContent = `Updated ${new Date(lastOk).toLocaleTimeString()}`;

  // Needs-attention rows jump straight to the session to answer in.
  $("attention-heading").hidden = attention.length === 0;
  $("attention").replaceChildren(...attention.map((feature) => {
    const session = primarySession(feature);
    return featureItem(feature, {
      showProject: true,
      href: session ? `#/s/${encodeURIComponent(session.id)}` : undefined,
    });
  }));

  const byProject = new Map();
  for (const project of snapshot?.projects ?? []) byProject.set(project.name, []);
  // A feature that needs you stays listed even when stopped.
  const listed = hideStopped
    ? all.filter((f) => f.status !== "stopped" || f.needs_attention) : all;
  for (const feature of listed) {
    if (!byProject.has(feature.project_name)) byProject.set(feature.project_name, []);
    byProject.get(feature.project_name).push(feature);
  }
  $("hide-stopped").hidden = all.length === 0;
  $("status-empty").textContent = all.length === 0 ? "No features yet." : "All features are stopped.";
  // Polling rebuilds the rows; keep keyboard focus on the same project.
  const focusedProject = document.activeElement?.classList.contains("project-toggle")
    ? document.activeElement.dataset.project : null;
  // Forget collapse preferences for projects that no longer exist.
  if (snapshot) {
    const pruned = [...collapsedProjects].filter((name) => !byProject.has(name));
    if (pruned.length) {
      for (const name of pruned) collapsedProjects.delete(name);
      storageSet(COLLAPSED_PROJECTS_KEY, JSON.stringify([...collapsedProjects]));
    }
  }
  // Rebuilding every poll drops focus and makes assistive tech re-announce the
  // controls, so leave the DOM alone when nothing shown has changed. Collapse
  // state is excluded: clicks already update the DOM and the set directly.
  const signature = JSON.stringify([...byProject]);
  if (signature === lastProjectsSignature) {
    $("status-empty").hidden = listed.length > 0;
    return;
  }
  lastProjectsSignature = signature;
  let focusedToggle = null;
  const groups = [];
  let groupIndex = 0;
  for (const [name, list] of byProject) {
    if (list.length === 0) continue;
    const group = el("section", "project-group");
    const heading = el("h3", "project-heading");
    const toggle = el("button", "project-toggle");
    toggle.type = "button";
    toggle.dataset.project = name;
    const chevron = el("span", "project-chevron", "›");
    chevron.setAttribute("aria-hidden", "true");
    const count = el("span", "badge", `${list.length} feature${list.length === 1 ? "" : "s"}`);
    toggle.append(chevron, el("span", "project-name", name), count);
    const ul = el("ul", "list");
    ul.id = `project-features-${groupIndex++}`;
    ul.hidden = collapsedProjects.has(name);
    toggle.setAttribute("aria-controls", ul.id);
    toggle.setAttribute("aria-expanded", String(!ul.hidden));
    toggle.addEventListener("click", () => {
      ul.hidden = !ul.hidden;
      toggle.setAttribute("aria-expanded", String(!ul.hidden));
      if (ul.hidden) collapsedProjects.add(name);
      else collapsedProjects.delete(name);
      storageSet(COLLAPSED_PROJECTS_KEY, JSON.stringify([...collapsedProjects]));
    });
    if (name === focusedProject) focusedToggle = toggle;
    list.sort((a, b) => statusRank(a) - statusRank(b));
    ul.append(...list.map((f) => featureItem(f, { showProject: false })));
    heading.append(toggle);
    group.append(heading, ul);
    groups.push(group);
  }
  $("projects").replaceChildren(...groups);
  focusedToggle?.focus({ preventScroll: true });
  $("status-empty").hidden = listed.length > 0;
}

// ---- Overlay home ----------------------------------------------------------

let lastOverlaySignature = null;
// Feature ids that needed attention at the last render; null until the
// first one, so opening the overlay doesn't flash for what's already there.
let overlayAttentionSeen = null;

function showOverlay() {
  showView("overlay");
  lastOverlaySignature = null;
  if (snapshot) renderOverlay();
}

function renderOverlay() {
  const all = features();
  const attention = all.filter((f) => f.needs_attention);
  const running = all.filter((f) => !f.needs_attention && f.status !== "stopped")
    .sort((a, b) => statusRank(a) - statusRank(b));
  const shown = [...attention, ...running];

  $("overlay-meta").textContent = `${attention.length} need you · ${running.length} running · `
    + new Date(lastOk).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  $("overlay-empty").hidden = shown.length > 0;

  // Flash once when something newly needs you; the dot keeps pulsing after.
  const ids = new Set(attention.map((f) => f.feature_id));
  if (overlayAttentionSeen && [...ids].some((id) => !overlayAttentionSeen.has(id))) {
    flashOverlay();
  }
  overlayAttentionSeen = ids;

  // Rebuild only when a row would change, so polling doesn't steal focus.
  const signature = JSON.stringify(shown.map((f) => [
    f.feature_id, f.feature_name, f.project_name, f.status, f.agent,
    f.needs_attention, f.attention_reason, f.attention_detail, overlaySession(f)?.id,
    liveSessions(f).map((s) => [s.id, s.label]),
  ]));
  if (signature === lastOverlaySignature) return;
  lastOverlaySignature = signature;
  $("overlay-list").replaceChildren(...shown.map(overlayRow));
}

const liveSessions = (feature) => (feature.sessions ?? []).filter((s) => s.live);

// Which session a row opens: the one last opened from this overlay for that
// feature, if it's still live, else the feature's primary session.
function overlayLastSessions() {
  try { return JSON.parse(sessionStorage.getItem(OVERLAY_LAST_SESSION_KEY)) ?? {}; } catch { return {}; }
}

function rememberOverlaySession(featureId, sessionId) {
  const last = overlayLastSessions();
  if (last[featureId] === sessionId) return;
  last[featureId] = sessionId;
  try { sessionStorage.setItem(OVERLAY_LAST_SESSION_KEY, JSON.stringify(last)); } catch { /* best effort */ }
}

function overlaySession(feature) {
  const remembered = overlayLastSessions()[feature.feature_id];
  return liveSessions(feature).find((s) => s.id === remembered) ?? primarySession(feature);
}

// A feature row, plus a chip per live session when there's more than one,
// so "Claude 2" is one click away rather than behind the feature page.
function overlayRow(feature) {
  const target = overlaySession(feature);
  const li = featureItem(feature, {
    showProject: true,
    href: target ? `#/s/${encodeURIComponent(target.id)}` : undefined,
  });
  const sessions = liveSessions(feature);
  if (sessions.length > 1) {
    const chips = el("div", "session-chips");
    for (const session of sessions) {
      const chip = el("button", "session-chip", session.label);
      chip.type = "button";
      if (session.id === target?.id) chip.classList.add("current");
      chip.addEventListener("click", (event) => {
        event.stopPropagation();
        navigate(`#/s/${encodeURIComponent(session.id)}`);
      });
      chips.append(chip);
    }
    li.querySelector(".grow").append(chips);
  }
  return li;
}

function flashOverlay() {
  const root = document.documentElement;
  root.classList.remove("overlay-flash");
  void root.offsetWidth; // restart the animation if it's mid-flash
  root.classList.add("overlay-flash");
}

// ---- Feature ------------------------------------------------------------

function showFeature(id) {
  showView("feature", findFeature(id)?.feature_name ?? "Feature");
  $("feature-message").textContent = "";
  renderFeature(id);
}

function renderFeature(id) {
  const feature = findFeature(id);
  if (!feature) {
    if (snapshot) {
      $("title").textContent = "Feature not found";
      $("sessions").replaceChildren();
    }
    return;
  }
  $("title").textContent = feature.feature_name;
  $("feature-project").textContent = `${feature.project_name} · ${feature.agent}`;
  $("feature-branch").textContent = feature.branch;
  $("feature-summary").hidden = !feature.summary;
  $("feature-summary").textContent = feature.summary ?? "";
  const status = $("feature-status");
  status.textContent = feature.status;
  status.className = `badge ${feature.status}`;
  $("feature-attention").textContent = feature.needs_attention
    ? `Needs attention: ${[feature.attention_reason, feature.attention_detail].filter(Boolean).join(" — ")}` : "";
  const running = feature.status !== "stopped";
  $("feature-start").hidden = running;
  $("feature-stop").hidden = !running;

  const sessions = feature.sessions ?? [];
  $("sessions").replaceChildren(...sessions.map((session) => {
    const li = el("li", "with-remove");
    const text = el("div", "grow");
    text.append(el("div", "item-title", session.label || session.kind));
    // The kind only adds something when the label doesn't already say it.
    const kind = (session.label || session.kind).toLowerCase() === session.kind ? null : session.kind;
    text.append(el("div", "item-sub", [kind, session.live ? "running" : "not running"]
      .filter(Boolean).join(" · ")));
    li.append(statusDot(session.live ? "live" : "stopped"));
    const remove = el("button", "remove", "×");
    remove.setAttribute("aria-label", `Remove ${session.label}`);
    remove.addEventListener("click", (e) => {
      e.stopPropagation();
      if (!confirm(`Remove ${session.label || session.kind}? Its window will be closed.`)) return;
      runFeatureAction(remove, { action: "remove_session", session_id: session.id }, toast);
    });
    li.append(text, remove);
    if (session.live) {
      li.addEventListener("click", () => navigate(`#/s/${encodeURIComponent(session.id)}`));
    } else {
      li.classList.add("disabled");
    }
    return li;
  }));
  $("sessions-empty").hidden = sessions.length > 0;
}

async function runFeatureAction(button, body, success) {
  const buttons = document.querySelectorAll("#view-feature button");
  buttons.forEach((b) => { b.disabled = true; });
  $("feature-message").textContent = "Working…";
  try {
    const message = await action(body);
    $("feature-message").textContent = "";
    success?.(message);
    await refresh();
    // The reply can beat the snapshot that reflects it to the server by a
    // tick; look again shortly rather than wait out the poll interval.
    setTimeout(() => { if (!document.hidden) refresh(); }, 800);
  } catch (e) {
    $("feature-message").textContent = e.message;
    toast(e.message, true);
  } finally {
    buttons.forEach((b) => { b.disabled = false; });
  }
}

// ---- Changes ------------------------------------------------------------

async function showDiff(id) {
  const feature = findFeature(id);
  showView("diff", feature ? `${feature.feature_name} · changes` : "Changes");
  $("diff-summary").textContent = "Loading…";
  $("diff-files").replaceChildren();
  try {
    const response = await fetch(`/features/${encodeURIComponent(id)}/diff`, {
      headers: authHeaders(),
      cache: "no-store",
    });
    if (handleUnauthorized(response)) return;
    if (!response.ok) throw new Error(await responseError(response));
    const diff = await response.json();
    if (currentRoute().id !== id) return;
    renderDiff(diff);
  } catch (e) {
    $("diff-summary").textContent = e.message;
  }
}

function renderDiff(diff) {
  const files = diff.files ?? [];
  $("diff-summary").textContent = files.length === 0
    ? `No changes against ${diff.base_ref}.`
    : `${files.length} file${files.length === 1 ? "" : "s"} · +${diff.total_additions} −${diff.total_deletions} against ${diff.base_ref}`;
  $("diff-files").replaceChildren(...files.map((file) => {
    const details = el("details", "diff-file");
    const summary = el("summary");
    const path = el("span", "diff-path mono",
      file.old_path && file.old_path !== file.path ? `${file.old_path} → ${file.path}` : file.path);
    const stat = el("span", "diff-stat");
    stat.append(el("span", "add", `+${file.additions}`), " ", el("span", "del", `−${file.deletions}`));
    const status = el("span", `diff-status ${file.status}`, file.status.charAt(0).toUpperCase());
    status.title = file.status;
    status.setAttribute("aria-label", file.status);
    summary.append(status, path, stat);
    details.append(summary);
    details.addEventListener("toggle", () => {
      if (!details.open || details.querySelector(".diff-body")) return;
      const body = el("div", "diff-body");
      if (file.is_binary) {
        body.append(el("div", "h", "Binary file"));
      } else if (file.patch == null) {
        body.append(el("div", "h", "Too large to show on the phone."));
      } else {
        for (const line of file.patch.split("\n")) {
          if (/^(diff --git|index |--- |\+\+\+ |new file|deleted file|similarity|rename )/.test(line)) continue;
          const cls = line.startsWith("@@") ? "h" : line.startsWith("+") ? "a" : line.startsWith("-") ? "d" : "";
          body.append(el("div", cls, line || " "));
        }
      }
      details.append(body);
    });
    return details;
  }));
}

// ---- TODOs --------------------------------------------------------------

const TODO_STATUS_LABEL = { not_started: "not started", in_progress: "in progress", completed: "done" };
const TODO_NEXT_STATUS = { not_started: "in_progress", in_progress: "completed", completed: "not_started" };

async function showTodos(id) {
  const feature = findFeature(id);
  showView("todos", feature ? `${feature.feature_name} · TODOs` : "TODOs");
  $("todo-lists").replaceChildren(el("p", "muted", "Loading…"));
  await loadTodos(id);
}

async function loadTodos(id) {
  try {
    const data = await action({ action: "list_todos", feature_id: id });
    if (currentRoute().kind !== "t" || currentRoute().id !== id) return;
    renderTodos(id, data);
  } catch (e) {
    $("todo-lists").replaceChildren(el("p", "error", e.message));
  }
}

async function todoAction(id, body) {
  try {
    await action(body);
  } catch (e) {
    toast(e.message, true);
  }
  await loadTodos(id);
}

function renderTodos(featureId, data) {
  const note = $("todos-note");
  note.hidden = data.editable;
  note.textContent = "TODOs are open on the desk, so they're read-only here until you close them there.";
  $("todo-lists").replaceChildren(...data.lists.map((list) => {
    const section = el("section");
    section.append(el("h2", null, list.label));
    if (list.scratchpad) section.append(el("p", "scratchpad", list.scratchpad));
    if (data.editable) {
      const form = el("form", "todo-add");
      const input = el("input");
      input.placeholder = "Add a TODO…";
      input.enterKeyHint = "done";
      const add = el("button", "small", "Add");
      form.append(input, add);
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        const title = input.value.trim();
        if (!title) return;
        add.disabled = true;
        await todoAction(featureId, { action: "add_todo", feature_id: featureId, scope: list.scope, title });
      });
      section.append(form);
    }
    const ul = el("ul", "list");
    ul.append(...list.items.map((todo) => {
      const li = el("li", `todo-item${todo.status === "completed" ? " done" : ""}`);
      const check = el("input");
      check.type = "checkbox";
      check.checked = todo.status === "completed";
      check.disabled = !data.editable;
      check.addEventListener("change", () => todoAction(featureId, {
        action: "set_todo_status",
        todo_id: todo.id,
        status: check.checked ? "completed" : "not_started",
      }));
      const text = el("div", "grow");
      text.append(el("div", "item-title", todo.title));
      if (todo.body) text.append(el("div", "item-sub", todo.body));
      const status = el("button", `todo-status ${todo.status}`, TODO_STATUS_LABEL[todo.status] ?? todo.status);
      status.disabled = !data.editable;
      status.title = "Change status";
      status.addEventListener("click", () => todoAction(featureId, {
        action: "set_todo_status", todo_id: todo.id, status: TODO_NEXT_STATUS[todo.status] ?? "not_started",
      }));
      text.append(status);
      li.append(check, text);
      if (data.editable && todo.status !== "completed") {
        const start = el("button", "todo-status", todo.status === "in_progress" ? "Open agent" : "Start agent");
        start.addEventListener("click", async () => {
          start.disabled = true;
          try {
            const result = await action({ action: "start_todo", feature_id: featureId, todo_id: todo.id });
            if (result.prompt) pendingPrompt = { sessionId: result.session_id, text: result.prompt };
            await refresh();
            navigate(`#/s/${encodeURIComponent(result.session_id)}`);
          } catch (e) {
            toast(e.message, true);
            start.disabled = false;
          }
        });
        text.append(" ", start);
      }
      if (data.editable) {
        const remove = el("button", "remove", "×");
        remove.setAttribute("aria-label", `Delete ${todo.title}`);
        remove.addEventListener("click", () => {
          if (confirm(`Delete "${todo.title}"?`)) {
            todoAction(featureId, { action: "delete_todo", todo_id: todo.id });
          }
        });
        li.append(remove);
      }
      return li;
    }));
    if (list.items.length === 0) ul.append(el("p", "muted small-text", "Nothing here."));
    section.append(ul);
    return section;
  }));
}

// ---- New feature --------------------------------------------------------

function showNewFeature() {
  showView("new", "New feature");
  $("new-error").hidden = true;
  renderNewProjects();
}

function renderNewProjects() {
  const select = $("new-project");
  const current = select.value;
  const projects = snapshot?.projects ?? [];
  if (select.options.length === projects.length &&
      [...select.options].every((o, i) => o.value === projects[i].name)) return;
  select.replaceChildren(...projects.map((p) => {
    const option = el("option", null, `${p.name} (${p.preferred_agent})`);
    option.value = p.name;
    return option;
  }));
  if (projects.some((p) => p.name === current)) select.value = current;
}

async function createFeature(event) {
  event.preventDefault();
  const submit = $("new-submit");
  const error = $("new-error");
  error.hidden = true;
  submit.disabled = true;
  submit.textContent = "Creating…";
  try {
    const featureId = await action({
      action: "create_feature",
      project_name: $("new-project").value,
      branch: $("new-branch").value.trim(),
      agent: $("new-agent").value || null,
      mode: $("new-mode").value || null,
      use_worktree: $("new-worktree").value === "" ? null : $("new-worktree").value === "true",
      review: $("new-review").checked,
    });
    $("new-branch").value = "";
    await refresh();
    navigate(featureId ? `#/f/${encodeURIComponent(featureId)}` : "#/");
  } catch (e) {
    error.textContent = e.message;
    error.hidden = false;
  } finally {
    submit.disabled = false;
    submit.textContent = "Create feature";
  }
}

// ---- Session / terminal -------------------------------------------------

let term = null; // { sessionId, socket, retry, gone, frame, xterm, history }
// A prompt to seed a session's input box with when it opens (start_todo).
let pendingPrompt = null;
let ctrlSticky = false;

// Brief is the overlay's default: its window is usually too small to read
// a terminal in. Elsewhere the default stays Simple.
function termMode() {
  const stored = storageGet(TERM_MODE_KEY);
  if (stored === "full" || stored === "simple" || stored === "brief") return stored;
  return overlayOn() ? "brief" : "simple";
}

function showSession(id) {
  const found = findSession(id);
  if (found && overlayOn()) rememberOverlaySession(found.feature.feature_id, id);
  showView("session", found ? `${found.feature.feature_name} · ${found.session.label}` : "Session");
  applyTermMode();
  if (term?.sessionId !== id) {
    closeTerminal();
    openTerminal(id);
    action({ action: "session_opened", session_id: id }).catch(() => {});
  }
  if (pendingPrompt?.sessionId === id) {
    const box = $("send-text");
    box.value = pendingPrompt.text;
    pendingPrompt = null;
    autosize(box);
    setTermStatus("Review the prompt below, then Send. The agent may take a moment to start.");
  }
}

function renderSessionHeader(id) {
  const found = findSession(id);
  if (found) $("title").textContent = `${found.feature.feature_name} · ${found.session.label}`;
}

function setTermStatus(text) {
  $("term-status").textContent = text;
}

function openTerminal(sessionId) {
  syncTtsWanted(); // warm a stopped natural voice before the first brief
  term = {
    sessionId, socket: null, retry: null, gone: false, frame: null, xterm: null, history: null,
    brief: newBrief(),
  };
  setHistoryButton();
  $("screen").textContent = "";
  renderBrief();
  connectTerminal();
}

function connectTerminal() {
  if (!term || term.gone) return;
  const current = term;
  setTermStatus("Connecting…");
  const scheme = location.protocol === "https:" ? "wss" : "ws";
  const socket = new WebSocket(
    `${scheme}://${location.host}/sessions/${encodeURIComponent(current.sessionId)}/terminal`,
  );
  current.socket = socket;
  socket.addEventListener("open", () => {
    socket.send(JSON.stringify({ type: "auth", token: loadCredential()?.token }));
    setTermStatus("");
  });
  socket.addEventListener("message", (event) => {
    let message;
    try { message = JSON.parse(event.data); } catch { return; }
    if (message.type === "frame") {
      current.frame = message;
      renderFrame();
      noteFrameForBrief(current);
    } else if (message.type === "history") {
      current.history = message.ansi;
      setHistoryButton();
      renderFrame();
      const screen = $("screen");
      screen.scrollTop = screen.scrollHeight - screen.clientHeight * 1.5;
    } else if (message.type === "gone") {
      current.gone = true;
      setTermStatus(message.message);
    } else if (message.type === "error") {
      if (message.message === "unauthorized") {
        current.gone = true;
        clearCredential();
        route();
      } else {
        toast(message.message, true);
      }
    }
  });
  socket.addEventListener("close", () => {
    if (term !== current || current.gone) return;
    setTermStatus("Disconnected — reconnecting…");
    current.retry = setTimeout(connectTerminal, 1500);
  });
}

function closeTerminal() {
  if (!term) return;
  const current = term;
  term = null;
  stopSpeaking();
  clearTimeout(current.retry);
  clearTimeout(current.brief.timer);
  current.gone = true;
  current.socket?.close();
  current.xterm?.dispose();
  $("xterm").replaceChildren();
}

function sendTerminal(message) {
  if (term && message.type !== "history" && term.history != null) {
    term.history = null;
    setHistoryButton();
    renderFrame();
  }
  if (term?.socket?.readyState === WebSocket.OPEN) {
    term.socket.send(JSON.stringify(message));
    return true;
  }
  toast("Not connected", true);
  return false;
}

function sendKey(name) {
  sendTerminal({ type: "key", name });
}

function setHistoryButton() {
  $("history-toggle").textContent = term?.history != null ? "Live" : "History";
}

function toggleHistory() {
  if (!term) return;
  if (term.history != null) {
    term.history = null;
    setHistoryButton();
    renderFrame();
    return;
  }
  if (termMode() !== "simple") {
    storageSet(TERM_MODE_KEY, "simple");
    applyTermMode();
  }
  sendTerminal({ type: "history", lines: HISTORY_LINES });
}

const BRIEF_FONT_DEFAULT = 15;

function briefFontSize() {
  return Number(storageGet(BRIEF_FONT_KEY)) || BRIEF_FONT_DEFAULT;
}

function applyFontSize() {
  const size = Number(storageGet(TERM_FONT_KEY)) || 12;
  $("screen").style.fontSize = `${size}px`;
  // The brief and the reply box follow their own size (set only once the
  // person has picked one), so the phone's layout is left as it was.
  const root = document.documentElement.style;
  if (storageGet(BRIEF_FONT_KEY)) root.setProperty("--brief-font", `${briefFontSize()}px`);
  else root.removeProperty("--brief-font");
}

// A−/A+ resize what the open view shows: the brief, or the simple terminal.
function bumpFont(delta) {
  const bump = (key, current, min, max) => storageSet(key, String(Math.max(min, Math.min(max, current + delta))));
  const termSize = Number(storageGet(TERM_FONT_KEY)) || 12;
  if (overlayOn()) {
    // One control for the whole overlay: the brief, the reply box, the menu
    // and the simple terminal grow together.
    bump(BRIEF_FONT_KEY, briefFontSize(), 11, 32);
    bump(TERM_FONT_KEY, termSize, 7, 22);
  } else {
    bump(TERM_FONT_KEY, termSize, 7, 22);
  }
  applyFontSize();
  renderOverlayMenu();
}

function applyTermMode() {
  applyFontSize();
  const mode = termMode();
  $("mode-brief").setAttribute("aria-selected", String(mode === "brief"));
  $("brief").hidden = mode !== "brief";
  $("mode-simple").setAttribute("aria-selected", String(mode === "simple"));
  $("mode-full").setAttribute("aria-selected", String(mode === "full"));
  $("screen").hidden = mode !== "simple";
  $("xterm").hidden = mode !== "full";
  $("fit-toggle").hidden = mode !== "simple";
  $("font-down").hidden = mode !== "simple";
  $("font-up").hidden = mode !== "simple";
  const wrap = storageGet(TERM_WRAP_KEY) !== "off";
  $("screen").classList.toggle("wrap", wrap);
  $("fit-toggle").textContent = wrap ? "No wrap" : "Wrap";
  renderOverlayMenu();
  if (mode === "full") ensureXterm().then(renderFrame);
  else renderFrame();
  if (mode === "brief" && term) {
    renderBrief();
    if (term.frame && (term.brief.dirty || !term.brief.text)) autoBrief(term);
  }
}

// ---- Read aloud ------------------------------------------------------------
//
// Overlay menu: speak a new brief. With a local speech service configured
// (`remote_tts_url`, e.g. Kokoro: scripts/tts/kokoro-tts.py), AMF makes the
// audio and the page plays it a sentence at a time, so the first sentence
// starts while the rest are made. Otherwise, or if the service stops
// answering, it uses the browser's own `speechSynthesis` voices. Off, only
// when the feature needs you, or always. The brief shown when a session
// opens isn't spoken unless "Read on open" is on, the same text is never spoken
// twice, and Refresh speaks its result.

const SPEAK_KEY = "amf-remote-speak";
const SPEAK_RATE_KEY = "amf-remote-speak-rate";
const SPEAK_OPEN_KEY = "amf-remote-speak-open";
const SPEAK_VOICE_KEY = "amf-remote-speak-voice";
const TTS_VOICE_KEY = "amf-remote-tts-voice";
const NATURAL_KEY = "amf-remote-natural"; // "on" once the person has chosen the natural voice
const SPEAK_MODES = ["off", "needs", "always"];
const SPEAK_LABELS = { off: "Off", needs: "When it needs me", always: "Every new summary" };
const TTS_DEFAULT_VOICE = "af_heart";
const TTS_RECHECK_MS = 60_000;
const speechOk = "speechSynthesis" in window && "SpeechSynthesisUtterance" in window;

// What `GET /tts` last said; `at` is when we asked.
const tts = { available: false, voices: [], at: 0, asking: null, state: "not_installed", detail: "", progress: null };
let ttsWantedSent = 0; // when we last told AMF read-aloud is on (0: not on)
let ttsPoll = null;
let ttsAnnounce = false; // say "ready" when a just-installed voice comes up
let speakGen = 0; // bumped to cancel whatever is being spoken
let ttsAudio = null;
let ttsAbort = null;

function speakMode() {
  const stored = storageGet(SPEAK_KEY);
  return (speechOk || tts.available) && SPEAK_MODES.includes(stored) ? stored : "off";
}

// The natural voice is opt-in, per device: nothing is installed or started
// until it's switched on. A service the person runs themselves
// (`remote_tts_url`) counts as their choice already.
function naturalOn() {
  return tts.state === "external" || storageGet(NATURAL_KEY) === "on";
}

// Whether speech comes from the speech service rather than the browser.
function useEngine() {
  return tts.available && naturalOn();
}

// Opt-in: also read the summary that's already there when a session opens.
function readOnOpen() {
  return storageGet(SPEAK_OPEN_KEY) === "on";
}

function speakRate() {
  return Math.max(0.6, Math.min(2, Number(storageGet(SPEAK_RATE_KEY)) || 1));
}

// Ask AMF whether a speech service is there. Resolves true when the answer
// changed, so the menu can redraw.
function refreshTts(force = false) {
  if (tts.asking) return tts.asking;
  // Not paired yet: nothing to ask, and a 401 would send the page to pairing.
  if (!loadCredential()?.token) return Promise.resolve(false);
  const ttl = ttsComingUp() || (!tts.available && tts.state === "installed") ? 2500 : TTS_RECHECK_MS;
  if (!force && tts.at && Date.now() - tts.at < ttl) return Promise.resolve(false);
  tts.asking = (async () => {
    const view = () => JSON.stringify([tts.available, tts.voices, tts.state, tts.detail, tts.progress]);
    const before = view();
    try {
      const response = await fetch("/tts", { headers: authHeaders() });
      if (handleUnauthorized(response)) throw new Error("unpaired");
      const info = response.ok ? await response.json() : {};
      tts.available = !!info.available;
      tts.voices = tts.available ? (info.voices ?? []) : [];
      tts.state = info.state ?? "not_installed";
      tts.detail = info.detail ?? "";
      tts.progress = info.progress ?? null;
    } catch {
      tts.available = false;
      tts.voices = [];
    }
    tts.at = Date.now();
    tts.asking = null;
    pollTtsWhileComingUp();
    return before !== view();
  })();
  return tts.asking;
}

function ttsVoice() {
  const saved = storageGet(TTS_VOICE_KEY);
  if (tts.voices.includes(saved)) return saved;
  return tts.voices.includes(TTS_DEFAULT_VOICE) ? TTS_DEFAULT_VOICE : tts.voices[0];
}

// Voices in the page's language first; the list can be empty until the
// browser has loaded them (`voiceschanged`).
function speechVoices() {
  if (!speechOk) return [];
  const voices = speechSynthesis.getVoices();
  const lang = (navigator.language || "en").split("-")[0].toLowerCase();
  const local = voices.filter((v) => v.lang.toLowerCase().startsWith(lang));
  return local.length ? local : voices;
}

function chosenVoice() {
  const voices = speechVoices();
  return voices.find((v) => v.name === storageGet(SPEAK_VOICE_KEY)) ?? voices.find((v) => v.default) ?? voices[0];
}

// "Microsoft Zira - English (United States)" → "Zira"
function shortVoiceName(voice) {
  return voice ? voice.name.replace(/^Microsoft\s+/, "").split(/\s+-\s+/)[0] : "none found";
}

// Kokoro names its voices "af_heart": accent (a American, b British), sex
// (f, m), then a name. → "Heart (US, female)"
function ttsVoiceName(name) {
  const match = /^([ab])([fm])_(.+)$/.exec(name ?? "");
  if (!match) return name ?? "none found";
  const word = match[3][0].toUpperCase() + match[3].slice(1);
  return `${word} (${match[1] === "a" ? "US" : "UK"}, ${match[2] === "f" ? "female" : "male"})`;
}

function currentVoiceLabel() {
  return useEngine() ? ttsVoiceName(ttsVoice()) : shortVoiceName(chosenVoice());
}

// The text to speak for a brief. It only ever turns symbols into spaces or
// punctuation, never adds or merges words, so its words line up one for one
// with the brief's: that's how the word being spoken is found on screen.
function speakableText(text) {
  return text
    .replace(/[`*_#>]/g, " ")
    .replace(/\s*·\s*/g, ", ")
    .replace(/\n+/g, ". ")
    .replace(/[ \t]{2,}/g, " ")
    .replace(/\.\s*\./g, ".")
    .trim();
}

// ---- Following along ---------------------------------------------------------
//
// While a brief is read, the word being spoken is highlighted. The browser
// reports each word's position exactly. The speech service makes one clip per
// sentence, so the sentence is exact and the word within it is estimated from
// how far through the clip playback is, weighted by syllables and pauses.

const WORD_RE = /[\p{L}\p{N}]+(?:['’][\p{L}\p{N}]+)*/gu;
function wordTokens(text) {
  return [...text.matchAll(WORD_RE)].map((m) => ({ start: m.index, end: m.index + m[0].length, word: m[0] }));
}

// Cumulative share of a sentence's time at the end of each of its words.
function wordTimeline(sentence) {
  const tokens = wordTokens(sentence);
  const weights = tokens.map((t) => {
    const base = /\d/.test(t.word) ? Math.max(1, t.word.length * 0.8) : (t.word.toLowerCase().match(/[aeiouy]+/g) ?? []).length || 1;
    const pause = /[,;:]/.test(sentence[t.end] ?? "") ? 0.6 : 0;
    return base + pause;
  });
  const total = weights.reduce((a, b) => a + b, 0) || 1;
  let sum = 0;
  return weights.map((w) => (sum += w) / total);
}

function wordAtFraction(timeline, fraction) {
  const at = timeline.findIndex((end) => fraction <= end);
  return at === -1 ? Math.max(0, timeline.length - 1) : at;
}

let speaking = false;
let followedText = null; // the brief whose words are being highlighted
let highlighted = null;

function clearHighlight() {
  highlighted?.classList.remove("speaking");
  highlighted = null;
  followedText = null;
}

function highlightWord(index) {
  const node = $("brief-text");
  // Only while the brief on screen is the one being read.
  if (followedText == null || node.dataset.text !== followedText) return;
  const word = node.children[index];
  if (!word || word === highlighted) return;
  highlighted?.classList.remove("speaking");
  word.classList.add("speaking");
  highlighted = word;
  word.scrollIntoView({ block: "nearest" });
}

function setSpeaking(on) {
  speaking = on;
  if (!on) clearHighlight();
  updateSpeakButtons();
}

// Read replays the brief on screen; Stop is there while it's being read.
function updateSpeakButtons() {
  $("brief-read").hidden = speakMode() === "off" || !term?.brief.text;
  $("brief-stop").hidden = !speaking;
}

// The brief as words in spans (everything between them stays text), so a word
// can be highlighted. Rebuilt only when the text changes.
function renderBriefText(text) {
  const node = $("brief-text");
  if (node.dataset.text === text) return;
  node.dataset.text = text;
  const parts = [];
  let at = 0;
  for (const token of wordTokens(text)) {
    if (token.start > at) parts.push(text.slice(at, token.start));
    parts.push(el("span", "w", token.word));
    at = token.end;
  }
  if (at < text.length) parts.push(text.slice(at));
  highlighted = null;
  node.replaceChildren(...parts);
}

// Sentences, with fragments folded into a neighbour so each request is worth
// making.
function sentences(text) {
  const raw = text.match(/[^.!?]+[.!?]+["')\]]*\s*|[^.!?]+$/g) ?? [text];
  const out = [];
  for (const part of raw.map((p) => p.trim()).filter(Boolean)) {
    if (out.length && (out[out.length - 1].length < 25 || part.length < 12)) out[out.length - 1] += ` ${part}`;
    else out.push(part);
  }
  return out;
}

async function fetchClip(text, signal) {
  const response = await fetch("/tts", {
    method: "POST",
    headers: authHeaders({ "Content-Type": "application/json" }),
    body: JSON.stringify({ text, voice: ttsVoice(), speed: speakRate() }),
    signal,
  });
  if (handleUnauthorized(response)) throw new Error("This device is no longer paired.");
  if (!response.ok) throw new Error(await responseError(response));
  return URL.createObjectURL(await response.blob());
}

// Play one clip. `follow` ({base, timeline}) highlights the word being spoken.
function playClip(url, follow) {
  return new Promise((resolve) => {
    const audio = new Audio(url);
    ttsAudio = audio;
    let frame = 0;
    const tick = () => {
      if (follow && audio.duration > 0) {
        highlightWord(follow.base + wordAtFraction(follow.timeline, audio.currentTime / audio.duration));
      }
      frame = requestAnimationFrame(tick);
    };
    const done = () => {
      cancelAnimationFrame(frame);
      URL.revokeObjectURL(url);
      if (ttsAudio === audio) ttsAudio = null;
      resolve();
    };
    audio.onended = done;
    audio.onerror = done;
    audio.onplay = () => { frame = requestAnimationFrame(tick); };
    if (follow) highlightWord(follow.base);
    audio.play().catch(done);
  });
}

// Resolves true when it handed the rest to the system voice, which is still
// talking and will clear `speaking` itself.
async function speakWithEngine(text, gen, follow) {
  const parts = sentences(text);
  // Where each sentence's words start in the whole text.
  let base = 0;
  const bases = parts.map((part) => {
    const at = base;
    base += wordTokens(part).length;
    return at;
  });
  ttsAbort = new AbortController();
  const { signal } = ttsAbort;
  // One sentence ahead: the next is being made while this one plays.
  let next = fetchClip(parts[0], signal);
  for (let i = 0; i < parts.length; i++) {
    let url;
    try {
      url = await next;
    } catch (e) {
      if (gen !== speakGen) return;
      // The service stopped answering: finish with the system voice.
      tts.available = false;
      tts.voices = [];
      tts.at = Date.now();
      toast("Speech service isn't answering — using the system voice", true);
      speakWithBrowser(parts.slice(i).join(" "), { gen, base: bases[i], follow });
      return true;
    }
    if (gen !== speakGen) {
      URL.revokeObjectURL(url);
      return;
    }
    if (i + 1 < parts.length) {
      next = fetchClip(parts[i + 1], signal);
      next.catch(() => {}); // reported when it's awaited
    }
    await playClip(url, follow ? { base: bases[i], timeline: wordTimeline(parts[i]) } : null);
    if (gen !== speakGen) return;
  }
}

// `base` is how many words precede `text` in the brief, for a resumed read.
function speakWithBrowser(text, { gen = speakGen, base = 0, follow = false } = {}) {
  if (!speechOk || !text) {
    if (gen === speakGen) setSpeaking(false);
    return;
  }
  speechSynthesis.cancel();
  const utterance = new SpeechSynthesisUtterance(text);
  utterance.rate = speakRate();
  const voice = chosenVoice();
  if (voice) utterance.voice = voice;
  if (follow) {
    const starts = wordTokens(text).map((t) => t.start);
    utterance.onboundary = (event) => {
      if (event.name !== "word" || gen !== speakGen) return;
      let at = 0; // the last word that starts at or before the spoken position
      for (let i = 0; i < starts.length && starts[i] <= event.charIndex; i++) at = i;
      highlightWord(base + at);
    };
  }
  const end = () => { if (gen === speakGen) setSpeaking(false); };
  utterance.onend = end;
  utterance.onerror = end;
  speechSynthesis.speak(utterance);
}

// `brief`: this is the brief on screen, so follow along in it.
async function speak(text, { brief = false } = {}) {
  const spoken = speakableText(text ?? "");
  if (!spoken) return;
  stopSpeaking();
  const gen = speakGen;
  // Only highlight when the words line up one for one.
  const follow = brief && wordTokens(text).length === wordTokens(spoken).length;
  if (follow) followedText = text;
  setSpeaking(true);
  await refreshTts();
  syncTtsWanted(); // wakes a stopped service for the next brief
  if (gen !== speakGen) return;
  if (useEngine()) {
    const handedOff = await speakWithEngine(spoken, gen, follow);
    if (!handedOff && gen === speakGen) setSpeaking(false);
  } else {
    speakWithBrowser(spoken, { gen, follow });
  }
}

function stopSpeaking() {
  speakGen++;
  setSpeaking(false);
  ttsAbort?.abort();
  ttsAbort = null;
  const audio = ttsAudio;
  ttsAudio = null;
  if (audio) {
    audio.pause();
    audio.onended?.();
  }
  if (speechOk) speechSynthesis.cancel();
}

function maybeSpeak(current) {
  const brief = current.brief;
  const mode = speakMode();
  if (mode === "off" || !brief.text || brief.pending || brief.dirty) return;
  // Another computer is on screen in the overlay: this one counts as missed.
  if (window.amfBackground) {
    brief.spoken = brief.text;
    return;
  }
  // `null`: nothing shown yet. The first brief is the one on screen as the
  // session opens, so it counts as heard unless "Read on open" is on, which
  // reads it whether or not the session needs you.
  if (brief.spoken == null) {
    brief.spoken = brief.text;
    if (readOnOpen()) speak(brief.text, { brief: true });
    return;
  }
  if (brief.spoken === brief.text) return;
  if (mode === "needs" && !findSession(current.sessionId)?.feature.needs_attention) return;
  brief.spoken = brief.text;
  speak(brief.text, { brief: true });
}

function setSpeakMode(next) {
  if (!SPEAK_MODES.includes(next)) return;
  storageSet(SPEAK_KEY, next);
  // A device without the natural voice has no service of its own to stop.
  syncTtsWanted({ turnedOff: next === "off" && naturalOn() });
  if (next === "off") stopSpeaking();
  else if (term) {
    // Switching on mid-session shouldn't read out the brief already shown.
    term.brief.spoken = term.brief.text || null;
    speak(`Reading aloud ${SPEAK_LABELS[next].toLowerCase()}.`);
  }
  renderOverlayMenu();
}

function chooseVoice(value) {
  if (!value) return;
  storageSet(useEngine() ? TTS_VOICE_KEY : SPEAK_VOICE_KEY, value);
  speak("This is how I sound.");
}

function bumpSpeakRate(delta) {
  storageSet(SPEAK_RATE_KEY, String(Math.round((speakRate() + delta) * 10) / 10));
  speak("This is how fast I read.");
  renderOverlayMenu();
}

if (speechOk) speechSynthesis.addEventListener("voiceschanged", () => renderOverlayMenu());

// ---- Natural voice: install and start ---------------------------------------
//
// AMF installs Kokoro on request (`setup_tts`, after the person agrees to the
// ~350 MB download) and runs it while read-aloud is on (`tts_wanted`). The
// page only asks, then watches `GET /tts` until the voice is up.

// `turnedOff`: the person just switched it off. AMF is told even if this page
// never asked for the service (it may have been reloaded since it did).
async function syncTtsWanted({ turnedOff = false } = {}) {
  await refreshTts();
  const on = speakMode() !== "off" && naturalOn();
  if (!on) {
    if (turnedOff || ttsWantedSent) {
      ttsWantedSent = 0;
      action({ action: "tts_wanted", wanted: false }).catch(() => {});
    }
    return;
  }
  // Only a voice AMF manages needs asking for; refresh well inside its idle limit.
  if (!["installed", "starting", "failed"].includes(tts.state)) return;
  if (Date.now() - ttsWantedSent < 120_000) return;
  ttsWantedSent = Date.now();
  action({ action: "tts_wanted", wanted: true }).catch(() => {});
}

async function installNaturalVoice() {
  const ok = confirm(
    "Download a natural-sounding voice (Kokoro)?\n\nAbout 350 MB, installed once on the computer running AMF. " +
    "It runs there, and nothing is sent anywhere. Needs Python 3 with venv.",
  );
  if (!ok) return false;
  try {
    await action({ action: "setup_tts" });
  } catch (e) {
    toast(e.message, true);
    return false;
  }
  return true;
}

// The menu entry: switch the natural voice on (installing it first, after
// asking) or off (which stops AMF's service).
async function toggleNatural() {
  const needsInstall = ["not_installed", "failed"].includes(tts.state);
  if (naturalOn() && !needsInstall) {
    storageSet(NATURAL_KEY, "off");
    stopSpeaking();
    ttsAnnounce = false;
    await syncTtsWanted({ turnedOff: true });
    renderOverlayMenu();
    return;
  }
  if (needsInstall && !(await installNaturalVoice())) return;
  storageSet(NATURAL_KEY, "on");
  ttsAnnounce = true;
  ttsWantedSent = 0;
  await refreshTts(true);
  await syncTtsWanted();
  renderOverlayMenu();
}

// A voice that is installing, or installed and about to start or loading.
function ttsComingUp() {
  if (tts.available) return false;
  return tts.state === "installing" || tts.state === "starting" || (tts.state === "installed" && ttsAnnounce);
}

// While a voice is coming up, keep the menu's status current, and say when
// it's ready.
function pollTtsWhileComingUp() {
  if (!ttsComingUp() || ttsPoll) return;
  const giveUp = Date.now() + 15 * 60_000;
  ttsPoll = setInterval(async () => {
    await refreshTts(true);
    if (tts.state === "installed" && ttsAnnounce) syncTtsWanted(); // installed: start it
    renderOverlayMenu();
    if (ttsComingUp() && Date.now() < giveUp) return;
    clearInterval(ttsPoll);
    ttsPoll = null;
    if (tts.state === "failed") {
      ttsAnnounce = false;
      toast(`Voice setup failed: ${tts.detail}`, true);
    } else if (tts.available && ttsAnnounce) {
      ttsAnnounce = false;
      speak("Natural voice ready.");
    }
  }, 1500);
}

// The install entry's text for the voice's state, or null for no entry.
function engineEntry() {
  if (speakMode() === "off" || tts.state === "external") return null;
  if (!naturalOn()) {
    return {
      text: "Natural voice: Off",
      title: "Free, and it runs on the computer running AMF. Installs about 350 MB the first time.",
      enabled: true,
    };
  }
  if (tts.available) return { text: "Natural voice: On", title: "Click to turn off", enabled: true };
  switch (tts.state) {
    case "not_installed": return { text: "Get the natural voice (≈350 MB)…", enabled: true };
    case "installing": {
      const pct = tts.progress == null ? "" : ` ${Math.round(tts.progress * 100)}%`;
      return { text: `Installing voice…${pct}`, title: tts.detail, enabled: false };
    }
    case "installed":
    case "starting": return { text: "Natural voice starting…", title: "Click to turn off", enabled: true };
    case "failed": return { text: "Voice setup failed. Try again", title: tts.detail, enabled: true };
    default: return null;
  }
}

// ---- Overlay session menu --------------------------------------------------
//
// In overlay mode the toolbar's Prompts, History, Wrap and text-size buttons
// are folded into one menu (`⋯`). Its entries click the real buttons, which
// stay in the page, hidden, so there is one implementation of each.

function renderOverlayMenu() {
  const mode = termMode();
  $("om-history").textContent = $("history-toggle").textContent === "Live" ? "Back to live" : "History";
  $("om-refresh").hidden = mode !== "brief";
  $("om-wrap").hidden = mode !== "simple";
  $("om-wrap").textContent = $("fit-toggle").textContent === "Wrap" ? "Wrap lines" : "Don't wrap lines";
  $("om-size").textContent = `${briefFontSize()}`;
  // Learn whether a speech service is there; redraw if that changes.
  refreshTts().then((changed) => { if (changed && !$("overlay-menu").hidden) renderOverlayMenu(); });
  renderSpeechMenu();
  updateSpeakButtons();
}

// The Read aloud submenu. A <select> is only rebuilt when its choices change,
// so a redraw (the voice list loading, an install ticking) doesn't close a
// dropdown the person has open.
function fillSelect(select, options, value) {
  const signature = JSON.stringify(options);
  if (select.dataset.signature !== signature) {
    select.replaceChildren(...options.map(([val, label]) => {
      const option = el("option", null, label);
      option.value = val;
      return option;
    }));
    select.dataset.signature = signature;
  }
  if (select.value !== value) select.value = value;
}

function renderSpeechMenu() {
  const mode = speakMode();
  const available = speechOk || tts.available;
  $("om-speech-open").hidden = !available;
  $("om-speech-state").textContent = SPEAK_LABELS[mode];
  $("om-mode").value = mode;
  $("om-autoread").hidden = mode === "off";
  $("om-autoread").textContent = `Read on open: ${readOnOpen() ? "on" : "off"}`;
  $("om-autoread").setAttribute("aria-checked", String(readOnOpen()));
  const speaking = mode !== "off";
  const entry = engineEntry();
  $("om-engine").hidden = !entry;
  if (entry) {
    $("om-engine").textContent = entry.text;
    $("om-engine").title = entry.title ?? "";
    $("om-engine").disabled = !entry.enabled;
  }
  $("om-voice-field").hidden = !speaking;
  if (useEngine()) {
    fillSelect($("om-voice-select"), tts.voices.map((v) => [v, ttsVoiceName(v)]), ttsVoice() ?? "");
  } else {
    const voices = speechVoices();
    fillSelect(
      $("om-voice-select"),
      voices.length ? voices.map((v) => [v.name, shortVoiceName(v)]) : [["", "none found"]],
      chosenVoice()?.name ?? "",
    );
  }
  $("om-rate-row").hidden = !speaking;
  $("om-rate").textContent = `${speakRate().toFixed(1)}×`;
  $("om-test").hidden = !speaking;
}

function showMenuPane(pane) {
  $("om-main").hidden = pane !== "main";
  $("om-speech").hidden = pane !== "speech";
  if (pane === "speech") renderSpeechMenu();
}

function setOverlayMenu(open) {
  if (open) {
    showMenuPane("main");
    renderOverlayMenu();
  }
  $("overlay-menu").hidden = !open;
  $("overlay-menu-btn").setAttribute("aria-expanded", String(open));
}

$("overlay-menu-btn").addEventListener("click", (event) => {
  event.stopPropagation();
  setOverlayMenu($("overlay-menu").hidden);
});
$("overlay-menu").addEventListener("click", (event) => {
  // Anything inside the menu (a dropdown included) keeps it open; only the
  // entries that run something close it.
  event.stopPropagation();
  const entry = event.target.closest("button");
  if (!entry) return;
  const real = { prompts: "prompts-open", history: "history-toggle", refresh: "brief-refresh", wrap: "fit-toggle" }[
    entry.dataset.menu
  ];
  if (entry.id === "om-down") bumpFont(-1);
  else if (entry.id === "om-up") bumpFont(1);
  else if (entry.id === "om-rate-down") bumpSpeakRate(-0.1);
  else if (entry.id === "om-rate-up") bumpSpeakRate(0.1);
  else if (entry.dataset.menu === "speech") showMenuPane("speech");
  else if (entry.dataset.menu === "back") showMenuPane("main");
  else if (entry.dataset.menu === "engine") toggleNatural();
  else if (entry.dataset.menu === "autoread") {
    storageSet(SPEAK_OPEN_KEY, readOnOpen() ? "off" : "on");
    renderSpeechMenu();
  }
  else if (entry.dataset.menu === "test") speak("AMF is reading summaries aloud.");
  else if (entry.dataset.menu === "layout") toggleLayout();
  else if (entry.dataset.menu === "computer") chooseComputer();
  if (!real) return;
  setOverlayMenu(false);
  $(real).click();
});
$("om-mode").addEventListener("change", (event) => setSpeakMode(event.target.value));
$("om-voice-select").addEventListener("change", (event) => chooseVoice(event.target.value));
document.addEventListener("click", () => setOverlayMenu(false));
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && !$("overlay-menu").hidden) {
    if (!$("om-speech").hidden) {
      showMenuPane("main");
      return;
    }
    setOverlayMenu(false);
    $("overlay-menu-btn").focus();
  }
});

// ---- Brief -----------------------------------------------------------------
//
// A few readable lines on where the session stands (`summarize_session`, a
// headless run on the desktop), instead of the terminal. It refreshes once
// the screen has changed and then held still for BRIEF_SETTLE_MS, which is
// when an agent has finished a turn or stopped to ask. AMF reuses a brief
// while the terminal is unchanged, and this page asks at most once per
// BRIEF_MIN_GAP_MS on its own, so a working agent costs few runs.

const BRIEF_SETTLE_MS = 3000;
const BRIEF_MIN_GAP_MS = 20000;

function newBrief() {
  return { text: "", at: 0, error: null, pending: false, dirty: false, lastAnsi: null, timer: null, lastRun: 0, spoken: null };
}

function noteFrameForBrief(current) {
  const brief = current.brief;
  if (brief.lastAnsi === current.frame.ansi) return;
  const first = brief.lastAnsi == null;
  brief.lastAnsi = current.frame.ansi;
  brief.dirty = true;
  if (termMode() !== "brief") return;
  clearTimeout(brief.timer);
  brief.timer = setTimeout(() => autoBrief(current), first ? 0 : BRIEF_SETTLE_MS);
  if (!first) renderBrief();
}

function autoBrief(current) {
  const brief = current.brief;
  if (term !== current || termMode() !== "brief" || !brief.dirty || brief.pending) return;
  // Don't pay for summaries nobody is looking at; `amfForeground` catches up.
  if (window.amfBackground) return;
  const wait = brief.lastRun + BRIEF_MIN_GAP_MS - Date.now();
  clearTimeout(brief.timer);
  if (wait > 0) {
    brief.timer = setTimeout(() => autoBrief(current), wait);
    return;
  }
  requestBrief(current);
}

async function requestBrief(current, { manual = false } = {}) {
  const brief = current.brief;
  if (brief.pending) return;
  brief.pending = true;
  brief.dirty = false;
  brief.lastRun = Date.now();
  renderBrief();
  try {
    // `fresh`: Refresh redoes it even if the terminal hasn't changed.
    const reply = await action({ action: "summarize_session", session_id: current.sessionId, fresh: manual });
    brief.text = reply?.brief ?? "";
    brief.at = Date.now();
    brief.cost = reply?.cost_usd ?? 0;
    brief.cached = !!reply?.cached;
    if (!brief.cached) brief.totalCost = (brief.totalCost ?? 0) + brief.cost;
    brief.error = null;
  } catch (e) {
    brief.error = e.message;
  }
  brief.pending = false;
  if (term !== current) return;
  renderBrief();
  if (manual && brief.text && !brief.error && speakMode() !== "off") {
    brief.spoken = brief.text;
    speak(brief.text, { brief: true });
  } else {
    maybeSpeak(current);
  }
  // The screen moved while this ran: brief again once it settles.
  if (brief.dirty) {
    clearTimeout(brief.timer);
    brief.timer = setTimeout(() => autoBrief(current), BRIEF_SETTLE_MS);
  }
}

// Briefs cost a fraction of a cent, so show enough digits to tell them apart.
function formatBriefCost(usd) {
  if (usd < 0.0001) return "<$0.0001";
  if (usd < 0.01) return `$${usd.toFixed(4)}`;
  return `$${usd.toFixed(2)}`;
}

function renderBrief() {
  const brief = term?.brief;
  if (!brief) return;
  renderBriefText(brief.text || (brief.pending ? "" : brief.error ?? ""));
  let meta = "";
  if (brief.pending) meta = "Summarizing…";
  else if (brief.error && brief.text) meta = brief.error;
  else if (brief.dirty && brief.text) meta = "Working…";
  else if (brief.at) {
    meta = `Updated ${new Date(brief.at).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}`;
    meta += ` · ~${formatBriefCost(brief.cost)}${brief.cached ? " (reused)" : ""}`;
    if (brief.totalCost > brief.cost || (brief.cached && brief.totalCost > 0)) {
      meta += ` · ${formatBriefCost(brief.totalCost)} total`;
    }
  }
  $("brief-meta").textContent = meta;
  $("brief-meta").title = meta;
  $("brief").classList.toggle("stale", brief.pending || (brief.dirty && !!brief.text));
  $("brief-refresh").disabled = brief.pending;
  updateSpeakButtons();
}

function renderFrame() {
  const frame = term?.frame;
  if (!frame) return;
  if (termMode() === "full") {
    if (term.xterm) writeXtermFrame(term.xterm, frame);
    return;
  }
  const screen = $("screen");
  // History is a snapshot, not a stream: while it's open, keep the reader's
  // place instead of re-rendering under them.
  if (term.history != null) {
    if (!screen.dataset.history) {
      screen.innerHTML = ansiToHtml(term.history, null) +
        '<span class="history-mark">— end of history · tap History to go live —</span>';
      screen.dataset.history = "1";
    }
    return;
  }
  delete screen.dataset.history;
  const atBottom = screen.scrollTop + screen.clientHeight >= screen.scrollHeight - 8;
  screen.innerHTML = ansiToHtml(frame.ansi, frame.cursor_visible ? frame : null);
  if (atBottom) screen.scrollTop = screen.scrollHeight;
}

// ---- Prompt library sheet ------------------------------------------------

function closeSheet() {
  $("sheet").hidden = true;
  $("sheet-body").replaceChildren();
}

async function openPrompts() {
  const found = findSession(currentRoute().id);
  if (!found) return;
  $("sheet").hidden = false;
  $("sheet-title").textContent = "Prompts";
  $("sheet-body").replaceChildren(el("p", "muted", "Loading…"));
  try {
    const prompts = await action({ action: "list_prompts", feature_id: found.feature.feature_id });
    if (prompts.length === 0) {
      $("sheet-body").replaceChildren(el("p", "muted",
        "No saved prompts. Add them at the desk (L on the dashboard) or in amf.json."));
      return;
    }
    const ul = el("ul", "list");
    ul.append(...prompts.map((p) => {
      const li = el("li");
      li.append(el("div", "item-title", p.name));
      li.append(el("div", "item-sub", [p.source, p.description].filter(Boolean).join(" · ")));
      li.append(el("div", "prompt-body", p.body));
      li.addEventListener("click", () => choosePrompt(p));
      return li;
    }));
    $("sheet-body").replaceChildren(ul);
  } catch (e) {
    $("sheet-body").replaceChildren(el("p", "error", e.message));
  }
}

function choosePrompt(prompt) {
  if (prompt.slots.length === 0) return insertPrompt(prompt.body, {});
  $("sheet-title").textContent = prompt.name;
  const form = el("form", "form");
  const inputs = prompt.slots.map((slot) => {
    const label = el("label", null, slot.label);
    let input;
    if (slot.kind === "select") {
      input = el("select");
      input.append(...slot.options.map((o) => {
        const option = el("option", null, o);
        option.value = o;
        return option;
      }));
    } else if (slot.kind === "multiline") {
      input = el("textarea");
      input.rows = 3;
    } else {
      input = el("input");
    }
    if (slot.default != null) input.value = slot.default;
    label.append(input);
    form.append(label);
    return [slot.key, input];
  });
  const insert = el("button", null, "Insert");
  insert.type = "submit";
  form.append(insert);
  form.addEventListener("submit", (e) => {
    e.preventDefault();
    insertPrompt(prompt.body, Object.fromEntries(inputs.map(([key, input]) => [key, input.value])));
  });
  $("sheet-body").replaceChildren(form);
  inputs[0]?.[1].focus();
}

async function insertPrompt(body, values) {
  try {
    const text = await action({ action: "render_prompt", body, values });
    const box = $("send-text");
    box.value = box.value ? `${box.value}\n${text}` : text;
    autosize(box);
    closeSheet();
    box.focus();
  } catch (e) {
    toast(e.message, true);
  }
}

// ---- Full view: xterm.js (loaded on first use) ---------------------------

let xtermLoading = null;

function loadScript(src, integrity) {
  return new Promise((resolve, reject) => {
    const script = el("script");
    script.src = src;
    script.integrity = integrity;
    script.crossOrigin = "anonymous";
    script.onload = resolve;
    script.onerror = () => reject(new Error(`Couldn't load ${src}`));
    document.head.append(script);
  });
}

function loadXterm() {
  if (window.Terminal) return Promise.resolve();
  if (!xtermLoading) {
    const base = `https://cdn.jsdelivr.net/npm/@xterm/xterm@${XTERM_VERSION}`;
    const css = el("link");
    css.rel = "stylesheet";
    css.href = `${base}/css/xterm.css`;
    css.integrity = XTERM_CSS_SRI;
    css.crossOrigin = "anonymous";
    document.head.append(css);
    xtermLoading = loadScript(`${base}/lib/xterm.js`, XTERM_JS_SRI).catch((e) => {
      xtermLoading = null;
      throw e;
    });
  }
  return xtermLoading;
}

async function ensureXterm() {
  if (!term || term.xterm) return;
  const current = term;
  try {
    await loadXterm();
  } catch (e) {
    toast(`${e.message} — using the simple view`, true);
    storageSet(TERM_MODE_KEY, "simple");
    applyTermMode();
    return;
  }
  if (term !== current || current.xterm) return;
  const xterm = new window.Terminal({
    cols: current.frame?.cols ?? 80,
    rows: current.frame?.rows ?? 24,
    fontSize: 12,
    scrollback: 0,
    convertEol: false,
    theme: { background: "#0d1117", foreground: "#e6edf3" },
  });
  xterm.open($("xterm"));
  xterm.onData((data) => {
    if (ctrlSticky && data.length === 1 && /[a-z@\[\]\\^_ ]/i.test(data)) {
      setCtrl(false);
      sendKey(`C-${data.toLowerCase() === " " ? "Space" : data.toLowerCase()}`);
      return;
    }
    sendTerminal({ type: "input", data });
  });
  current.xterm = xterm;
}

function fitXterm(xterm, cols) {
  // Scale the font so the desk's column count fits the phone's width;
  // past a readable minimum, scroll sideways instead.
  const width = $("xterm").clientWidth - 4;
  const size = Math.max(7, Math.min(14, Math.floor((width / cols) / 0.6)));
  if (xterm.options.fontSize !== size) xterm.options.fontSize = size;
}

function writeXtermFrame(xterm, frame) {
  if (xterm.cols !== frame.cols || xterm.rows !== frame.rows) {
    xterm.resize(frame.cols, frame.rows);
  }
  fitXterm(xterm, frame.cols);
  const cursor = frame.cursor_visible
    ? `\x1b[${frame.cursor_y + 1};${frame.cursor_x + 1}H\x1b[?25h`
    : "\x1b[?25l";
  xterm.write(`\x1b[?25l\x1b[0m\x1b[H\x1b[2J${frame.ansi.replace(/\n/g, "\r\n")}\x1b[0m${cursor}`);
}

// ---- Simple view: ANSI (SGR only, which is all capture-pane emits) → HTML

const BASE16 = [
  "#484f58", "#ff7b72", "#3fb950", "#d29922", "#58a6ff", "#bc8cff", "#39c5cf", "#b1bac4",
  "#6e7681", "#ffa198", "#56d364", "#e3b341", "#79c0ff", "#d2a8ff", "#56d4dd", "#f0f6fc",
];

function color256(n) {
  if (n < 16) return BASE16[n];
  if (n >= 232) {
    const v = 8 + (n - 232) * 10;
    return `rgb(${v},${v},${v})`;
  }
  const i = n - 16;
  const level = (x) => (x === 0 ? 0 : 55 + x * 40);
  return `rgb(${level(Math.floor(i / 36))},${level(Math.floor(i / 6) % 6)},${level(i % 6)})`;
}

function escapeHtml(text) {
  return text.replace(/[&<>]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;" })[c]);
}

function applySgr(style, params) {
  const codes = params === "" ? [0] : params.split(/[;:]/).map((n) => parseInt(n, 10) || 0);
  for (let i = 0; i < codes.length; i++) {
    const c = codes[i];
    if (c === 0) Object.assign(style, { fg: null, bg: null, bold: false, dim: false, italic: false, underline: false, inverse: false });
    else if (c === 1) style.bold = true;
    else if (c === 2) style.dim = true;
    else if (c === 3) style.italic = true;
    else if (c === 4) style.underline = true;
    else if (c === 7) style.inverse = true;
    else if (c === 22) { style.bold = false; style.dim = false; }
    else if (c === 23) style.italic = false;
    else if (c === 24) style.underline = false;
    else if (c === 27) style.inverse = false;
    else if (c >= 30 && c <= 37) style.fg = BASE16[c - 30];
    else if (c >= 90 && c <= 97) style.fg = BASE16[c - 90 + 8];
    else if (c === 39) style.fg = null;
    else if (c >= 40 && c <= 47) style.bg = BASE16[c - 40];
    else if (c >= 100 && c <= 107) style.bg = BASE16[c - 100 + 8];
    else if (c === 49) style.bg = null;
    else if (c === 38 || c === 48) {
      const key = c === 38 ? "fg" : "bg";
      if (codes[i + 1] === 5) { style[key] = color256(codes[i + 2] ?? 0); i += 2; }
      else if (codes[i + 1] === 2) {
        style[key] = `rgb(${codes[i + 2] ?? 0},${codes[i + 3] ?? 0},${codes[i + 4] ?? 0})`;
        i += 4;
      }
    }
  }
}

function styleAttr(style) {
  let fg = style.fg;
  let bg = style.bg;
  if (style.inverse) [fg, bg] = [bg ?? "var(--term-bg)", fg ?? "var(--term-fg)"];
  const css = [];
  if (fg) css.push(`color:${fg}`);
  if (bg) css.push(`background:${bg}`);
  if (style.bold) css.push("font-weight:bold");
  if (style.dim) css.push("opacity:.7");
  if (style.italic) css.push("font-style:italic");
  if (style.underline) css.push("text-decoration:underline");
  return css.join(";");
}

function ansiToHtml(ansi, cursor) {
  const style = { fg: null, bg: null, bold: false, dim: false, italic: false, underline: false, inverse: false };
  let html = "";
  let open = "";
  let row = 0;
  let col = 0;
  const emit = (text) => {
    const attr = styleAttr(style);
    if (attr !== open) {
      if (open) html += "</span>";
      if (attr) html += `<span style="${attr}">`;
      open = attr;
    }
    html += text;
  };
  const re = /\x1b\[([0-9;:]*)([A-Za-z])|\x1b.|([^\x1b])/gs;
  let match;
  while ((match = re.exec(ansi)) !== null) {
    if (match[2] !== undefined) {
      if (match[2] === "m") applySgr(style, match[1]);
      continue;
    }
    const ch = match[3];
    if (ch === undefined) continue;
    if (ch === "\n") {
      if (cursor && row === cursor.cursor_y && col <= cursor.cursor_x) {
        emit(" ".repeat(cursor.cursor_x - col) + '<span class="cur"> </span>');
      }
      emit("\n");
      row++;
      col = 0;
      continue;
    }
    const escaped = escapeHtml(ch);
    if (cursor && row === cursor.cursor_y && col === cursor.cursor_x) {
      emit(`<span class="cur">${escaped}</span>`);
    } else {
      emit(escaped);
    }
    col++;
  }
  if (cursor && row === cursor.cursor_y && col <= cursor.cursor_x) {
    emit(" ".repeat(cursor.cursor_x - col) + '<span class="cur"> </span>');
  }
  if (open) html += "</span>";
  return html;
}

function setCtrl(on) {
  ctrlSticky = on;
  $("ctrl-toggle").classList.toggle("on", on);
}

function submitText(event) {
  event?.preventDefault();
  const box = $("send-text");
  const text = box.value;
  if (ctrlSticky && text.length === 1) {
    setCtrl(false);
    sendKey(`C-${text.toLowerCase()}`);
    box.value = "";
    return;
  }
  if (sendTerminal({ type: "text", text, submit: true })) {
    box.value = "";
    autosize(box);
  }
}

function autosize(box) {
  box.style.height = "auto";
  box.style.height = `${Math.min(box.scrollHeight, window.innerHeight * 0.3)}px`;
}

// ---- Pasting images ------------------------------------------------------
//
// Ctrl+V with a screenshot on the clipboard (Win+Shift+S, Print Screen) adds
// the image to the open agent session, as if pasted at the desk: AMF puts it
// on its computer's clipboard and presses Ctrl+V in the session
// (`app/remote_image.rs`). Nothing is sent; the reply box stays yours. Text
// on the clipboard wins, so copying from a page or spreadsheet still pastes
// text.

const IMAGE_TYPES = ["image/png", "image/jpeg", "image/webp", "image/gif"];
let imageUploading = false;

function clipboardImage(event) {
  const data = event.clipboardData;
  if (!data || data.getData("text/plain")) return null;
  return [...data.files].find((file) => IMAGE_TYPES.includes(file.type)) ?? null;
}

async function pasteImage(file) {
  const current = term;
  if (!current || current.gone) return;
  if (imageUploading) {
    toast("Still adding the last image…");
    return;
  }
  imageUploading = true;
  toast("Adding image…");
  try {
    const response = await fetch(`/sessions/${encodeURIComponent(current.sessionId)}/image`, {
      method: "POST",
      headers: authHeaders({ "Content-Type": file.type }),
      body: file,
    });
    if (handleUnauthorized(response)) throw new Error("This device is no longer paired.");
    if (!response.ok) throw new Error(await responseError(response));
    toast((await response.json()).message);
    $("send-text").focus();
  } catch (e) {
    toast(e.message, true);
  } finally {
    imageUploading = false;
  }
}

document.addEventListener("paste", (event) => {
  if ($("view-session").hidden) return;
  const file = clipboardImage(event);
  if (!file) return;
  event.preventDefault();
  pasteImage(file);
});

// ---- Push notifications -------------------------------------------------
//
// AMF pushes when a feature starts needing attention (`app/remote_push.rs`).
// Needs a service worker, so a secure context: HTTPS or localhost.

function pushSupported() {
  return window.isSecureContext && "serviceWorker" in navigator &&
    "PushManager" in window && "Notification" in window;
}

function base64UrlToBytes(value) {
  const base64 = (value + "=".repeat((4 - (value.length % 4)) % 4))
    .replace(/-/g, "+").replace(/_/g, "/");
  return Uint8Array.from(atob(base64), (c) => c.charCodeAt(0));
}

function bytesToBase64Url(buffer) {
  return btoa(String.fromCharCode(...new Uint8Array(buffer)))
    .replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function showPush(state, { enable = false, test = false } = {}) {
  $("push").hidden = false;
  $("push-state").textContent = state;
  $("push-enable").hidden = !enable;
  $("push-test").hidden = !test;
}

// Subscribe (or re-register an existing subscription) with AMF. Re-posting
// on every launch is idempotent server-side, and heals a subscription AMF
// has forgotten — a re-pair, or one dropped after a failed delivery.
async function registerPush({ prompt }) {
  const keyResponse = await fetch("/push/key", { headers: authHeaders() });
  if (handleUnauthorized(keyResponse)) return false;
  if (!keyResponse.ok) throw new Error(await responseError(keyResponse));
  const { public_key: publicKey } = await keyResponse.json();

  const registration = await navigator.serviceWorker.ready;
  let subscription = await registration.pushManager.getSubscription();
  // A subscription made against a different AMF key can't receive this
  // AMF's pushes — replace it.
  const boundKey = subscription?.options?.applicationServerKey;
  if (subscription && boundKey && bytesToBase64Url(boundKey) !== publicKey) {
    await subscription.unsubscribe();
    subscription = null;
  }
  if (!subscription) {
    if (!prompt) return false;
    subscription = await registration.pushManager.subscribe({
      userVisibleOnly: true,
      applicationServerKey: base64UrlToBytes(publicKey),
    });
  }

  const response = await fetch("/push/subscribe", {
    method: "POST",
    headers: authHeaders({ "Content-Type": "application/json" }),
    body: JSON.stringify(subscription.toJSON()),
  });
  if (!response.ok) throw new Error(await responseError(response));
  return true;
}

let pushChecked = false;

async function refreshPush() {
  if (pushChecked) return;
  if (!pushSupported()) {
    showPush("Notifications need HTTPS — open AMF over a tunnel (e.g. tailscale serve).");
    return;
  }
  if (Notification.permission === "denied") {
    showPush("Notifications are blocked for this site in your browser settings.");
    return;
  }
  try {
    const registered = Notification.permission === "granted" &&
      await registerPush({ prompt: false });
    pushChecked = true;
    if (registered) {
      showPush("Notifications on", { test: true });
    } else {
      showPush("Get notified when an agent needs you.", { enable: true });
    }
  } catch (e) {
    showPush(`Notifications unavailable: ${e.message}`, { enable: true });
  }
}

async function enablePush() {
  $("push-enable").disabled = true;
  try {
    // Must run inside the tap's user gesture for the browser to prompt.
    const permission = await Notification.requestPermission();
    if (permission !== "granted") {
      pushChecked = false;
      return refreshPush();
    }
    await registerPush({ prompt: true });
    pushChecked = true;
    showPush("Notifications on", { test: true });
  } catch (e) {
    showPush(`Couldn't turn on notifications: ${e.message}`, { enable: true });
  } finally {
    $("push-enable").disabled = false;
  }
}

async function sendTestPush() {
  $("push-test").disabled = true;
  try {
    const response = await fetch("/push/test", { method: "POST", headers: authHeaders() });
    showPush(
      response.ok ? "Test sent — it should arrive in a few seconds." :
        `Test failed: ${await responseError(response)}`,
      { test: true },
    );
  } catch {
    showPush(unreachableMessage(), { test: true });
  } finally {
    $("push-test").disabled = false;
  }
}

async function unsubscribePush() {
  if (!pushSupported()) return;
  try {
    const registration = await navigator.serviceWorker.getRegistration();
    const subscription = await registration?.pushManager.getSubscription();
    // AMF learns about this from the push service on its next send (410)
    // and forgets the subscription then.
    await subscription?.unsubscribe();
  } catch { /* best effort */ }
}

// ---- Wiring --------------------------------------------------------------

$("pair-form").addEventListener("submit", pair);
$("back").addEventListener("click", () => {
  const { kind, id } = currentRoute();
  if (kind === "s") {
    // The overlay opens sessions straight from its list, so Back returns there.
    const found = overlayOn() ? null : findSession(id);
    navigate(found ? `#/f/${encodeURIComponent(found.feature.feature_id)}` : "#/");
  } else if (kind === "d" || kind === "t") {
    navigate(`#/f/${encodeURIComponent(id)}`);
  } else {
    navigate("#/");
  }
});
$("new-feature").addEventListener("click", () => navigate("#/new"));
$("hide-stopped").addEventListener("click", toggleHideStopped);
$("paired-note-dismiss").addEventListener("click", () => { $("paired-note").hidden = true; });
syncHideStoppedButton();
$("feature-diff").addEventListener("click", () => {
  navigate(`#/d/${encodeURIComponent(currentRoute().id)}`);
});
$("feature-todos").addEventListener("click", () => {
  navigate(`#/t/${encodeURIComponent(currentRoute().id)}`);
});
$("new-form").addEventListener("submit", createFeature);
$("feature-start").addEventListener("click", (e) => {
  const { id } = currentRoute();
  runFeatureAction(e.target, { action: "start_feature", feature_id: id }, toast);
});
$("feature-stop").addEventListener("click", (e) => {
  const { id } = currentRoute();
  const name = findFeature(id)?.feature_name ?? "this feature";
  if (!confirm(`Stop ${name}? Its tmux session and agents will be killed.`)) return;
  runFeatureAction(e.target, { action: "stop_feature", feature_id: id }, toast);
});
$("feature-delete").addEventListener("click", (e) => {
  const { id } = currentRoute();
  const feature = findFeature(id);
  if (!feature) return;
  const typed = prompt(
    `Delete ${feature.feature_name}? This kills its sessions and removes its worktree ` +
    `(branch ${feature.branch}). Type the feature name to confirm.`);
  if (typed !== feature.feature_name) {
    if (typed !== null) toast("Name didn't match — nothing deleted.", true);
    return;
  }
  runFeatureAction(e.target, { action: "delete_feature", feature_id: id }, (message) => {
    toast(message);
    navigate("#/");
  });
});
document.querySelectorAll("[data-add]").forEach((button) => {
  button.addEventListener("click", () => {
    const { id } = currentRoute();
    runFeatureAction(button, { action: "add_session", feature_id: id, kind: button.dataset.add },
      (sessionId) => { if (sessionId) navigate(`#/s/${encodeURIComponent(sessionId)}`); });
  });
});

$("mode-brief").addEventListener("click", () => { storageSet(TERM_MODE_KEY, "brief"); applyTermMode(); });
$("brief-read").addEventListener("click", () => {
  if (!term?.brief.text) return;
  term.brief.spoken = term.brief.text;
  speak(term.brief.text, { brief: true });
});
$("brief-stop").addEventListener("click", stopSpeaking);
// The overlay app's read hotkey calls this: stop if it's reading, else read
// the brief on screen again. Works while locked, when the buttons can't be
// clicked.
// The overlay app stays connected to several computers and shows one. It sets
// `window.amfBackground` on the others, and calls these as that changes.
window.amfStopSpeaking = () => stopSpeaking();
window.amfForeground = () => { if (term) autoBrief(term); };
window.amfToggleRead = () => {
  if (speaking) {
    stopSpeaking();
  } else if (term?.brief.text && speakMode() !== "off") {
    term.brief.spoken = term.brief.text;
    speak(term.brief.text, { brief: true });
  }
};
$("brief-refresh").addEventListener("click", () => { if (term) requestBrief(term, { manual: true }); });
$("mode-simple").addEventListener("click", () => { storageSet(TERM_MODE_KEY, "simple"); applyTermMode(); });
$("mode-full").addEventListener("click", () => { storageSet(TERM_MODE_KEY, "full"); applyTermMode(); });
$("fit-toggle").addEventListener("click", () => {
  storageSet(TERM_WRAP_KEY, storageGet(TERM_WRAP_KEY) === "off" ? "on" : "off");
  applyTermMode();
});
$("ctrl-toggle").addEventListener("click", () => setCtrl(!ctrlSticky));
$("history-toggle").addEventListener("click", toggleHistory);
$("prompts-open").addEventListener("click", openPrompts);
$("sheet-close").addEventListener("click", closeSheet);
$("sheet").addEventListener("click", (e) => { if (e.target === $("sheet")) closeSheet(); });
$("font-down").addEventListener("click", () => bumpFont(-1));
$("font-up").addEventListener("click", () => bumpFont(1));
document.querySelectorAll("#keys [data-key]").forEach((button) => {
  button.addEventListener("click", () => {
    const key = button.dataset.key;
    setCtrl(false);
    sendKey(key);
  });
});
document.querySelectorAll("#keys [data-text]").forEach((button) => {
  button.addEventListener("click", () => {
    if (ctrlSticky) {
      setCtrl(false);
      sendKey(`C-${button.dataset.text}`);
    } else {
      sendTerminal({ type: "text", text: button.dataset.text, submit: false });
    }
  });
});
$("send-form").addEventListener("submit", submitText);
$("send-text").addEventListener("input", (e) => autosize(e.target));
$("send-text").addEventListener("keydown", (e) => {
  // Enter sends; Shift+Enter adds a line (for multi-line replies).
  if (e.key === "Enter" && !e.shiftKey && !e.isComposing) submitText(e);
});
// Keep the newest output in view as the keyboard opens and shrinks the page.
window.visualViewport?.addEventListener("resize", () => {
  const screen = $("screen");
  screen.scrollTop = screen.scrollHeight;
  if (term?.xterm && term.frame) fitXterm(term.xterm, term.frame.cols);
});

$("push-enable").addEventListener("click", enablePush);
$("push-test").addEventListener("click", sendTestPush);
$("unpair").addEventListener("click", async () => {
  if (!confirm("Unpair this device? You'll need a new code from the desktop.")) return;
  // Forgets the token locally only; revoking it is the desktop's job
  // (pairing dialog → v → d, d).
  await unsubscribePush();
  clearCredential();
  pushChecked = false;
  $("push").hidden = true;
  route();
});

// ---- Other computers ---------------------------------------------------------
//
// The phone can't ask Tailscale itself, so the AMF serving this page lists the
// tailnet (`GET /computers`) and the phone checks which answer. Typed addresses
// are remembered here. Opening one leaves for that computer's own site, which
// has its own pairing.

const COMPUTERS_KEY = "amf-remote-computers";
const COMPUTER_NOTES = {
  missing: "Tailscale isn't installed on this computer, so type an address.",
  stopped: "Tailscale isn't running on this computer, so type an address.",
};

function savedComputers() {
  try {
    const list = JSON.parse(localStorage.getItem(COMPUTERS_KEY));
    return Array.isArray(list) ? list : [];
  } catch { return []; }
}

// An origin from what was typed (https unless it says otherwise), or null.
function computerAddress(typed) {
  const text = typed.trim();
  if (!text || /\s/.test(text)) return null;
  try {
    const url = new URL(text.includes("://") ? text : `https://${text}`);
    return url.protocol === "https:" || url.protocol === "http:" ? url.origin : null;
  } catch { return null; }
}

function computerRow(name, address, detail) {
  const small = el("small", null, detail);
  const button = el("button", "secondary", name);
  button.append(small);
  button.addEventListener("click", () => { location.href = address; });
  const item = el("li");
  item.append(button);
  return { item, small };
}

// Any answer at all (it's another origin, so neither the status nor the body
// can be read): that something responds there, not that it's AMF.
function answers(address) {
  return fetch(`${address}/health`, { mode: "no-cors", cache: "no-store", signal: AbortSignal.timeout(5000) })
    .then(() => true, () => false);
}

async function loadComputers() {
  $("computer-note").textContent = "Looking…";
  let result = { state: "error", devices: [] };
  try {
    const response = await fetch("/computers", { headers: authHeaders() });
    if (handleUnauthorized(response)) return;
    if (response.ok) result = await response.json();
  } catch { /* unreachable: the note says so */ }
  const listed = new Set(result.devices.map((d) => d.address));
  const rows = result.devices.map((device) => {
    const row = computerRow(device.name, device.address, device.online ? "online, checking…" : "offline");
    if (device.online) {
      answers(device.address).then((yes) => { row.small.textContent = yes ? "online, responding" : "online, not responding"; });
    }
    return row.item;
  });
  const saved = savedComputers()
    .filter((address) => !listed.has(address) && address !== location.origin)
    .map((address) => computerRow(address.replace(/^https?:\/\//, ""), address, "used before").item);
  $("computer-list").replaceChildren(...rows, ...saved);
  $("computer-note").textContent = result.state === "ok"
    ? (rows.length ? "" : "This computer sees no others on your tailnet.")
    : COMPUTER_NOTES[result.state] ?? "Couldn't get the list. This AMF may be too old, or unreachable.";
}

$("computers").addEventListener("toggle", () => { if ($("computers").open) loadComputers(); });
$("computer-form").addEventListener("submit", (event) => {
  event.preventDefault();
  const address = computerAddress($("computer-address").value);
  if (!address) {
    $("computer-note").textContent = "That doesn't look like an address.";
    return;
  }
  try {
    const list = [address, ...savedComputers().filter((a) => a !== address)].slice(0, 5);
    localStorage.setItem(COMPUTERS_KEY, JSON.stringify(list));
  } catch { /* best effort */ }
  location.href = address;
});

$("app-layout").addEventListener("click", toggleLayout);
$("app-computer").addEventListener("click", chooseComputer);
// Disconnect is Unpair, offered where the compact list has no header button.
$("app-disconnect").addEventListener("click", () => $("unpair").click());

document.documentElement.addEventListener("animationend", (e) => {
  if (e.animationName === "overlay-flash") document.documentElement.classList.remove("overlay-flash");
});

window.addEventListener("hashchange", route);
document.addEventListener("visibilitychange", () => {
  if (document.hidden) {
    stopPolling();
  } else if (loadCredential()) {
    refresh();
    // A socket dropped while backgrounded reconnects on its own; nudge it
    // now instead of waiting out the backoff.
    if (term && !term.gone && term.socket?.readyState !== WebSocket.OPEN) {
      clearTimeout(term.retry);
      connectTerminal();
    }
  }
});

applyOverlayParam();
document.documentElement.classList.toggle("overlay", overlayOn());
route();

// Service workers need a secure context (HTTPS or localhost). Over plain
// LAN HTTP this is skipped and the page still works — it just isn't
// installable.
if ("serviceWorker" in navigator && window.isSecureContext) {
  navigator.serviceWorker.register("/sw.js").catch(() => {});
}
