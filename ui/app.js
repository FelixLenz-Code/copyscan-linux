// CopyScan Linux – Oberfläche
import { icon, hydrateIcons } from "./icons.js";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const dialog = window.__TAURI__.dialog;

const $ = (sel) => document.querySelector(sel);
const $$ = (sel) => Array.from(document.querySelectorAll(sel));

// ===================================================================== Zustand
const S = {
  settings: null,
  devices: null,          // null = Suche läuft
  device: null,           // aktive Geräte-ID
  caps: null,             // Fähigkeiten des aktiven Geräts
  printers: null,         // { printers, systemDefault }
  copies: 1,
  pages: [],              // PageInfo in Reihenfolge
  current: null,          // ID der angezeigten Seite
  view: "home",
  busy: false,            // Scan oder Druck läuft
  history: new Map(),     // Seiten-ID -> Stapel früherer Edits (Rückgängig)
  redo: new Map(),
  features: null,         // { ocr, ocrLang, germanMissing, orient }
  duplex: {},             // Drucker -> kann beidseitig
};

const FORMATS = [
  ["auto", "Auto"], ["a4", "A4"], ["a5", "A5"], ["letter", "Letter"], ["full", "Glas"],
];
const SCALES = [["actual", "100 %"], ["fill", "Blatt füllen"]];
const NUPS = [[1, "1 Seite"], [2, "2 Seiten"]];
const ONOFF = [[false, "Aus"], [true, "An"]];
const BUTTON_ACTIONS = [
  ["copy", "Kopieren"],
  ["card", "Ausweis kopieren"],
  ["scan", "Scannen"],
  ["scan-color", "Scannen in Farbe"],
  ["scan-gray", "Scannen in Graustufen"],
  ["scan-bw", "Scannen in Schwarzweiß"],
  ["save", "PDF speichern"],
  ["save-compact", "Kompaktes PDF speichern (für E-Mail)"],
  ["none", "Nichts tun"],
];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const MODES = { Color: "Farbe", Gray: "Graustufen", Lineart: "Schwarzweiß" };
const QUALITY = [[3, "Entwurf"], [4, "Normal"], [5, "Hoch"]];

// ===================================================================== Helfer
function plural(n, one, many) { return n === 1 ? one : many; }

let toastTimer = null;
function toast(text, ms = 3200) {
  const t = $("#toast");
  t.textContent = text;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.hidden = true), ms);
}

/** Meldung mit frei wählbaren Knöpfen; liefert den Wert des gedrückten. */
function ask(title, text, buttons = [{ label: "OK", value: "ok", primary: true }]) {
  const dlg = $("#alert");
  $("#alert-title").textContent = title;
  $("#alert-text").textContent = text;
  const box = $("#alert-buttons");
  box.innerHTML = "";
  for (const b of buttons) {
    const el = document.createElement("button");
    el.className = "btn" + (b.primary ? " btn-primary" : "");
    el.value = b.value;
    el.textContent = b.label;
    box.append(el);
  }
  dlg.returnValue = "";
  dlg.showModal();
  box.querySelector(".btn-primary")?.focus();
  return new Promise((res) => dlg.addEventListener("close", () => res(dlg.returnValue), { once: true }));
}

function fail(title, e) {
  return ask(title, String(e?.message ?? e));
}

/** Segmentierte Auswahl befüllen. */
function seg(el, items, value, onPick) {
  el.innerHTML = "";
  for (const [v, label, disabled] of items) {
    const b = document.createElement("button");
    b.type = "button";
    b.dataset.v = v;
    b.textContent = label;
    b.disabled = !!disabled;
    b.setAttribute("aria-pressed", String(String(v) === String(value)));
    b.addEventListener("click", () => {
      setSeg(el, v);
      onPick(v);
    });
    el.append(b);
  }
}
function setSeg(el, value) {
  el.querySelectorAll("button").forEach((b) => b.setAttribute("aria-pressed", String(b.dataset.v === String(value))));
}

async function saveSettings() {
  try {
    await invoke("save_settings", { settings: S.settings });
  } catch (e) {
    toast("Einstellungen konnten nicht gespeichert werden.");
  }
}

