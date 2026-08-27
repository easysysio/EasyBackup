// EasyBackup web interface.
//
// Everything on the page is fetched from the same /v1 API the CLI and the
// desktop app use. Values that come back from the server (paths, host names,
// error messages) are put into the DOM as text, never as markup.

"use strict";

const TOKEN_KEY = "easybackup.token";
// Rendering every entry of a huge snapshot would lock the page up.
const MAX_ROWS = 2000;

const state = {
  token: "",
  info: null,
  repos: [],
  snapshots: [],
  manifest: null,
  entryFilter: "",
};

// ---- small helpers --------------------------------------------------------

function el(tag, props = {}, children = []) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (key === "class") node.className = value;
    else if (key === "text") node.textContent = value;
    else if (key.startsWith("on")) node.addEventListener(key.slice(2), value);
    else if (value !== null && value !== undefined) node.setAttribute(key, value);
  }
  for (const child of [].concat(children)) {
    if (child) node.append(child);
  }
  return node;
}

function byId(id) {
  return document.getElementById(id);
}

function formatBytes(bytes) {
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
  let value = Number(bytes) || 0;
  let unit = 0;
  while (value >= 1024 && unit + 1 < units.length) {
    value /= 1024;
    unit += 1;
  }
  return unit === 0 ? `${value} B` : `${value.toFixed(1)} ${units[unit]}`;
}

function formatTime(value) {
  if (!value) return "-";
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}

function formatUnixTime(seconds) {
  return seconds === null || seconds === undefined ? "-" : formatTime(seconds * 1000);
}

let toastTimer = null;
function toast(message, isError = false) {
  const node = byId("toast");
  node.textContent = message;
  node.classList.toggle("bad", isError);
  node.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(
    () => {
      node.hidden = true;
    },
    isError ? 8000 : 4000,
  );
}

// Asks before anything irreversible, and resolves to what the user chose.
//
// The answer is taken from the buttons themselves rather than only from the
// dialog's `close` event, so the prompt still works in browsers where that
// event does not arrive. Escape and `close` are handled too, and always mean no.
function confirmAction(title, body) {
  return new Promise((resolve) => {
    const dialog = byId("confirm-dialog");
    const buttons = [...dialog.querySelectorAll("button")];
    byId("confirm-title").textContent = title;
    byId("confirm-body").textContent = body;

    let settled = false;
    const finish = (confirmed) => {
      if (settled) return;
      settled = true;
      for (const button of buttons) button.removeEventListener("click", onClick);
      dialog.removeEventListener("close", onClose);
      dialog.removeEventListener("cancel", onCancel);
      if (dialog.open) dialog.close();
      resolve(confirmed);
    };
    const onClick = (event) => finish(event.currentTarget.value === "confirm");
    const onClose = () => finish(dialog.returnValue === "confirm");
    const onCancel = () => finish(false);

    for (const button of buttons) button.addEventListener("click", onClick);
    dialog.addEventListener("close", onClose);
    dialog.addEventListener("cancel", onCancel);
    dialog.returnValue = "";
    dialog.showModal();
  });
}

// ---- talking to the server ------------------------------------------------

async function api(path, options = {}) {
  const headers = new Headers(options.headers || {});
  if (state.token) headers.set("Authorization", `Bearer ${state.token}`);

  const response = await fetch(path, { ...options, headers });
  if (response.status === 401) {
    showSignIn("That token was not accepted.");
    throw new Error("unauthorized");
  }
  if (!response.ok) {
    let message = `${response.status} ${response.statusText}`;
    try {
      const body = await response.json();
      if (body && body.error) message = body.error;
    } catch {
      // A response without a JSON body: the status line is all we have.
    }
    throw new Error(message);
  }
  return response;
}

async function apiJson(path, options) {
  return (await api(path, options)).json();
}

// ---- sign in --------------------------------------------------------------

function showSignIn(message) {
  byId("app").hidden = true;
  byId("sign-out").hidden = true;
  byId("sign-in").hidden = false;
  const error = byId("sign-in-error");
  error.textContent = message || "";
  error.hidden = !message;
  byId("token-input").focus();
}

function showApp() {
  byId("sign-in").hidden = true;
  byId("app").hidden = false;
  byId("sign-out").hidden = !(state.info && state.info.auth_required);
}

byId("sign-in-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  state.token = byId("token-input").value.trim();
  try {
    await loadEverything();
    localStorage.setItem(TOKEN_KEY, state.token);
    showApp();
  } catch (error) {
    if (error.message !== "unauthorized") showSignIn(error.message);
  }
});

byId("sign-out").addEventListener("click", () => {
  state.token = "";
  localStorage.removeItem(TOKEN_KEY);
  showSignIn();
});

// ---- tabs -----------------------------------------------------------------

function selectTab(name) {
  for (const tab of document.querySelectorAll(".tab")) {
    const selected = tab.dataset.tab === name;
    tab.setAttribute("aria-selected", String(selected));
    byId(`tab-${tab.dataset.tab}`).hidden = !selected;
  }
}

for (const tab of document.querySelectorAll(".tab")) {
  tab.addEventListener("click", () => selectTab(tab.dataset.tab));
}