// ===================================================================== Theme
async function applyTheme() {
  let t = S.settings?.theme ?? "system";
  if (t === "system") {
    try { t = await invoke("system_theme"); } catch { t = matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light"; }
  }
  document.documentElement.dataset.theme = t;
}
window.addEventListener("focus", () => { if (S.settings?.theme === "system") applyTheme(); });
matchMedia("(prefers-color-scheme: dark)").addEventListener("change", applyTheme);

// ===================================================================== Popover
let openPop = null;
function closePop() {
  if (!openPop) return;
  openPop.hidden = true;
  openPop = null;
}
function togglePop(id, anchor) {
  const pop = document.getElementById(id);
  if (openPop === pop) return closePop();
  closePop();
  if (id === "scanner-pop") renderScannerList();
  if (id === "printer-pop") renderPrinterList();
  if (id === "print-pop") preparePrintPop();
  if (id === "pdf-pop") preparePdfPop();
  pop.hidden = false;
  const r = anchor.getBoundingClientRect();
  const w = pop.offsetWidth;
  pop.style.top = `${r.bottom + 6}px`;
  pop.style.left = `${Math.max(8, Math.min(r.right - w, window.innerWidth - w - 8))}px`;
  openPop = pop;
  pop.querySelector("button, select")?.focus();
}
document.addEventListener("pointerdown", (e) => {
  if (openPop && !openPop.contains(e.target) && !e.target.closest("[data-popover]")) closePop();
});
$$("[data-popover]").forEach((b) => b.addEventListener("click", () => togglePop(b.dataset.popover, b)));

// ===================================================================== Geräte
function activePrinter() {
  const list = S.printers?.printers ?? [];
  if (!list.length) return null;
  if (S.settings.printer && list.includes(S.settings.printer)) return S.settings.printer;
  if (S.printers.systemDefault && list.includes(S.printers.systemDefault)) return S.printers.systemDefault;
  return list[0];
}

/** Bisher bekannte Scanner: fertige Liste oder die schon gemeldeten. */
function knownDevices() {
  return S.devices ?? S.found ?? [];
}

function deviceName(id) {
  return knownDevices().find((d) => d.id === id)?.name ?? S.settings.scannerName ?? id;
}

function isNetwork(id) {
  return /^(escl|airscan|net):/.test(id) || id.includes(":net");
}

/** Scannersuche: Das Backend meldet jedes Gerät, sobald es antwortet. Der
 *  gespeicherte Standard (oder sonst der erste USB-Scanner) ist damit nach
 *  etwa einer Sekunde bereit, während Netzwerkgeräte noch gesucht werden. */
async function findDevices() {
  const saved = S.settings.scanner;
  S.devices = null;
  S.found = [];
  const keep = S.device; // bei „Neu suchen“ das aktive Gerät behalten
  renderDevices();
  const take = (id) => {
    if (S.device === id) return;
    S.device = id;
    renderDevices();
    probeDevice();
  };
  const unlisten = await listen("device-found", (e) => {
    S.found.push(e.payload);
    const id = e.payload.id;
    if (!S.device && (id === saved || id === keep || (!saved && !keep && !isNetwork(id)))) take(id);
    else renderDevices();
  });
  try {
    S.devices = await invoke("list_devices");
  } catch {
    S.devices = S.found;
  } finally {
    unlisten();
  }
  const ok = (id) => id && S.devices.some((d) => d.id === id);
  if (!ok(S.device)) {
    S.device = null;
    const pick = [saved, keep].find(ok) ?? S.devices[0]?.id ?? null;
    if (pick) take(pick);
  }
  renderDevices();
}

/** Fähigkeiten des Geräts abfragen. Die zuletzt bekannten stehen sofort da
 *  (aus dem Speicher der Oberfläche), damit das Einstellungsfeld nicht springt. */
async function probeDevice() {
  const dev = S.device;
  const key = `caps:${dev}`;
  try { S.caps = dev ? JSON.parse(localStorage.getItem(key)) : null; } catch { S.caps = null; }
  renderOptions();
  if (!dev) return;
  const caps = await invoke("probe_device", { device: dev }).catch(() => null);
  if (dev !== S.device) return; // inzwischen gewechselt
  if (caps && (caps.sources.length || caps.modes.length)) localStorage.setItem(key, JSON.stringify(caps));
  S.caps = caps ?? S.caps ?? { sources: [], resolutions: [150, 300, 600, 1200], modes: ["Color", "Gray", "Lineart"] };
  renderOptions();
}

async function findPrinters() {
  try {
    S.printers = await invoke("list_printers");
  } catch {
    S.printers = { printers: [], systemDefault: null };
  }
  renderDevices();
}

function renderDevices() {
  // Scanner-Chip
  const sc = $("#scanner-chip");
  const sdot = sc.querySelector(".dot");
  const slabel = sc.querySelector(".chip-label");
  sc.dataset.searching = String(!S.device && S.devices === null);
  if (!S.device && S.devices === null) {
    sdot.dataset.state = "searching";
    slabel.textContent = "Suche Scanner …";
    sc.title = "";
  } else if (!S.device) {
    sdot.dataset.state = "missing";
    slabel.textContent = "Kein Scanner";
    sc.title = "Kein Scanner gefunden. Ist das Gerät eingeschaltet und verbunden?";
  } else {
    sdot.dataset.state = "ok";
    slabel.textContent = deviceName(S.device);
    const saved = S.settings.scanner;
    sc.title = saved && saved !== S.device && S.devices && !S.devices.some((d) => d.id === saved)
      ? `Standard-Scanner „${S.settings.scannerName ?? saved}“ ist nicht verbunden`
      : "Scanner wählen";
  }
  // Drucker-Chip
  const pc = $("#printer-chip");
  const pdot = pc.querySelector(".dot");
  const plabel = pc.querySelector(".chip-label");
  const pr = activePrinter();
  if (S.printers === null) {
    pdot.dataset.state = "searching";
    plabel.textContent = "Suche Drucker …";
  } else if (!pr) {
    pdot.dataset.state = "missing";
    plabel.textContent = "Kein Drucker";
  } else {
    pdot.dataset.state = "ok";
    plabel.textContent = pr.replaceAll("_", " ");
    checkDuplex(pr);
  }
  if (openPop?.id === "scanner-pop") renderScannerList();
  renderHome();
}

/** Kann der Drucker beidseitig? Einmal je Drucker nachfragen. */
function checkDuplex(printer) {
  if (printer in S.duplex) return;
  S.duplex[printer] = false;
  invoke("printer_duplex", { printer })
    .then((ok) => { S.duplex[printer] = ok; renderOptions(); })
    .catch(() => {});
}

function printOptions() {
  const st = S.settings;
  const pr = activePrinter();
  return { scale: st.printScale ?? "actual", nup: st.nup ?? 1, duplex: !!(st.duplex && pr && S.duplex[pr]) };
}

function renderScannerList() {
  const box = $("#scanner-list");
  box.innerHTML = "";
  const list = knownDevices();
  if (S.devices !== null && !list.length) box.innerHTML = `<div class="pop-empty">Kein Scanner gefunden.</div>`;
  for (const d of list) {
    const b = document.createElement("button");
    b.className = "pop-item";
    b.innerHTML = `${d.id === S.device ? icon("check") : '<span class="ph"></span>'}<span><span></span><small></small></span>`;
    b.querySelector("span > span").textContent = d.name;
    b.querySelector("small").textContent = d.id.split(":")[0];
    b.addEventListener("click", () => {
      S.device = d.id;
      S.settings.scanner = d.id;
      S.settings.scannerName = d.name;
      S.settings.source = null;
      saveSettings();
      closePop();
      renderDevices();
      probeDevice();
    });
    box.append(b);
  }
  if (S.devices === null) box.insertAdjacentHTML("beforeend", `<div class="pop-empty">Suche weitere Geräte …</div>`);
}

function renderPrinterList() {
  const box = $("#printer-list");
  box.innerHTML = "";
  const list = S.printers?.printers ?? [];
  if (!list.length) box.innerHTML = `<div class="pop-empty">Kein Drucker eingerichtet.</div>`;
  const cur = activePrinter();
  for (const p of list) {
    const b = document.createElement("button");
    b.className = "pop-item";
    b.innerHTML = `${p === cur ? icon("check") : '<span class="ph"></span>'}<span></span>`;
    b.querySelector("span:last-child").textContent = p.replaceAll("_", " ");
    b.addEventListener("click", () => {
      S.settings.printer = p;
      saveSettings();
      closePop();
      renderDevices();
    });
    box.append(b);
  }
}

$("#rescan-devices").addEventListener("click", () => {
  closePop();
  findDevices();
  findPrinters();
});

// ===================================================================== Start
function renderOptions() {
  const st = S.settings;
  const caps = S.caps;
  // Vorlage (Glas / Einzug) nur zeigen, wenn es eine Wahl gibt
  const sources = caps?.sources ?? [];
  $("#opt-source-wrap").hidden = sources.length < 2;
  if (sources.length) {
    if (!sources.some((s) => s.id === st.source)) {
      st.source = (sources.find((s) => s.label !== "Film") ?? sources[0]).id;
    }
    seg($("#opt-source"), sources.map((s) => [s.id, s.label]), st.source, (v) => { st.source = v; saveSettings(); });
  } else {
    st.source = null;
  }

  seg($("#opt-format"), FORMATS, st.format, (v) => { st.format = v; saveSettings(); });

  const modes = caps?.modes ?? Object.keys(MODES);
  if (!modes.includes(st.mode)) st.mode = modes[0];
  seg($("#opt-mode"), modes.map((m) => [m, MODES[m] ?? m]), st.mode, (v) => { st.mode = v; saveSettings(); });

  const res = caps?.resolutions ?? [150, 300, 600, 1200];
  if (!res.includes(st.resolution)) st.resolution = res.includes(300) ? 300 : res[0];
  seg($("#opt-res"), res.map((r) => [r, `${r}`]), st.resolution, (v) => { st.resolution = Number(v); saveSettings(); });

  seg($("#opt-quality"), QUALITY, st.quality, (v) => { st.quality = Number(v); saveSettings(); });
  seg($("#opt-scale"), SCALES, st.printScale, (v) => { st.printScale = v; saveSettings(); });
  seg($("#opt-nup"), NUPS, st.nup, (v) => { st.nup = Number(v); saveSettings(); });
  const pr = activePrinter();
  $("#opt-duplex-wrap").hidden = !(pr && S.duplex[pr]);
  seg($("#opt-duplex"), ONOFF, !!st.duplex, (v) => { st.duplex = v; saveSettings(); });
}

function renderHome() {
  const pr = activePrinter();
  const canScan = !!S.device && !S.busy;
  $("#tile-copy").classList.toggle("disabled", !canScan || !pr);
  $("#tile-scan").classList.toggle("disabled", !canScan);
  $("#tile-card").classList.toggle("disabled", !canScan || !pr);
  // Drucker und Scanner stehen im Einstellungsfeld; hier nur, was fehlt
  $("#copy-sub").textContent = !S.device
    ? (S.devices === null ? "Scanner wird gesucht …" : "Kein Scanner verbunden")
    : !pr
      ? (S.printers === null ? "Drucker wird gesucht …" : "Kein Drucker eingerichtet")
      : "Scannt die Vorlage und druckt sie sofort";
  $("#copies").textContent = S.copies;
  $("#copies-unit").textContent = plural(S.copies, "Exemplar", "Exemplare");
  const n = S.pages.length;
  $("#resume").hidden = n === 0 || !$("#job").hidden;
  $("#resume-text").textContent = `Dokument mit ${n} ${plural(n, "Seite", "Seiten")} in Arbeit`;
}

function setCopies(n) {
  S.copies = Math.max(1, Math.min(99, n));
  renderHome();
}
$("#copies-minus").addEventListener("click", () => setCopies(S.copies - 1));
$("#copies-plus").addEventListener("click", () => setCopies(S.copies + 1));
$("#resume").addEventListener("click", () => showEditor());

// ===================================================================== Scannen
function scanArgs() {
  const st = S.settings;
  return { device: S.device, source: st.source, resolution: st.resolution, mode: st.mode, format: st.format, filter: null };
}

function isAdf() {
  return !!S.caps?.sources.find((s) => s.id === S.settings.source)?.adf;
}

/** Blatt-Animation: Scanzeile steht beim Fortschritt (0..1) oder pendelt. */
function sheetProgress(el, p) {
  el.classList.toggle("indeterminate", p == null);
  el.classList.remove("done");
  el.style.setProperty("--p", p ?? 0);
}

let unlistenProgress = null;
async function runScan(onProgress, onPage, overrides = {}) {
  S.busy = true;
  renderHome();
  // eine laufende Tastenabfrage hält das Gerät kurz belegt
  await buttonPoll?.catch(() => {});
  unlistenProgress = await listen("scan-progress", (e) => onProgress(e.payload));
  const unPage = await listen("scan-page", (e) => onPage(e.payload));
  const unWarn = await listen("scan-warning", (e) => toast(`Einzug angehalten: ${e.payload}`, 6000));
  const unSkip = await listen("scan-skipped", (e) => toast(`${e.payload} leere ${plural(e.payload, "Seite", "Seiten")} übersprungen.`, 5000));
  try {
    return await invoke("scan", { args: { ...scanArgs(), ...overrides } });
  } finally {
    unlistenProgress();
    unPage();
    unWarn();
    unSkip();
    S.busy = false;
    renderHome();
  }
}

// --------------------------------------------------------------- Schnellkopie
let copyPages = []; // IDs der Seiten des laufenden Kopierauftrags

function jobButtons(list) {
  const box = $("#job-buttons");
  box.innerHTML = "";
  for (const b of list) {
    const el = document.createElement("button");
    el.className = "btn" + (b.primary ? " btn-primary" : "");
    el.innerHTML = b.label + (b.key ? ` <kbd>${b.key}</kbd>` : "");
    el.addEventListener("click", b.run);
    box.append(el);
  }
  box.querySelector(".btn-primary")?.focus();
}

function showJob(on) {
  $("#job").hidden = !on;
  $("#actions").hidden = on;
  $("#options").classList.toggle("locked", on);
  renderHome();
}

async function finishCopy(keep) {
  if (!keep) {
    for (const id of copyPages) await invoke("delete_page", { id }).catch(() => {});
  }
  copyPages = [];
  await refreshPages();
  showJob(false);
}

async function startCopy() {
  const printer = activePrinter();
  if (!S.device || !printer || S.busy) return;
  const copies = S.copies;
  const sheet = $("#job-sheet");
  const img = sheet.querySelector("img");
  img.removeAttribute("src");
  copyPages = [];
  showJob(true);
  $("#job-title").textContent = "Scannt …";
  $("#job-detail").textContent = isAdf() ? "Zieht die Blätter aus dem Einzug." : "Bitte den Deckel geschlossen lassen.";
  sheetProgress(sheet, isAdf() ? null : 0);
  jobButtons([{ label: "Abbrechen", key: "Esc", run: () => invoke("cancel_scan") }]);

  let pages;
  try {
    pages = await runScan(
      (p) => {
        if (p.processing) {
          $("#job-title").textContent = "Bereitet auf …";
          sheetProgress(sheet, 1);
        } else if (p.sheet) {
          $("#job-detail").textContent = `Blatt ${p.sheet} wird eingezogen.`;
        } else if (p.percent != null) {
          sheetProgress(sheet, p.percent / 100);
        }
      },
      (page) => {
        copyPages.push(page.id);
        img.src = pageUrl(page, "thumb");
      },
    );
  } catch (e) {
    const cancelled = /abgebrochen/i.test(String(e));
    if (cancelled) return finishCopy(false);
    $("#job-title").textContent = "Scannen fehlgeschlagen";
    $("#job-detail").textContent = String(e);
    sheet.classList.add("done");
    jobButtons([
      { label: "Erneut versuchen", primary: true, key: "Enter", run: () => startCopy() },
      { label: "Zurück", key: "Esc", run: () => finishCopy(false) },
    ]);
    return;
  }

  sheet.classList.add("done");
  await printJob(printer, copies, pages.length, startCopy);
}

/** Druckt die Seiten des Auftrags und bietet danach die nächsten Schritte an. */
async function printJob(printer, copies, n, again) {
  $("#job-title").textContent = "Druckt …";
  $("#job-detail").textContent = `${n} ${plural(n, "Seite", "Seiten")}, ${copies} ${plural(copies, "Exemplar", "Exemplare")} auf ${printer.replaceAll("_", " ")}`;
  jobButtons([]);
  S.busy = true;
  renderHome();
  try {
    await invoke("print", { args: { printer, copies, quality: S.settings.quality, ids: copyPages, ...printOptions() } });
  } catch (e) {
    S.busy = false;
    $("#job-title").textContent = "Drucken fehlgeschlagen";
    $("#job-detail").textContent = String(e);
    jobButtons([
      { label: "Nachbearbeiten", primary: true, run: () => { const first = copyPages[0]; finishCopy(true).then(() => showEditor(first)); } },
      { label: "Verwerfen", key: "Esc", run: () => finishCopy(false) },
    ]);
    renderHome();
    return;
  }
  S.busy = false;
  renderHome();
  $("#job-title").textContent = "Kopie ist unterwegs";
  const ids = [...copyPages];
  jobButtons([
    { label: "Noch eine Kopie", primary: true, key: "Enter", run: () => finishCopy(false).then(again) },
    {
      label: "Nachbearbeiten",
      run: async () => {
        const had = S.pages.length - ids.length;
        await finishCopy(true);
        showEditor(ids[0]);
        if (had > 0) toast("Die Seiten wurden an das Dokument angehängt.");
      },
    },
    { label: "Fertig", key: "Esc", run: () => finishCopy(false) },
  ]);
}

// --------------------------------------------------------------- Ausweiskopie
/** Wartet, bis der Nutzer im Auftragsfeld einen Knopf wählt. */
function jobChoice(buttons) {
  return new Promise((res) => jobButtons(buttons.map((b) => ({ ...b, run: () => res(b.value) }))));
}

async function startCard() {
  const printer = activePrinter();
  if (!S.device || !printer || S.busy) return;
  if (S.view !== "home") showHome();
  const copies = S.copies;
  const sheet = $("#job-sheet");
  const img = sheet.querySelector("img");
  img.removeAttribute("src");
  copyPages = [];
  showJob(true);
  // immer vom Glas, Farbe, 300 dpi: Karten sind klein und bunt
  const glass = S.caps?.sources.find((s) => !s.adf && s.label !== "Film")?.id ?? S.settings.source;
  const mode = (S.caps?.modes ?? ["Color"]).includes("Color") ? "Color" : "Gray";
  const ids = [];
  for (const [side, hint] of [
    ["Vorderseite", "Karte mit der Vorderseite nach unten an die Ecke mit dem Pfeil legen."],
    ["Rückseite", "Karte umdrehen und wieder an dieselbe Ecke legen."],
  ]) {
    $("#job-title").textContent = `${side} auflegen`;
    $("#job-detail").textContent = hint;
    sheet.classList.add("done");
    const go = await jobChoice([
      { label: `${side} scannen`, value: true, primary: true, key: "Enter" },
      { label: "Abbrechen", value: false, key: "Esc" },
    ]);
    if (!go) return finishCopy(false);
    $("#job-title").textContent = `Scannt ${side} …`;
    sheetProgress(sheet, 0);
    jobButtons([{ label: "Abbrechen", key: "Esc", run: () => invoke("cancel_scan") }]);
    try {
      const pages = await runScan(
        (p) => { if (p.percent != null) sheetProgress(sheet, p.percent / 100); },
        (page) => { copyPages.push(page.id); img.src = pageUrl(page, "thumb"); },
        { source: glass, format: "card", resolution: 300, mode },
      );
      ids.push(pages[0].id);
    } catch (e) {
      if (/abgebrochen/i.test(String(e))) return finishCopy(false);
      $("#job-title").textContent = "Scannen fehlgeschlagen";
      $("#job-detail").textContent = String(e);
      sheet.classList.add("done");
      jobButtons([
        { label: "Neu beginnen", primary: true, key: "Enter", run: () => finishCopy(false).then(startCard) },
        { label: "Zurück", key: "Esc", run: () => finishCopy(false) },
      ]);
      return;
    }
  }
  $("#job-title").textContent = "Setzt zusammen …";
  $("#job-detail").textContent = "";
  jobButtons([]);
  try {
    const page = await invoke("compose_card", { front: ids[0], back: ids[1] });
    copyPages = [page.id];
    img.src = pageUrl(page, "thumb");
  } catch (e) {
    $("#job-title").textContent = "Zusammensetzen fehlgeschlagen";
    $("#job-detail").textContent = String(e);
    jobButtons([{ label: "Zurück", key: "Esc", run: () => finishCopy(false) }]);
    return;
  }
  sheet.classList.add("done");
  await printJob(printer, copies, 1, startCard);
}

$("#btn-card").addEventListener("click", startCard);
$("#btn-copy").addEventListener("click", startCopy);
$("#btn-scan").addEventListener("click", () => scanIntoEditor());

// --------------------------------------------------------------- Scan → Editor
async function scanIntoEditor(overrides = {}) {
  if (!S.device || S.busy) return;
  showEditor();
  const overlay = $("#canvas-scan");
  const sheet = overlay.querySelector(".sheet-anim");
  const text = $("#canvas-scan-text");
  overlay.hidden = false;
  text.textContent = isAdf() ? "Zieht Blätter aus dem Einzug …" : "Scannt …";
  sheetProgress(sheet, isAdf() ? null : 0);
  $("#btn-more").disabled = true;
  let got = 0;
  try {
    await runScan(
      (p) => {
        if (p.processing) {
          text.textContent = "Bereitet auf …";
          if (!got) sheetProgress(sheet, 1);
        } else if (p.sheet) {
          if (got) busyPill(`Zieht Blatt ${p.sheet} ein …`);
          else text.textContent = `Zieht Blatt ${p.sheet} ein …`;
        } else if (p.percent != null && !got) {
          text.textContent = `Scannt … ${Math.round(p.percent)} %`;
          sheetProgress(sheet, p.percent / 100);
        }
      },
      (page) => {
        got++;
        overlay.hidden = true;
        S.pages.push(page);
        renderPages();
        selectPage(page.id);
      },
      overrides,
    );
    if (got > 1) toast(`${got} Seiten eingezogen.`);
  } catch (e) {
    overlay.hidden = true;
    if (!/abgebrochen/i.test(String(e))) await fail("Scannen fehlgeschlagen", e);
    if (!S.pages.length) showHome();
  } finally {
    overlay.hidden = true;
    busyPill(null);
    $("#btn-more").disabled = false;
    renderEditorChrome();
  }
}
$("#canvas-cancel").addEventListener("click", () => invoke("cancel_scan"));
$("#btn-more").addEventListener("click", () => scanIntoEditor());

// ===================================================================== Ansicht
function showHome() {
  closePop();
  if (cropping) cancelCrop();
  S.view = "home";
  $("#editor").hidden = true;
  $("#home").hidden = false;
  renderHome();
}

function showEditor(selectId) {
  closePop();
  S.view = "editor";
  $("#home").hidden = true;
  $("#editor").hidden = false;
  renderPages();
  const id = selectId ?? S.current ?? S.pages[0]?.id;
  if (id != null && S.pages.some((p) => p.id === id)) selectPage(id);
  else showNothing();
  renderEditorChrome();
}
$("#back-home").addEventListener("click", showHome);

async function refreshPages() {
  S.pages = await invoke("list_pages");
  if (!S.pages.some((p) => p.id === S.current)) S.current = null;
  if (S.view === "editor") renderPages();
  renderHome();
}

// ===================================================================== Seitenleiste
// Bilder kommen über das eigene Protokoll cs:// (siehe lib.rs). Der Test-
// Harness kann die Basis umbiegen, um die Oberfläche im Browser zu prüfen.
const IMG_BASE = window.__CS_IMG_BASE__ ?? "cs://localhost";
function pageUrl(p, kind) {
  return `${IMG_BASE}/page/${p.id}/${kind}?v=${p.version}`;
}
function cur() {
  return S.pages.find((p) => p.id === S.current) ?? null;
}

function renderPages() {
  const ol = $("#pages");
  const existing = new Map($$("#pages li").map((li) => [Number(li.dataset.id), li]));
  ol.innerHTML = "";
  for (const p of S.pages) {
    let li = existing.get(p.id);
    if (!li) {
      li = document.createElement("li");
      li.dataset.id = p.id;
      li.innerHTML = `<img class="thumb" alt="" draggable="false"><span class="num"></span>`;
      li.addEventListener("pointerdown", (e) => startDrag(e, li));
    }
    const img = li.querySelector("img");
    const want = p.thumbVersion ? `${IMG_BASE}/page/${p.id}/thumb?v=${p.thumbVersion}` : null;
    if (want && img.getAttribute("src") !== want) img.src = want;
    li.setAttribute("aria-selected", String(p.id === S.current));
    li.title = `Seite ${S.pages.indexOf(p) + 1}`;
    ol.append(li);
  }
  renderEditorChrome();
}

function renderEditorChrome() {
  const n = S.pages.length;
  $("#doc-title").innerHTML = `<b>Dokument</b> · ${n} ${plural(n, "Seite", "Seiten")}`;
  const has = n > 0;
  $("#btn-pdf").disabled = !has || S.busy;
  $("#btn-print").disabled = !has || S.busy || !activePrinter();
  $("#btn-clear").disabled = !has || S.busy;
  $("#inspector").classList.toggle("disabled", !cur());
  $("#zoom").hidden = !cur();
}

// Umsortieren per Ziehen (Zeiger statt HTML-DnD: zuverlässig in WebKitGTK)
function startDrag(e, li) {
  if (e.button !== 0) return;
  const id = Number(li.dataset.id);
  const startY = e.clientY;
  let ghost = null;
  let target = null;
  const move = (ev) => {
    if (!ghost && Math.abs(ev.clientY - startY) < 5) return;
    if (!ghost) {
      ghost = li.querySelector("img").cloneNode();
      ghost.className = "drag-ghost";
      document.body.append(ghost);
      li.classList.add("dragging");
    }
    ghost.style.left = `${ev.clientX - 60}px`;
    ghost.style.top = `${ev.clientY - 40}px`;
    $$("#pages li").forEach((x) => x.classList.remove("drop-before", "drop-after"));
    const items = $$("#pages li");
    target = items.length;
    for (let i = 0; i < items.length; i++) {
      const r = items[i].getBoundingClientRect();
      if (ev.clientY < r.top + r.height / 2) { target = i; break; }
    }
    if (target < items.length) items[target].classList.add("drop-before");
    else items[items.length - 1]?.classList.add("drop-after");
  };
  const up = async () => {
    window.removeEventListener("pointermove", move);
    window.removeEventListener("pointerup", up);
    if (!ghost) return selectPage(id);
    ghost.remove();
    li.classList.remove("dragging");
    $$("#pages li").forEach((x) => x.classList.remove("drop-before", "drop-after"));
    const from = S.pages.findIndex((p) => p.id === id);
    let to = target;
    if (to > from) to--;
    if (to === from || to == null) return;
    const [p] = S.pages.splice(from, 1);
    S.pages.splice(to, 0, p);
    renderPages();
    await invoke("reorder_pages", { order: S.pages.map((x) => x.id) });
  };
  window.addEventListener("pointermove", move);
  window.addEventListener("pointerup", up);
}

$("#btn-clear").addEventListener("click", async () => {
  const n = S.pages.length;
  const r = await ask("Alle Seiten verwerfen?", `${n} ${plural(n, "Seite wird", "Seiten werden")} gelöscht. Das lässt sich nicht rückgängig machen.`, [
    { label: "Abbrechen", value: "no" },
    { label: "Verwerfen", value: "yes", primary: true },
  ]);
  if (r !== "yes") return;
  await invoke("clear_pages");
  S.pages = [];
  S.current = null;
  S.history.clear();
  S.redo.clear();
  showHome();
});

// ===================================================================== Arbeitsfläche
const canvas = $("#canvas");
const stage = $("#stage");
const pageImg = $("#page-img");
const V = { scale: 1, x: 0, y: 0, fit: true, w: 0, h: 0 }; // w/h: logische Pixelmaße
let loadToken = 0;

function showNothing() {
  S.current = null;
  pageImg.removeAttribute("src");
  stage.style.display = "none";
  $("#canvas-info").textContent = "";
  syncInspector();
  renderEditorChrome();
}

function layout() {
  if (!V.w || !V.h) return;
  const cw = canvas.clientWidth;
  const ch = canvas.clientHeight;
  if (V.fit) {
    // unten Platz für Zoom-Leiste und Maßangabe lassen
    const pad = 32, bottom = 64;
    V.scale = Math.min((cw - pad * 2) / V.w, (ch - pad - bottom) / V.h);
    V.x = (cw - V.w * V.scale) / 2;
    V.y = pad + (ch - pad - bottom - V.h * V.scale) / 2;
  }
  stage.style.display = "";
  stage.style.width = `${V.w * V.scale}px`;
  stage.style.height = `${V.h * V.scale}px`;
  stage.style.transform = `translate(${Math.round(V.x)}px, ${Math.round(V.y)}px)`;
  const pct = Math.round(V.scale * devicePixelRatio * 100);
  $("#zoom-val").textContent = `${pct} %`;
  canvas.classList.toggle("pixelated", V.scale * devicePixelRatio >= 2);
  if (cropping) drawCrop();
  else maybeFull();
}
new ResizeObserver(() => layout()).observe(canvas);

function zoomAt(factor, cx = canvas.clientWidth / 2, cy = canvas.clientHeight / 2) {
  if (!V.w) return;
  const ns = Math.max(0.02, Math.min(8 / devicePixelRatio, V.scale * factor));
  V.x = cx - ((cx - V.x) * ns) / V.scale;
  V.y = cy - ((cy - V.y) * ns) / V.scale;
  V.scale = ns;
  V.fit = false;
  layout();
}
function zoomFit() { V.fit = true; layout(); }
function zoomActual() {
  const cw = canvas.clientWidth, ch = canvas.clientHeight;
  zoomAt(1 / devicePixelRatio / V.scale, cw / 2, ch / 2);
}

canvas.addEventListener("wheel", (e) => {
  e.preventDefault();
  const r = canvas.getBoundingClientRect();
  zoomAt(Math.exp(-e.deltaY * (e.deltaMode ? 0.05 : 0.0015)), e.clientX - r.left, e.clientY - r.top);
}, { passive: false });

canvas.addEventListener("pointerdown", (e) => {
  if (e.button !== 0 && e.button !== 1) return;
  if (e.target.closest("#zoom, .canvas-info, .canvas-scan")) return;
  if (cropping) return cropPointer(e);
  if (!V.w) return;
  const sx = e.clientX, sy = e.clientY, ox = V.x, oy = V.y;
  canvas.setPointerCapture(e.pointerId);
  canvas.classList.add("panning");
  const move = (ev) => {
    V.x = ox + ev.clientX - sx;
    V.y = oy + ev.clientY - sy;
    V.fit = false;
    layout();
  };
  const up = () => {
    canvas.removeEventListener("pointermove", move);
    canvas.classList.remove("panning");
  };
  canvas.addEventListener("pointermove", move);
  canvas.addEventListener("pointerup", up, { once: true });
});
canvas.addEventListener("dblclick", (e) => {
  if (cropping || e.target.closest("#zoom, .canvas-scan")) return;
  V.fit ? zoomActual() : zoomFit();
});

$("#zoom-in").addEventListener("click", () => zoomAt(1.25));
$("#zoom-out").addEventListener("click", () => zoomAt(0.8));
$("#zoom-val").addEventListener("click", zoomFit);
$("#zoom-fit").addEventListener("click", zoomFit);
$("#zoom-1").addEventListener("click", zoomActual);

function loadImage(url) {
  return new Promise((res, rej) => {
    const im = new Image();
    im.onload = () => res(im);
    im.onerror = () => rej(new Error("Bild nicht ladbar"));
    im.src = url;
  });
}

/** Bild in die Arbeitsfläche setzen. `kind`: preview | full | plain. */
function setImage(url, kind) {
  pageImg.src = url;
  pageImg.dataset.kind = kind;
  if (kind !== "plain") pageImg.style.filter = "";
}

/** Zeigt die aktuelle Seite aus der schnellen Vorschau (1600 px). Das
 *  Vollbild lädt erst, wenn so weit hineingezoomt wird, dass die Vorschau
 *  nicht mehr reicht – das spart bei jedem Seitenwechsel und jeder
 *  Bearbeitung das Rendern und Dekodieren von ~9 Megapixeln. */
async function showPage({ fit = false } = {}) {
  const p = cur();
  if (!p) return showNothing();
  const token = ++loadToken;
  if (fit) V.fit = true;
  const slow = setTimeout(() => token === loadToken && busyPill("Wird aufbereitet …"), 300);
  try {
    const url = pageUrl(p, "preview");
    await loadImage(url);
    if (token !== loadToken) return;
    // Maße berechnet das Backend exakt – auch vor jedem Rendern
    V.w = p.width;
    V.h = p.height;
    setImage(url, "preview");
    layout();
    const mm = (px) => Math.round((px / p.dpi) * 25.4);
    $("#canvas-info").textContent = `${p.width} × ${p.height} px · ${p.dpi} dpi · ${mm(p.width)} × ${mm(p.height)} mm`;
  } catch {
    /* Seite inzwischen gelöscht o. Ä. */
  } finally {
    clearTimeout(slow);
    if (token === loadToken) busyPill(null);
  }
  maybeFull();
}

/** Vollbild nachladen, sobald die Vorschau beim Zoomen nicht mehr reicht. */
let fullTimer = null;
function maybeFull() {
  clearTimeout(fullTimer);
  const p = cur();
  if (!p || cropping || pageImg.dataset.kind !== "preview" || !pageImg.naturalWidth) return;
  const shown = V.w * V.scale * devicePixelRatio;
  if (shown <= pageImg.naturalWidth * 1.15) return;
  const token = loadToken;
  fullTimer = setTimeout(async () => {
    const url = pageUrl(p, "full");
    busyPill("Lädt volle Auflösung …", 400);
    try {
      await loadImage(url);
      if (token === loadToken && pageImg.dataset.kind === "preview") setImage(url, "full");
    } catch { /* bleibt bei Vorschau */ }
    busyPill(null);
  }, 120);
}

function selectPage(id) {
  if (cropping) cancelCrop();
  const changed = S.current !== id;
  S.current = id;
  $$("#pages li").forEach((li) => li.setAttribute("aria-selected", String(Number(li.dataset.id) === id)));
  $(`#pages li[data-id="${id}"]`)?.scrollIntoView({ block: "nearest" });
  syncInspector();
  renderEditorChrome();
  showPage({ fit: changed });
}

let pillTimer = null;
function busyPill(text, delay = 0) {
  clearTimeout(pillTimer);
  const el = $("#canvas-busy");
  if (!text) { el.hidden = true; return; }
  pillTimer = setTimeout(() => { el.textContent = text; el.hidden = false; }, delay);
}

// ===================================================================== Bearbeiten
function syncInspector() {
  const p = cur();
  const e = p?.edits;
  $("#sw-deskew").checked = !!e?.deskew;
  $("#sw-white").checked = !!e?.autowhite;
  setSeg($("#ed-color"), e?.color ?? "color");
  $("#sl-bright").value = Math.round((e?.brightness ?? 1) * 100);
  $("#sl-contrast").value = Math.round((e?.contrast ?? 1) * 100);
  sliderLabels();
}
function sliderLabels() {
  const fmt = (v) => { const d = Number(v) - 100; return d > 0 ? `+${d}` : `${d}`; };
  $("#v-bright").textContent = fmt($("#sl-bright").value);
  $("#v-contrast").textContent = fmt($("#sl-contrast").value);
}

function pushHistory(p) {
  if (!S.history.has(p.id)) S.history.set(p.id, []);
  S.history.get(p.id).push(structuredClone(p.edits));
  S.redo.set(p.id, []);
}

const commitTimers = new Map();
let previewBusy = false;
let previewAgain = false;

/** Bearbeitung übernehmen: sofort Vorschau, nach kurzer Ruhe das Vollbild.
 *  Aufrufe laufen streng nacheinander, damit beim schnellen Ziehen eines
 *  Reglers kein älterer Wert einen neueren überholt. */
let editChain = Promise.resolve();
function edit(change, opts) {
  const id = S.current;
  editChain = editChain.then(() => applyEdit(id, change, opts)).catch((e) => toast(String(e)));
  return editChain;
}

async function applyEdit(id, change, { history = true, refit = false } = {}) {
  const p = S.pages.find((x) => x.id === id);
  if (!p) return;
  if (history) pushHistory(p);
  const edits = { ...p.edits, ...change };
  const info = await invoke("update_page", { id: p.id, edits });
  Object.assign(p, info);
  if (id === S.current) {
    syncInspector();
    if (refit) V.fit = true;
    refreshPreview();
  }
  // Miniatur nach kurzer Ruhe neu erzeugen (billig: aus der Vorschau)
  clearTimeout(commitTimers.get(id));
  commitTimers.set(id, setTimeout(() => commit(id), 400));
}

/** Vorschau nachladen – höchstens eine Anfrage gleichzeitig. */
async function refreshPreview() {
  if (previewBusy) { previewAgain = true; return; }
  previewBusy = true;
  await showPage({});
  previewBusy = false;
  if (previewAgain) { previewAgain = false; refreshPreview(); }
}

async function commit(id) {
  try {
    const info = await invoke("commit_page", { id });
    const p = S.pages.find((x) => x.id === id);
    // Nur übernehmen, wenn inzwischen nichts Neueres eingestellt wurde
    if (p && info.version === p.version) {
      Object.assign(p, info);
      renderPages();
    }
  } catch (e) {
    toast(`Aufbereiten fehlgeschlagen: ${e}`);
  }
}

$("#rot-l").addEventListener("click", () => rotate(-90));
$("#rot-r").addEventListener("click", () => rotate(90));
function rotate(d) {
  const p = cur();
  if (!p) return;
  edit({ rotation: (p.edits.rotation + d + 360) % 360, crop: null }, { refit: true });
}
$("#sw-deskew").addEventListener("change", (e) => edit({ deskew: e.target.checked }, { refit: true }));
$("#sw-white").addEventListener("change", (e) => edit({ autowhite: e.target.checked }));
$("#ed-color").addEventListener("click", (e) => {
  const v = e.target.closest("button")?.dataset.v;
  if (v && cur() && cur().edits.color !== v) edit({ color: v });
});

/** Regler wirken beim Ziehen sofort: Die Arbeitsfläche zeigt die Vorschau
 *  ohne Helligkeit/Kontrast, ein SVG-Filter rechnet beides live dazu – mit
 *  derselben Formel wie das Backend (Pillow). Beim Loslassen kommt das exakte
 *  Bild. Bei Schwarzweiß geht das nicht (Schwelle nach dem Regler), dort
 *  rechnet das Backend direkt. */
function setLiveFilter(b, c, mean) {
  const m = Math.min(255, mean * b) / 255;
  for (const ch of "rgb") {
    $(`#lb-${ch}`).setAttribute("slope", b);
    $(`#lc-${ch}`).setAttribute("slope", c);
    $(`#lc-${ch}`).setAttribute("intercept", m * (1 - c));
  }
  pageImg.style.filter = "url(#live-adjust)";
}

let plainToken = 0;
async function liveAdjust() {
  const p = cur();
  if (!p) return;
  const b = Number($("#sl-bright").value) / 100;
  const c = Number($("#sl-contrast").value) / 100;
  if (p.edits.color === "bw" || p.mean == null) {
    // ohne Live-Filter: gedrosselt ans Backend
    clearTimeout(liveAdjust.t);
    liveAdjust.t = setTimeout(() => edit({ brightness: b, contrast: c }, { history: false }), 60);
    return;
  }
  if (pageImg.dataset.kind !== "plain") {
    const token = ++plainToken;
    const url = `${IMG_BASE}/page/${p.id}/plain?v=${encodeURIComponent(p.plainKey)}`;
    try { await loadImage(url); } catch { return; }
    if (token !== plainToken || cur() !== p) return;
    ++loadToken; // laufende Vorschau-/Vollbild-Ladevorgänge verwerfen
    setImage(url, "plain");
  }
  setLiveFilter(Number($("#sl-bright").value) / 100, Number($("#sl-contrast").value) / 100, p.mean);
}

for (const [id, key] of [["#sl-bright", "brightness"], ["#sl-contrast", "contrast"]]) {
  const sl = $(id);
  let started = false;
  sl.addEventListener("input", () => {
    sliderLabels();
    if (!started && cur()) { pushHistory(cur()); started = true; }
    liveAdjust();
  });
  // Loslassen (oder Pfeiltaste): Wert festschreiben, exaktes Bild laden
  sl.addEventListener("change", () => {
    started = false;
    edit({ [key]: Number(sl.value) / 100 }, { history: false });
  });
  // Doppelklick: zurück auf neutral
  sl.addEventListener("dblclick", () => {
    sl.value = 100;
    sliderLabels();
    edit({ [key]: 1 });
  });
}

$("#ed-reset").addEventListener("click", () => {
  const p = cur();
  if (p) edit({ ...p.defaults }, { refit: true });
});

$("#ed-delete").addEventListener("click", deleteCurrent);
async function deleteCurrent() {
  const p = cur();
  if (!p) return;
  const idx = S.pages.indexOf(p);
  await invoke("delete_page", { id: p.id });
  S.pages.splice(idx, 1);
  S.history.delete(p.id);
  renderPages();
  const next = S.pages[Math.min(idx, S.pages.length - 1)];
  if (next) selectPage(next.id);
  else showHome();
  toast("Seite gelöscht.");
}

function undo(redo = false) {
  const p = cur();
  if (!p) return;
  const from = redo ? S.redo : S.history;
  const to = redo ? S.history : S.redo;
  const stack = from.get(p.id);
  if (!stack?.length) return;
  if (!to.has(p.id)) to.set(p.id, []);
  to.get(p.id).push(structuredClone(p.edits));
  const prev = stack.pop();
  const geo = prev.rotation !== p.edits.rotation || prev.deskew !== p.edits.deskew || JSON.stringify(prev.crop) !== JSON.stringify(p.edits.crop);
  edit(prev, { history: false, refit: geo });
}

// ===================================================================== Zuschnitt
let cropping = false;
let cropRect = null; // [l, t, r, b] als Anteile

async function startCrop() {
  const p = cur();
  if (!p || cropping) return;
  cropping = true;
  canvas.classList.add("cropping");
  $("#insp-edit").hidden = true;
  $("#insp-crop").hidden = false;
  cropRect = p.edits.crop ? [...p.edits.crop] : [0, 0, 1, 1];
  const token = ++loadToken;
  try {
    const im = await loadImage(pageUrl(p, "uncropped"));
    if (token !== loadToken || !cropping) return;
    setImage(im.src, "uncropped");
    V.w = p.uncroppedWidth;
    V.h = p.uncroppedHeight;
    V.fit = true;
    $("#crop").hidden = false;
    layout();
  } catch (e) {
    cancelCrop();
    fail("Zuschneiden nicht möglich", e);
  }
}

function drawCrop() {
  const [l, t, r, b] = cropRect;
  const box = $("#crop-box");
  box.style.left = `${l * 100}%`;
  box.style.top = `${t * 100}%`;
  box.style.width = `${(r - l) * 100}%`;
  box.style.height = `${(b - t) * 100}%`;
}

function cropPointer(e) {
  const sr = stage.getBoundingClientRect();
  const fx = (x) => Math.max(0, Math.min(1, (x - sr.left) / sr.width));
  const fy = (y) => Math.max(0, Math.min(1, (y - sr.top) / sr.height));
  const handle = e.target.dataset?.h;
  const onBox = e.target === $("#crop-box");
  const start = [...cropRect];
  const x0 = fx(e.clientX), y0 = fy(e.clientY);
  canvas.setPointerCapture(e.pointerId);
  const MIN = 0.02;
  const move = (ev) => {
    const x = fx(ev.clientX), y = fy(ev.clientY);
    let [l, t, r, b] = start;
    if (handle) {
      if (handle.includes("w")) l = Math.min(x, r - MIN);
      if (handle.includes("e")) r = Math.max(x, l + MIN);
      if (handle.includes("n")) t = Math.min(y, b - MIN);
      if (handle.includes("s")) b = Math.max(y, t + MIN);
    } else if (onBox) {
      const dx = Math.max(-l, Math.min(1 - r, x - x0));
      const dy = Math.max(-t, Math.min(1 - b, y - y0));
      l += dx; r += dx; t += dy; b += dy;
    } else {
      l = Math.min(x0, x); r = Math.max(x0, x);
      t = Math.min(y0, y); b = Math.max(y0, y);
    }
    cropRect = [l, t, r, b];
    drawCrop();
  };
  const up = () => canvas.removeEventListener("pointermove", move);
  canvas.addEventListener("pointermove", move);
  canvas.addEventListener("pointerup", up, { once: true });
}

function endCrop() {
  cropping = false;
  canvas.classList.remove("cropping");
  $("#crop").hidden = true;
  $("#insp-edit").hidden = false;
  $("#insp-crop").hidden = true;
}
function cancelCrop() {
  endCrop();
  showPage({ fit: true });
}
function applyCrop() {
  const [l, t, r, b] = cropRect;
  endCrop();
  const full = l < 0.005 && t < 0.005 && r > 0.995 && b > 0.995;
  const tooSmall = r - l < 0.02 || b - t < 0.02;
  if (tooSmall) {
    toast("Der Bereich ist zu klein.");
    return showPage({ fit: true });
  }
  edit({ crop: full ? null : [l, t, r, b] }, { refit: true });
}
$("#crop-start").addEventListener("click", startCrop);
$("#crop-apply").addEventListener("click", applyCrop);
$("#crop-cancel").addEventListener("click", cancelCrop);
$("#crop-all").addEventListener("click", () => { cropRect = [0, 0, 1, 1]; drawCrop(); });
$("#crop-detect").addEventListener("click", async () => {
  const p = cur();
  if (!p || !cropping) return;
  const r = await invoke("detect_crop", { id: p.id }).catch(() => null);
  if (!cropping) return;
  if (r) { cropRect = r; drawCrop(); }
  else toast("Keine Blattkante gefunden. Bitte den Rahmen von Hand ziehen.");
});

// ===================================================================== Ausgabe
function today() {
  const d = new Date();
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

function preparePdfPop() {
  const f = S.features;
  $("#pdf-ocr-wrap").hidden = !f?.ocr;
  $("#pdf-ocr").checked = S.settings.ocr !== false;
  $("#pdf-ocr-hint").textContent = f?.germanMissing
    ? "Offline. Für deutsche Umlaute das Paket tesseract-ocr-deu installieren."
    : "Offline; Text lässt sich suchen und kopieren";
  pdfSizeLabels();
}
function pdfSizeLabels() {
  const compact = !!S.settings.pdfCompact;
  setSeg($("#pdf-size"), compact ? "compact" : "full");
  $("#pdf-size-hint").textContent = compact
    ? "JPEG mit 200 dpi – klein genug für E-Mails."
    : "Verlustfrei in Scan-Auflösung.";
}
$("#pdf-ocr").addEventListener("change", (e) => { S.settings.ocr = e.target.checked; saveSettings(); });
$("#pdf-size").addEventListener("click", (e) => {
  const v = e.target.closest("button")?.dataset.v;
  if (!v) return;
  S.settings.pdfCompact = v === "compact";
  saveSettings();
  pdfSizeLabels();
});
$("#pdf-go").addEventListener("click", () => { closePop(); savePdf(); });

async function savePdf({ compact = S.settings.pdfCompact } = {}) {
  if (!S.pages.length || S.busy) return;
  const dir = S.settings.lastDir;
  const name = `Scan ${today()}.pdf`;
  const path = await dialog.save({
    title: "Als PDF speichern",
    defaultPath: dir ? `${dir}/${name}` : name,
    filters: [{ name: "PDF", extensions: ["pdf"] }],
  });
  if (!path) return;
  S.busy = true;
  renderEditorChrome();
  const ocr = !!S.features?.ocr && S.settings.ocr !== false;
  busyPill(ocr ? "Texterkennung …" : "Speichert PDF …", 200);
  const unProg = await listen("pdf-progress", (e) => {
    const [done, total] = e.payload;
    busyPill(done < total ? `Texterkennung: Seite ${done + 1} von ${total} …` : "Speichert PDF …");
  });
  try {
    const saved = await invoke("save_pdf", { args: { path, ids: null, ocr, compact: !!compact } });
    S.settings.lastDir = saved.substring(0, saved.lastIndexOf("/"));
    toast(`Gespeichert: ${saved.split("/").pop()}`);
  } catch (e) {
    fail("Speichern fehlgeschlagen", e);
  } finally {
    unProg();
    S.busy = false;
    busyPill(null);
    renderEditorChrome();
  }
}


let prCopies = 1;
let prRange = "all";
function preparePrintPop() {
  const sel = $("#pr-printer");
  sel.innerHTML = "";
  for (const p of S.printers?.printers ?? []) {
    const o = document.createElement("option");
    o.value = p;
    o.textContent = p.replaceAll("_", " ");
    sel.append(o);
  }
  sel.value = activePrinter() ?? "";
  $("#pr-copies").textContent = prCopies;
  seg($("#pr-quality"), QUALITY, S.settings.quality, (v) => { S.settings.quality = Number(v); saveSettings(); });
  setSeg($("#pr-range"), prRange);
  const st = S.settings;
  seg($("#pr-scale"), SCALES, st.printScale, (v) => { st.printScale = v; saveSettings(); renderOptions(); });
  seg($("#pr-nup"), NUPS, st.nup, (v) => { st.nup = Number(v); saveSettings(); renderOptions(); });
  const duplexOk = () => !!S.duplex[sel.value];
  $("#pr-duplex-wrap").hidden = !duplexOk();
  seg($("#pr-duplex"), ONOFF, !!st.duplex, (v) => { st.duplex = v; saveSettings(); renderOptions(); });
  sel.onchange = () => { checkDuplex(sel.value); $("#pr-duplex-wrap").hidden = !duplexOk(); };
  $("#pr-range").querySelector('[data-v="one"]').disabled = S.pages.length < 2;
}
$("#pr-minus").addEventListener("click", () => { prCopies = Math.max(1, prCopies - 1); $("#pr-copies").textContent = prCopies; });
$("#pr-plus").addEventListener("click", () => { prCopies = Math.min(99, prCopies + 1); $("#pr-copies").textContent = prCopies; });
$("#pr-range").addEventListener("click", (e) => {
  const v = e.target.closest("button")?.dataset.v;
  if (v) { prRange = v; setSeg($("#pr-range"), v); }
});
$("#pr-go").addEventListener("click", async () => {
  const printer = $("#pr-printer").value;
  if (!printer) return;
  closePop();
  S.busy = true;
  renderEditorChrome();
  busyPill("Sendet an den Drucker …", 200);
  try {
    const ids = prRange === "one" && S.current != null ? [S.current] : null;
    const duplex = !!(S.settings.duplex && S.duplex[printer]);
    await invoke("print", { args: { printer, copies: prCopies, quality: S.settings.quality, ids, ...printOptions(), duplex } });
    toast(`An ${printer.replaceAll("_", " ")} gesendet.`);
  } catch (e) {
    fail("Drucken fehlgeschlagen", e);
  } finally {
    S.busy = false;
    busyPill(null);
    renderEditorChrome();
  }
});

// ===================================================================== Einstellungen
function openSettings() {
  closePop();
  const st = S.settings;
  const sel = $("#set-scanner");
  sel.innerHTML = "";
  const devs = S.devices ?? [];
  for (const d of devs) sel.add(new Option(d.name, d.id));
  if (st.scanner && !devs.some((d) => d.id === st.scanner)) {
    sel.add(new Option(`${st.scannerName ?? st.scanner} (nicht verbunden)`, st.scanner));
  }
  if (!sel.options.length) sel.add(new Option("Kein Scanner gefunden", ""));
  sel.value = st.scanner ?? S.device ?? "";

  const ps = $("#set-printer");
  ps.innerHTML = "";
  const list = S.printers?.printers ?? [];
  for (const p of list) ps.add(new Option(p.replaceAll("_", " "), p));
  if (st.printer && !list.includes(st.printer)) ps.add(new Option(`${st.printer} (nicht verbunden)`, st.printer));
  if (!ps.options.length) ps.add(new Option("Kein Drucker eingerichtet", ""));
  ps.value = st.printer ?? activePrinter() ?? "";

  seg($("#set-theme"), [["system", "System"], ["light", "Hell"], ["dark", "Dunkel"]], st.theme, (v) => {
    st.theme = v;
    applyTheme();
    saveSettings();
  });
  $("#set-update-check").checked = st.updateCheck !== false;
  $("#set-orient-wrap").hidden = !S.features?.orient;
  $("#set-orient").checked = st.autoOrient !== false;
  $("#set-blank").checked = st.skipBlank !== false;
  keysHint();
  invoke("app_version").then((v) => ($("#set-version").textContent = `Installiert: Version ${v}`)).catch(() => {});
  $("#settings").showModal();
  $("#settings .btn-primary").focus();
}
$("#set-scanner").addEventListener("change", (e) => {
  const id = e.target.value;
  if (!id) return;
  S.settings.scanner = id;
  const d = S.devices?.find((x) => x.id === id);
  if (d) {
    S.settings.scannerName = d.name;
    S.device = id;
    S.settings.source = null;
    probeDevice();
  }
  saveSettings();
  renderDevices();
});
$("#set-printer").addEventListener("change", (e) => {
  if (!e.target.value) return;
  S.settings.printer = e.target.value;
  saveSettings();
  renderDevices();
});
$$(".open-settings").forEach((b) => b.addEventListener("click", openSettings));
$("#set-orient").addEventListener("change", (e) => { S.settings.autoOrient = e.target.checked; saveSettings(); });
$("#set-blank").addEventListener("change", (e) => { S.settings.skipBlank = e.target.checked; saveSettings(); });

// ===================================================================== Scannertasten
/** Kennung "b1-t3" (button-1, target 3) → Anzeige. */
function keyInfo(key) {
  const m = /^b(\d)(?:-t(\d+))?$/.exec(key) ?? [];
  const [, b, t] = m;
  return {
    title: `Taste ${t ?? b ?? key}`,
    detail: m.length ? `button-${b}${t ? ` · target ${t}` : ""}` : key,
  };
}

function deviceButtons(dev) {
  S.settings.scannerButtons ??= {};
  return (S.settings.scannerButtons[dev] ??= {});
}

let buttonPoll = null;
const keysUi = { open: false, device: null, seen: new Set() };

async function pollOnce(device) {
  buttonPoll = invoke("poll_buttons", { device });
  try { return await buttonPoll; } catch { return null; } finally { buttonPoll = null; }
}

/** Fragt die Tasten regelmäßig ab (nur USB-Scanner, die Tasten melden).
 *  Ein Druck zählt nur, wenn sich die Werte ändern – das erledigt das
 *  Backend. Während „Tasten einrichten“ offen ist, wird nur angezeigt. */
async function buttonLoop() {
  for (;;) {
    // im Normalbetrieb ruhiger; „Tasten einrichten“ unterbricht die Pause
    for (let t = 0; t < (keysUi.open ? 100 : 1200); t += 100) {
      await sleep(100);
      if (keysUi.open && t < 1100) break;
    }
    if (keysUi.open) { await keysTick(); continue; }
    const dev = S.device;
    if (!dev || !S.caps?.buttons || isNetwork(dev) || S.busy || document.querySelector("dialog[open]")) continue;
    const r = await pollOnce(dev);
    if (r?.pressed && dev === S.device && !S.busy && !keysUi.open) onScannerButton(dev, r.pressed);
  }
}

const unassignedToast = new Map();
function onScannerButton(dev, key, { startup = false } = {}) {
  const action = S.settings.scannerButtons?.[dev]?.[key];
  if (!action) {
    if (startup) return openKeys();
    // Ohne Nummer (button-1, target 0) kann es eine Statusmeldung des
    // Treibers sein – dafür keinen Hinweis zeigen.
    if (!/-t\d+$/.test(key)) return;
    // höchstens alle 10 s derselbe Hinweis
    if (Date.now() - (unassignedToast.get(key) ?? 0) > 10000) {
      unassignedToast.set(key, Date.now());
      toast(`${keyInfo(key).title} ist noch nicht belegt – Einstellungen › Tasten am Scanner.`, 5000);
    }
    return;
  }
  if (action !== "none") runButtonAction(action);
}

/** Vom Tasten-Wächter gestartet: den Scanner mit der gedrückten Taste
 *  wählen und die Aktion ausführen, sobald Gerät und Drucker bereit sind. */
async function handleStartupButton() {
  const start = await invoke("startup_button").catch(() => null);
  if (!start) return;
  const dev = start.device ?? S.settings.scanner;
  for (let i = 0; i < 150 && !(knownDevices().some((d) => d.id === dev) && S.printers); i++) await sleep(100);
  if (!dev || !knownDevices().some((d) => d.id === dev)) return toast("Der Scanner mit der gedrückten Taste wurde nicht gefunden.");
  if (S.device !== dev) {
    S.device = dev;
    renderDevices();
    await probeDevice();
  }
  for (let i = 0; i < 50 && !S.caps; i++) await sleep(100);
  onScannerButton(dev, start.key, { startup: true });
}

// --------------------------------------------------------------- Einrichten
function keysHint() {
  const dev = S.settings.scanner ?? S.device;
  const n = dev ? Object.keys(S.settings.scannerButtons?.[dev] ?? {}).length : 0;
  $("#set-keys-hint").textContent = n
    ? `${n} ${plural(n, "Taste", "Tasten")} belegt${S.settings.buttonDaemon ? " · öffnet die App" : ""}`
    : "Tasten drücken, sehen, welche es ist, und eine Funktion zuordnen.";
}

function openKeys() {
  const sel = $("#keys-device");
  sel.innerHTML = "";
  const ids = new Set();
  for (const d of knownDevices()) if (!isNetwork(d.id)) { sel.add(new Option(d.name, d.id)); ids.add(d.id); }
  for (const id of Object.keys(S.settings.scannerButtons ?? {})) {
    if (!ids.has(id)) { sel.add(new Option(`${id === S.settings.scanner ? S.settings.scannerName ?? id : id} (nicht verbunden)`, id)); ids.add(id); }
  }
  if (!sel.options.length) sel.add(new Option("Kein USB-Scanner gefunden", ""));
  sel.value = ids.has(S.device) ? S.device : sel.options[0].value;
  keysSelect(sel.value);
  $("#keys-daemon").checked = !!S.settings.buttonDaemon;
  keysUi.open = true;
  const dlg = $("#keys-dlg");
  if ($("#settings").open) $("#settings").close();
  dlg.showModal();
  dlg.querySelector(".btn-primary").focus();
}
$("#keys-dlg").addEventListener("close", () => { keysUi.open = false; keysHint(); });
$("#set-keys").addEventListener("click", openKeys);
$("#keys-device").addEventListener("change", (e) => keysSelect(e.target.value));

function keysSelect(dev) {
  keysUi.device = dev || null;
  keysUi.seen = new Set();
  keysLive("wait", "Drücke eine Taste am Scanner", "Verbinde …");
  renderKeys();
}

function keysLive(state, title, values) {
  $("#keys-live").dataset.state = state;
  if (title != null) $("#keys-live-title").textContent = title;
  if (values != null) $("#keys-live-values").textContent = values;
}

let keysHitTimer = null;
async function keysTick() {
  const dev = keysUi.device;
  if (!dev || S.busy) return;
  const r = await pollOnce(dev);
  if (!keysUi.open || dev !== keysUi.device) return;
  if (!r?.values) {
    keysLive("off", "Keine Tastenwerte", "Der Scanner antwortet nicht oder meldet keine Tasten.");
    return;
  }
  const v = r.values;
  const text = `button-1 = ${v.button1} · button-2 = ${v.button2} · target = ${v.target}`;
  if (r.pressed) {
    keysUi.seen.add(r.pressed);
    keysLive("hit", `Erkannt: ${keyInfo(r.pressed).title}`, text);
    renderKeys(r.pressed);
    clearTimeout(keysHitTimer);
    keysHitTimer = setTimeout(() => $("#keys-live").dataset.state === "hit" && keysLive("ok"), 900);
  } else if ($("#keys-live").dataset.state !== "hit") {
    keysLive("ok", $("#keys-live").dataset.state === "ok" ? null : "Drücke eine Taste am Scanner", text);
  } else {
    $("#keys-live-values").textContent = text;
  }
}

function renderKeys(hit) {
  const box = $("#keys-list");
  box.innerHTML = "";
  const dev = keysUi.device;
  if (!dev) return;
  const map = S.settings.scannerButtons?.[dev] ?? {};
  // Liefert der Scanner Tastennummern, sind Meldungen ohne Nummer keine
  // Tasten (Statusmeldungen des Treibers) – solche Einträge entfernen.
  const numbered = (k) => /-t\d+$/.test(k);
  if ([...Object.keys(map), ...keysUi.seen].some(numbered)) {
    let dropped = false;
    for (const k of Object.keys(map)) if (!numbered(k)) { delete map[k]; dropped = true; }
    for (const k of [...keysUi.seen]) if (!numbered(k)) keysUi.seen.delete(k);
    if (dropped) saveSettings();
  }
  const keys = [...new Set([...Object.keys(map), ...keysUi.seen])].sort((a, b) => a.localeCompare(b, "de", { numeric: true }));
  for (const key of keys) {
    const info = keyInfo(key);
    const row = document.createElement("div");
    row.className = "key-row" + (key === hit ? " hit" : "");
    row.innerHTML = `<span class="key-name"><b></b><small></small></span>`;
    row.querySelector("b").textContent = info.title;
    row.querySelector("small").textContent = info.detail;
    const sel = document.createElement("select");
    sel.add(new Option("– nicht belegt –", ""));
    for (const [v, l] of BUTTON_ACTIONS) sel.add(new Option(l, v));
    sel.value = map[key] ?? "";
    sel.addEventListener("change", () => {
      const m = deviceButtons(dev);
      if (sel.value) m[key] = sel.value; else delete m[key];
      saveSettings();
    });
    const del = document.createElement("button");
    del.type = "button";
    del.className = "icon-btn";
    del.title = "Taste entfernen";
    del.innerHTML = icon("trash");
    del.addEventListener("click", () => {
      delete deviceButtons(dev)[key];
      keysUi.seen.delete(key);
      saveSettings();
      renderKeys();
    });
    row.append(sel, del);
    box.append(row);
    if (key === hit) setTimeout(() => row.classList.remove("hit"), 900);
  }
}

$("#keys-daemon").addEventListener("change", async (e) => {
  const on = e.target.checked;
  // Der Wächter fragt den Standard-Scanner ab
  if (on && !S.settings.scanner && keysUi.device) {
    S.settings.scanner = keysUi.device;
    S.settings.scannerName = knownDevices().find((d) => d.id === keysUi.device)?.name ?? null;
    await saveSettings();
  }
  try {
    await invoke("set_button_daemon", { enabled: on });
    S.settings.buttonDaemon = on;
    toast(on ? "Die Tasten öffnen CopyScan jetzt auch, wenn die App geschlossen ist." : "Hintergrunddienst für die Tasten beendet.");
  } catch (err) {
    e.target.checked = !on;
    fail("Einstellung nicht möglich", err);
  }
});

function runButtonAction(action) {
  // Wartet das Auftragsfeld auf „weiter“ (z. B. Rückseite scannen), gilt
  // jede Taste als Bestätigung.
  if (S.view === "home" && !$("#job").hidden) {
    $("#job-buttons .btn-primary")?.click();
    return;
  }
  switch (action) {
    case "copy": if (S.view !== "home") showHome(); return startCopy();
    case "card": return startCard();
    case "scan": return scanIntoEditor();
    case "scan-color": return scanIntoEditor({ mode: "Color", filter: "color" });
    case "scan-gray": return scanIntoEditor({ mode: "Gray", filter: "gray" });
    case "scan-bw": return scanIntoEditor({ mode: "Gray", filter: "bw" });
    case "save":
    case "save-compact":
      if (!S.pages.length) return toast("Noch keine Seiten zum Speichern.");
      if (S.view !== "editor") showEditor();
      return savePdf(action === "save-compact" ? { compact: true } : {});
  }
}

$("#set-update-check").addEventListener("change", (e) => {
  S.settings.updateCheck = e.target.checked;
  saveSettings();
});
$("#set-check-now").addEventListener("click", () => {
  $("#settings").close();
  checkUpdate({ quiet: false });
});

// ===================================================================== Updates
let pendingUpdate = null;

function showUpdate(info) {
  pendingUpdate = info;
  const b = $("#update-btn");
  b.hidden = !info;
  if (info) {
    $("#update-label").textContent = `Version ${info.version}`;
    b.title = `CopyScan ${info.version} ist verfügbar (installiert: ${info.current})`;
  }
}

/** Still prüfen (beim Start) oder ausdrücklich (Einstellungen). */
async function checkUpdate({ quiet = true } = {}) {
  try {
    const info = await invoke("check_update");
    showUpdate(info);
    if (!quiet) {
      if (info) offerUpdate();
      else toast("CopyScan ist auf dem neuesten Stand.");
    }
  } catch (e) {
    if (!quiet) fail("Update-Prüfung fehlgeschlagen", e);
  }
}

async function offerUpdate() {
  const u = pendingUpdate;
  if (!u) return;
  const notes = (u.notes || "").replace(/\*\*/g, "").trim();
  const text = (notes ? notes + "\n\n" : "") + (u.canInstall
    ? "Die App lädt das Update, prüft die Signatur und startet neu. Gescannte Seiten, die noch nicht gespeichert sind, gehen dabei verloren."
    : "Diese Installation (z. B. .deb) wird nicht automatisch ersetzt. Die neue Version gibt es auf GitHub.");
  const r = await ask(`CopyScan ${u.version} ist verfügbar`, text, u.canInstall
    ? [{ label: "Später", value: "no" }, { label: "Jetzt aktualisieren", value: "yes", primary: true }]
    : [{ label: "Später", value: "no" }, { label: "Zur Download-Seite", value: "web", primary: true }]);
  if (r === "web") return invoke("open_releases").catch((e) => fail("Link nicht zu öffnen", e));
  if (r !== "yes") return;
  if (S.pages.length) {
    const ok = await ask("Ungespeicherte Seiten", `${S.pages.length} ${plural(S.pages.length, "Seite ist", "Seiten sind")} noch nicht gespeichert und ${plural(S.pages.length, "geht", "gehen")} beim Neustart verloren.`, [
      { label: "Abbrechen", value: "no" },
      { label: "Trotzdem aktualisieren", value: "yes", primary: true },
    ]);
    if (ok !== "yes") return;
  }
  const b = $("#update-btn");
  b.disabled = true;
  const un = await listen("update-progress", (e) => {
    const { received, total } = e.payload;
    $("#update-label").textContent = total ? `Lädt … ${Math.round((received / total) * 100)} %` : "Lädt …";
  });
  try {
    await invoke("install_update"); // startet bei Erfolg neu
  } catch (e) {
    fail("Update fehlgeschlagen", e);
    showUpdate(u);
  } finally {
    un();
    b.disabled = false;
  }
}
$("#update-btn").addEventListener("click", offerUpdate);

// ===================================================================== Tastatur
document.addEventListener("keydown", (e) => {
  if (document.querySelector("dialog[open]")) return;
  const ctrl = e.ctrlKey || e.metaKey;
  const inField = e.target.matches?.("input[type=range], select");
  const k = e.key;

  if (k === "Escape") {
    if (openPop) return closePop();
    if (S.view === "editor") {
      if (cropping) return cancelCrop();
      if (S.busy) return invoke("cancel_scan");
      return showHome();
    }
    if (!$("#job").hidden) {
      if (S.busy) return invoke("cancel_scan");
      return $("#job-buttons .btn:last-child")?.click();
    }
    return;
  }
  if (ctrl && k === ",") { e.preventDefault(); return openSettings(); }

  if (S.view === "home") {
    if (!$("#job").hidden) {
      if (k === "Enter" && !S.busy) { e.preventDefault(); $("#job-buttons .btn-primary")?.click(); }
      return;
    }
    if (k === "Enter" && !e.target.closest("button")) { e.preventDefault(); return startCopy(); }
    if (k.toLowerCase() === "s" && !ctrl) return scanIntoEditor();
    if (k.toLowerCase() === "a" && !ctrl) return startCard();
    if (k === "+" || k === "ArrowUp") return setCopies(S.copies + 1);
    if (k === "-" || k === "ArrowDown") return setCopies(S.copies - 1);
    return;
  }

  // Editor
  if (cropping) {
    if (k === "Enter") { e.preventDefault(); applyCrop(); }
    return;
  }
  if (openPop?.id === "pdf-pop" && k === "Enter") { e.preventDefault(); return $("#pdf-go").click(); }
  if (ctrl && k.toLowerCase() === "s") { e.preventDefault(); return savePdf(); }
  if (ctrl && k.toLowerCase() === "p") { e.preventDefault(); if (!$("#btn-print").disabled) togglePop("print-pop", $("#btn-print")); return; }
  if (ctrl && k.toLowerCase() === "z") { e.preventDefault(); return undo(e.shiftKey); }
  if (ctrl && k.toLowerCase() === "y") { e.preventDefault(); return undo(true); }
  if (ctrl || inField) return;
  const idx = S.pages.findIndex((p) => p.id === S.current);
  switch (k) {
    case "ArrowDown": case "ArrowRight": case "PageDown":
      if (idx < S.pages.length - 1) selectPage(S.pages[idx + 1].id);
      e.preventDefault();
      break;
    case "ArrowUp": case "ArrowLeft": case "PageUp":
      if (idx > 0) selectPage(S.pages[idx - 1].id);
      e.preventDefault();
      break;
    case "r": rotate(90); break;
    case "R": rotate(-90); break;
    case "c": startCrop(); break;
    case "n": scanIntoEditor(); break;
    case "Delete": deleteCurrent(); break;
    case "+": case "=": zoomAt(1.25); break;
    case "-": zoomAt(0.8); break;
    case "0": zoomFit(); break;
    case "1": zoomActual(); break;
  }
});

// ===================================================================== Start
async function init() {
  hydrateIcons();
  S.settings = await invoke("get_settings");
  invoke("features").then((f) => (S.features = f)).catch(() => {});
  await applyTheme();
  renderOptions();
  renderHome();
  await refreshPages();
  findPrinters();
  // Update-Prüfung erst nach der Gerätesuche – die hat Vorrang
  setTimeout(() => { if (S.settings.updateCheck !== false) checkUpdate(); }, 4000);
  handleStartupButton();
  buttonLoop();
  await findDevices();
}

init().catch((e) => fail("Start fehlgeschlagen", e));