// ---- rendering ------------------------------------------------------------

function renderStats(stats) {
  const cards = [
    ["Repositories", String(stats.repos)],
    ["Snapshots", String(stats.snapshots)],
    ["Chunks stored", stats.objects.toLocaleString()],
    ["Space used", formatBytes(stats.object_bytes)],
  ];
  byId("stats").replaceChildren(
    ...cards.map(([label, value]) =>
      el("div", { class: "stat" }, [
        el("div", { class: "value", text: value }),
        el("div", { class: "label", text: label }),
      ]),
    ),
  );
}

function table(headers, rows) {
  if (rows.length === 0) {
    return el("p", { class: "empty", text: "Nothing here yet." });
  }
  const head = el(
    "tr",
    {},
    headers.map((header) => el("th", { text: header })),
  );
  return el("div", { class: "table-wrap" }, [
    el("table", {}, [el("thead", {}, [head]), el("tbody", {}, rows)]),
  ]);
}

function renderRepos() {
  const rows = state.repos.map((repo) =>
    el("tr", {}, [
      el("td", { text: repo.name }),
      el("td", { class: "numeric", text: String(repo.snapshots) }),
      el("td", { text: formatTime(repo.latest_snapshot) }),
      el("td", {}, [
        el("button", {
          class: "link",
          text: "Show snapshots",
          onclick: () => {
            byId("repo-filter").value = repo.name;
            selectTab("snapshots");
            loadSnapshots().catch((error) => toast(error.message, true));
          },
        }),
      ]),
    ]),
  );
  byId("repos-table").replaceChildren(table(["Repository", "Snapshots", "Latest", ""], rows));
}

function renderRepoFilter() {
  const select = byId("repo-filter");
  const previous = select.value;
  select.replaceChildren(
    el("option", { value: "", text: "All repositories" }),
    ...state.repos.map((repo) => el("option", { value: repo.name, text: repo.name })),
  );
  select.value = state.repos.some((repo) => repo.name === previous) ? previous : "";
}

function renderSnapshots() {
  const rows = state.snapshots.map((snapshot) =>
    el("tr", {}, [
      el("td", { text: formatTime(snapshot.created_at) }),
      el("td", { text: snapshot.repo }),
      el("td", { text: snapshot.hostname }),
      el("td", { class: "numeric", text: String(snapshot.stats.files) }),
      el("td", { class: "numeric", text: formatBytes(snapshot.stats.total_bytes) }),
      el("td", { class: "path", title: snapshot.root, text: snapshot.root }),
      el("td", { text: (snapshot.tags || []).join(", ") }),
      el("td", {}, [
        el("button", {
          class: "link",
          text: "Browse",
          onclick: () => openSnapshot(snapshot.repo, snapshot.id),
        }),
        el("button", {
          class: "link",
          text: "Forget",
          onclick: () => forgetSnapshot(snapshot),
        }),
      ]),
    ]),
  );

  byId("snapshots-table").replaceChildren(
    table(["Created", "Repository", "Host", "Files", "Size", "Source", "Tags", ""], rows),
  );
}

// Turns the filter box into a matcher.
//
// Plain words are treated as a substring search, which is what a search box
// should do; anything with a glob character or a slash is matched the way
// `--include` matches on the command line.
function buildMatcher(pattern) {
  const trimmed = pattern.trim();
  if (!trimmed) return () => true;

  if (!/[*?/]/.test(trimmed)) {
    const needle = trimmed.toLowerCase();
    return (path) => path.toLowerCase().includes(needle);
  }

  const anchored = trimmed.includes("/");
  const source = trimmed
    .replace(/[.+^${}()|[\]\\]/g, "\\$&")
    .replace(/\*\*/g, " ")
    .replace(/\*/g, "[^/]*")
    .replace(/ /g, ".*")
    .replace(/\?/g, "[^/]");

  let regexp;
  try {
    regexp = new RegExp(`^${source}$`);
  } catch {
    return () => true;
  }
  return (path) => regexp.test(anchored ? path : path.split("/").pop());
}

function renderEntries() {
  const manifest = state.manifest;
  if (!manifest) return;

  const matches = buildMatcher(state.entryFilter);
  const entries = manifest.entries.filter((entry) => matches(entry.path));
  const shown = entries.slice(0, MAX_ROWS);

  const rows = shown.map((entry) =>
    el("tr", {}, [
      el("td", { text: entry.kind }),
      el("td", {
        class: "numeric",
        text: entry.kind === "file" ? formatBytes(entry.size) : "-",
      }),
      el("td", {
        text:
          entry.mode === null || entry.mode === undefined
            ? "-"
            : entry.mode.toString(8).padStart(4, "0"),
      }),
      el("td", { text: formatUnixTime(entry.mtime) }),
      el("td", {
        class: "path",
        text: entry.target ? `${entry.path} -> ${entry.target}` : entry.path,
      }),
      el("td", {}, [
        entry.kind === "file"
          ? el("button", {
              class: "link",
              text: "Download",
              onclick: (event) => downloadEntry(manifest, entry, event.target),
            })
          : null,
      ]),
    ]),
  );

  const total = entries.reduce((sum, entry) => sum + (entry.size || 0), 0);
  byId("snapshot-meta").textContent =
    `${entries.length} of ${manifest.entries.length} entries, ${formatBytes(total)}. ` +
    `Taken ${formatTime(manifest.created_at)} on ${manifest.hostname} from ${manifest.root}`;

  const parts = [table(["Kind", "Size", "Mode", "Modified", "Path", ""], rows)];
  if (entries.length > shown.length) {
    parts.push(
      el("p", {
        class: "empty",
        text: `Showing the first ${MAX_ROWS} matches; narrow the filter to see the rest.`,
      }),
    );
  }
  byId("entries-table").replaceChildren(...parts);
}

// ---- actions --------------------------------------------------------------

async function loadEverything() {
  const [stats, repos] = await Promise.all([apiJson("/v1/stats"), apiJson("/v1/repos")]);
  state.repos = repos;
  renderStats(stats);
  renderRepos();
  renderRepoFilter();
  await loadSnapshots();
}

async function loadSnapshots() {
  const repo = byId("repo-filter").value;
  const path = repo ? `/v1/repos/${encodeURIComponent(repo)}/snapshots` : "/v1/snapshots";
  state.snapshots = await apiJson(path);
  renderSnapshots();
}

async function openSnapshot(repo, id) {
  try {
    state.manifest = await apiJson(
      `/v1/repos/${encodeURIComponent(repo)}/snapshots/${encodeURIComponent(id)}`,
    );
    byId("snapshot-title").textContent = `Snapshot ${id}`;
    byId("snapshot-detail").hidden = false;
    renderEntries();
    byId("snapshot-detail").scrollIntoView({ behavior: "smooth", block: "start" });
  } catch (error) {
    toast(error.message, true);
  }
}

async function forgetSnapshot(snapshot) {
  const confirmed = await confirmAction(
    "Forget this snapshot?",
    `${snapshot.id} from ${formatTime(snapshot.created_at)} in ${snapshot.repo}. ` +
      "The snapshot is deleted now; its data is freed by the next garbage collection.",
  );
  if (!confirmed) return;

  try {
    await api(
      `/v1/repos/${encodeURIComponent(snapshot.repo)}/snapshots/${encodeURIComponent(snapshot.id)}`,
      { method: "DELETE" },
    );
    if (state.manifest && state.manifest.id === snapshot.id) {
      state.manifest = null;
      byId("snapshot-detail").hidden = true;
    }
    toast(`Forgot ${snapshot.id}`);
    await loadEverything();
  } catch (error) {
    toast(error.message, true);
  }
}

async function downloadEntry(manifest, entry, button) {
  const name = entry.path.split("/").pop() || "download";
  button.disabled = true;
  document.body.classList.add("busy");
  try {
    const response = await api(
      `/v1/repos/${encodeURIComponent(manifest.repo)}/snapshots/` +
        `${encodeURIComponent(manifest.id)}/file?path=${encodeURIComponent(entry.path)}`,
    );
    // The whole file passes through memory here, which is fine for the
    // documents this view is meant for. Whole-tree restores belong to the CLI.
    const blob = await response.blob();
    const url = URL.createObjectURL(blob);
    const link = el("a", { href: url, download: name });
    document.body.append(link);
    link.click();
    link.remove();
    URL.revokeObjectURL(url);
    toast(`Downloaded ${name} (${formatBytes(blob.size)})`);
  } catch (error) {
    toast(error.message, true);
  } finally {
    button.disabled = false;
    document.body.classList.remove("busy");
  }
}

byId("run-gc").addEventListener("click", async () => {
  const confirmed = await confirmAction(
    "Collect garbage?",
    "Every chunk that no snapshot references is deleted. This cannot be undone.",
  );
  if (!confirmed) return;

  const button = byId("run-gc");
  button.disabled = true;
  try {
    const report = await apiJson("/v1/maintenance/gc", { method: "POST" });
    toast(
      `Removed ${report.removed_objects} chunks, freed ${formatBytes(report.freed_bytes)}; ` +
        `${report.kept_objects} still in use.`,
    );
    await loadEverything();
  } catch (error) {
    toast(error.message, true);
  } finally {
    button.disabled = false;
  }
});

byId("repo-filter").addEventListener("change", () => {
  loadSnapshots().catch((error) => toast(error.message, true));
});

byId("entry-filter").addEventListener("input", (event) => {
  state.entryFilter = event.target.value;
  renderEntries();
});

// ---- start ----------------------------------------------------------------

async function boot() {
  selectTab("overview");
  try {
    state.info = await (await fetch("/v1/info")).json();
    byId("server-version").textContent =
      `v${state.info.version}, protocol ${state.info.protocol}`;
  } catch {
    toast("Could not reach the server.", true);
    return;
  }

  state.token = localStorage.getItem(TOKEN_KEY) || "";
  if (state.info.auth_required && !state.token) {
    showSignIn();
    return;
  }

  try {
    await loadEverything();
    showApp();
  } catch (error) {
    if (error.message !== "unauthorized") {
      showSignIn(error.message);
    }
  }
}

boot();
