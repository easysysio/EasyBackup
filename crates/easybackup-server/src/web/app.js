// EasyBackup web interface.
//
// Everything on the page is fetched from the same /v1 API the CLI and the
// desktop app use. Values that come back from the server (paths, host names,
// error messages) are put into the DOM as text, never as markup.

"use strict";

// Earlier versions kept a full-access token here; it must not linger.
localStorage.removeItem("easybackup.token");

// Rendering every entry of a huge snapshot would lock the page up.
const MAX_ROWS = 2000;

const state = {
  info: null,
  who: null,
  clients: [],
  users: [],
  repos: [],
  // What administrators set for old backups; null for everybody else.
  retention: null,
  // How alerts are sent; null if they are not, or for everybody else.
  mail: null,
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
  // The sign-in form is there already, and says why.
  if (message === "unauthorized") return;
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
    const onClose = () => {
      // One that arrives while the dialog is open is about the question before.
      if (!dialog.open) finish(dialog.returnValue === "confirm");
    };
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
  // The session cookie identifies us; this header proves the request came from
  // this page and not from another site using the same browser.
  const headers = new Headers(options.headers || {});
  headers.set("X-EasyBackup", "web");
  if (options.body) headers.set("Content-Type", "application/json");

  const asked = state.who;
  const response = await fetch(path, { ...options, headers });
  // Somebody signed out meanwhile, and maybe somebody else in: not for them.
  if (asked && state.who !== asked) throw new Error("unauthorized");
  if (response.status === 401 && path !== "/v1/session") {
    // Only the first of several requests has something to say.
    if (state.who) showSignIn("Your session has ended. Please sign in again.");
    else if (byId("sign-in").hidden) showSignIn();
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
  const settingUp = Boolean(state.info) && state.info.needs_setup;
  byId("sign-in").hidden = settingUp;
  byId("setup").hidden = !settingUp;
  const error = byId(settingUp ? "setup-error" : "sign-in-error");
  error.textContent = message || "";
  error.hidden = !message;
  byId("no-users").hidden = !state.info || state.info.has_users;
  // Nothing of the last session may stay behind on the page.
  state.who = null;
  state.manifest = null;
  state.retention = null;
  state.mail = null;
  renderHealth(null);
  clearHistory();
  byId("who").textContent = "";
  byId("snapshot-detail").hidden = true;
  for (const id of ["stats", "repos-table", "snapshots-table", "entries-table", "clients-table", "users-table", "repo-filter"]) {
    byId(id).replaceChildren();
  }
  if (byId("token-dialog").open) closeTokenDialog();
  if (byId("password-dialog").open) closePasswordDialog();
  if (byId("retention-dialog").open) byId("retention-dialog").close();
  closeMailDialog();
  byId("user-form").reset();
  byId("change-password").hidden = true;
  byId("password").value = "";
  if (settingUp) byId("setup-password").focus();
  else byId(byId("username").value ? "password" : "username").focus();
}

byId("setup-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const fail = (message) => {
    byId("setup-error").textContent = message;
    byId("setup-error").hidden = false;
  };
  if (byId("setup-password").value !== byId("setup-again").value) {
    fail("Those passwords are not the same.");
    return;
  }
  const button = event.target.querySelector("button[type=submit]");
  button.disabled = true;
  try {
    state.who = await apiJson("/v1/setup", {
      method: "POST",
      body: JSON.stringify({
        username: byId("setup-username").value.trim(),
        password: byId("setup-password").value,
      }),
    });
    state.info.has_users = true;
    state.info.needs_setup = false;
    event.target.reset();
    await loadEverything();
    showApp();
  } catch (error) {
    if (error.message === "unauthorized") return;
    // Somebody may have created the account in the meantime.
    state.info = await fetch("/v1/info").then((response) => response.json(), () => state.info);
    if (state.info.needs_setup) fail(error.message);
    else showSignIn(error.message);
  } finally {
    button.disabled = false;
  }
});

function showApp() {
  byId("sign-in").hidden = true;
  byId("setup").hidden = true;
  byId("app").hidden = false;
  const signedIn = state.who && state.who.kind === "user";
  byId("sign-out").hidden = !signedIn;
  byId("change-password").hidden = !signedIn;
  byId("who").textContent = signedIn ? state.who.name : "";

  // The server decides what is allowed; this only hides what would be refused.
  for (const element of document.querySelectorAll("[data-needs]")) {
    element.hidden = element.dataset.needs === "accounts" ? !managesUsers() : !state.who.admin;
  }
  // Somebody else may have been looking at a tab this person does not have.
  const current = document.querySelector('.tab[aria-selected="true"]');
  if (!current || current.hidden) selectTab("overview");
}

function managesUsers() {
  return state.who.admin && state.who.kind === "user";
}

byId("sign-in-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const button = event.target.querySelector("button[type=submit]");
  button.disabled = true;
  try {
    const who = await apiJson("/v1/session", {
      method: "POST",
      body: JSON.stringify({
        username: byId("username").value.trim(),
        password: byId("password").value,
      }),
    });
    byId("password").value = "";
    state.who = who;
    await loadEverything();
    showApp();
  } catch (error) {
    if (error.message !== "unauthorized") showSignIn(error.message);
  } finally {
    button.disabled = false;
  }
});

byId("sign-out").addEventListener("click", async () => {
  try {
    await api("/v1/session", { method: "DELETE" });
    showSignIn();
  } catch (error) {
    // Saying "signed out" while the session lives on would be worse.
    toast(`Could not sign out: ${error.message}`, true);
  }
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

// `stats` covers the whole server, so only administrators get it.
function renderStats(stats, disk) {
  const latest = state.repos.reduce(
    (newest, repo) => (repo.latest_snapshot > newest ? repo.latest_snapshot : newest),
    "",
  );
  const cards = stats
    ? [
        ["Repositories", String(stats.repos)],
        ["Snapshots", String(stats.snapshots)],
        ["Chunks stored", stats.objects.toLocaleString()],
        ["Space used", formatBytes(stats.object_bytes)],
        ...(disk ? [["Free on the disk", formatBytes(disk.free_bytes)]] : []),
      ]
    : [
        ["Your machines", String(state.clients.length)],
        ["Snapshots", String(state.repos.reduce((sum, repo) => sum + repo.snapshots, 0))],
        ["Latest backup", latest ? formatTime(latest) : "never"],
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

// Who sees a repository besides the administrators, who can change it here.
function ownerCell(repo, owner) {
  if (!state.who.admin) return null;
  if (!managesUsers()) return el("td", { text: owner || "-" });
  const select = el("select", { "aria-label": `Owner of ${repo}` }, [
    el("option", { value: "", text: "Administrators only" }),
    ...state.users.map((user) => el("option", { value: user.name, text: user.name })),
  ]);
  select.value = owner || "";
  select.addEventListener("change", async () => {
    try {
      await api(`/v1/repos/${encodeURIComponent(repo)}/owner`, {
        method: "PUT",
        body: JSON.stringify({ owner: select.value || null }),
      });
      toast(select.value ? `${repo} belongs to ${select.value} now` : `Only administrators see ${repo} now`);
    } catch (error) {
      toast(error.message, true);
    }
    await loadEverything().catch((error) => toast(error.message, true));
  });
  return el("td", {}, [select]);
}

function withOwner(headers) {
  return state.who.admin ? headers.toSpliced(1, 0, "Owner") : headers;
}

function renderRepos() {
  const rows = state.repos.map((repo) =>
    el("tr", {}, [
      el("td", { text: repo.name }),
      ownerCell(repo.name, repo.owner),
      el("td", { class: "numeric", text: String(repo.snapshots) }),
      el("td", { text: formatTime(repo.latest_snapshot) }),
      el("td", {}, [
        state.who.admin
          ? el("button", {
              class: "link",
              title: "Change what is kept",
              text: describeRetention(repo.retention),
              onclick: () => openRetentionDialog(repo.name),
            })
          : el("span", { text: describeRetention(repo.retention) }),
      ]),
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
  byId("repos-table").replaceChildren(table(withOwner(["Repository", "Snapshots", "Latest", "Keeps", ""]), rows));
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

// A backup of a single file names it apart from the folder it is in.
function sourceOf({ root, file }) {
  if (!file) return root;
  const separator = root.includes("\\") && !root.includes("/") ? "\\" : "/";
  return root.endsWith(separator) ? root + file : root + separator + file;
}

function renderSnapshots() {
  const rows = state.snapshots.map((snapshot) =>
    el("tr", {}, [
      el("td", { text: formatTime(snapshot.created_at) }),
      el("td", { text: snapshot.repo }),
      el("td", { text: snapshot.hostname }),
      el("td", { class: "numeric", text: String(snapshot.stats.files) }),
      el("td", { class: "numeric", text: formatBytes(snapshot.stats.total_bytes) }),
      el("td", { class: "path", title: sourceOf(snapshot), text: sourceOf(snapshot) }),
      el("td", { text: (snapshot.tags || []).join(", ") }),
      el("td", {}, [
        el("button", {
          class: "link",
          text: "Browse",
          onclick: () => openSnapshot(snapshot.repo, snapshot.id),
        }),
        // Refused to anybody else.
        state.who.admin
          ? el("button", {
              class: "link",
              text: "Forget",
              onclick: () => forgetSnapshot(snapshot),
            })
          : null,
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
// `--include` matches on the command line, where naming a folder means
// everything in it.
function buildMatcher(pattern) {
  const trimmed = pattern.trim();
  if (!trimmed) return () => true;

  if (!/[*?/]/.test(trimmed)) {
    const needle = trimmed.toLowerCase();
    return (path) => path.toLowerCase().includes(needle);
  }

  const glob = trimmed.replace(/\/+$/, "");
  // Without a slash, a pattern is about names, wherever they are.
  const anchored = glob.includes("/");
  const segments = glob
    .split("/")
    .filter((segment) => segment && segment !== ".")
    .map((segment) => (segment === "**" ? null : segmentRegExp(segment)));
  if (segments.length === 0) return () => false;

  const matches = (parts) =>
    anchored ? matchSegments(segments, parts) : !segments[0] || segments[0].test(parts.at(-1));
  return (path) => {
    const parts = path.split("/");
    return parts.some((_, index) => matches(parts.slice(0, index + 1)));
  };
}

function segmentRegExp(segment) {
  const source = segment.replace(/[*?.+^${}()|[\]\\]/g, (found) => {
    if (found === "*") return ".*";
    return found === "?" ? "." : `\\${found}`;
  });
  return new RegExp(`^${source}$`, "su");
}

// `null` stands for `**`: any number of folders, or none.
function matchSegments(segments, parts) {
  if (segments.length === 0) return parts.length === 0;
  const [first, ...rest] = segments;
  if (first) return parts.length > 0 && first.test(parts[0]) && matchSegments(rest, parts.slice(1));
  return matchSegments(rest, parts) || (parts.length > 0 && matchSegments(segments, parts.slice(1)));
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
          ? el("a", {
              // The browser streams this straight to disk, whatever its size.
              href:
                `/v1/repos/${encodeURIComponent(manifest.repo)}/snapshots/` +
                `${encodeURIComponent(manifest.id)}/file?path=${encodeURIComponent(entry.path)}`,
              download: entry.path.split("/").pop() || "download",
              text: "Download",
            })
          : null,
      ]),
    ]),
  );

  const total = entries.reduce((sum, entry) => sum + (entry.size || 0), 0);
  byId("snapshot-meta").textContent =
    `${entries.length} of ${manifest.entries.length} entries, ${formatBytes(total)}. ` +
    `Taken ${formatTime(manifest.created_at)} on ${manifest.hostname} from ${sourceOf(manifest)}`;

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

// Counts what was asked for, so that a late answer does not replace a newer one.
const asked = { everything: 0, snapshots: 0, manifest: 0 };

async function loadEverything() {
  const turn = ++asked.everything;
  // One part that cannot be read must not hide the others, least of all from
  // the administrator who has to repair it.
  const problems = [];
  const part = async (wanted, path, otherwise = null) => {
    if (!wanted) return otherwise;
    try {
      return await apiJson(path);
    } catch (error) {
      if (error.message === "unauthorized") throw error;
      // The page says so in place, see renderRetention.
      if (path !== "/v1/retention") problems.push(error.message);
      return otherwise;
    }
  };
  const { admin } = state.who;
  const [stats, settings, retention, repos, clients, users, health, mail] = await Promise.all([
    part(admin, "/v1/stats"),
    part(admin, "/v1/settings"),
    part(admin, "/v1/retention"),
    part(true, "/v1/repos", []),
    part(true, "/v1/clients", []),
    part(managesUsers(), "/v1/users", []),
    part(true, "/v1/health"),
    part(managesUsers(), "/v1/mail"),
  ]);
  if (turn !== asked.everything) return;
  state.retention = retention;
  state.repos = repos;
  state.clients = clients;
  state.users = users;
  state.mail = mail;
  renderClients();
  renderUsers();
  renderStats(stats, health && health.disk);
  renderHealth(health);
  renderMail();
  renderLate();
  if (settings) renderCompression(settings.compression);
  renderRetention();
  renderRepos();
  renderRepoFilter();
  for (const load of [loadHistory, loadSnapshots]) {
    try {
      await load();
    } catch (error) {
      if (error.message === "unauthorized") throw error;
      problems.push(error.message);
    }
  }
  if (problems.length > 0) toast([...new Set(problems)].join("; "), true);
}

async function loadSnapshots() {
  const turn = ++asked.snapshots;
  const repo = byId("repo-filter").value;
  const path = repo ? `/v1/repos/${encodeURIComponent(repo)}/snapshots` : "/v1/snapshots";
  const snapshots = await apiJson(path);
  if (turn !== asked.snapshots) return;
  state.snapshots = snapshots;
  renderSnapshots();
}

async function openSnapshot(repo, id) {
  const turn = ++asked.manifest;
  try {
    const manifest = await apiJson(
      `/v1/repos/${encodeURIComponent(repo)}/snapshots/${encodeURIComponent(id)}`,
    );
    if (turn !== asked.manifest) return;
    state.manifest = manifest;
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

// ---- clients --------------------------------------------------------------

function describeDays(days) {
  if (days === 0) return "never";
  return days === 1 ? "1 day" : `${days} days`;
}

/** After how long without a backup a machine is late; administrators choose. */
function lateAfterCell(client) {
  const current = client.late_after_days;
  if (!state.who.admin) return el("td", { text: describeDays(current) });
  // A day more than a day, two days, a week, two weeks and a month, and what was
  // set in another way.
  const choices = [...new Set([2, 3, 8, 15, 32, current])].filter((days) => days > 0);
  const select = el(
    "select",
    { "aria-label": `${client.name} is late after` },
    [...choices.toSorted((a, b) => a - b), 0].map((days) =>
      el("option", { value: String(days), text: describeDays(days) }),
    ),
  );
  select.value = String(current);
  select.addEventListener("change", async () => {
    try {
      await api(`/v1/clients/${encodeURIComponent(client.name)}/late-after`, {
        method: "PUT",
        body: JSON.stringify({ days: Number(select.value) }),
      });
      toast("Saved");
    } catch (error) {
      toast(error.message, true);
    }
    await loadEverything().catch((error) => toast(error.message, true));
  });
  return el("td", {}, [select]);
}

function describeLastBackup(client) {
  if (!client.last_backup) return `no backup since it was added, ${formatTime(client.created_at)}`;
  const days = Math.floor((Date.now() - new Date(client.last_backup)) / 86_400_000);
  return `last backup ${describeDays(Math.max(days, 1))} ago, ${formatTime(client.last_backup)}`;
}

/** The first thing to see: machines that stopped backing up. */
function renderLate() {
  const checked = state.clients.filter((client) => client.late_after_days > 0);
  const late = checked.filter((client) => client.late);
  byId("late-card").hidden = checked.length === 0;
  byId("late-card").classList.toggle("warning", late.length > 0);
  byId("late-title").textContent = late.length > 0 ? "Late backups" : "Backups are on time";
  byId("late-machines").replaceChildren(
    late.length > 0
      ? el(
          "ul",
          {},
          late.map((client) =>
            el("li", {}, [
              el("strong", { text: client.name }),
              `: ${describeLastBackup(client)}`,
            ]),
          ),
        )
      : el("p", {
          class: "muted",
          text: "No machine has gone without a backup for longer than set under Clients.",
        }),
  );
}

// ---- stored data ----------------------------------------------------------

const MAX_DAMAGED = 5;

function describeDamage({ created_at, id, files, example }) {
  const taken = created_at ? formatTime(created_at) : id;
  if (!files) {
    const rest = state.who.admin ? " The server frees no space until you forget it." : "";
    return `${taken}: nothing can be restored, as the list of files is damaged.${rest} `;
  }
  return `${taken}: ${files === 1 ? example : `${files} files, such as ${example}`}`;
}

/** Null after signing out, or if the server could not say. */
function renderHealth(health) {
  const { check = null, damaged = null, disk = null } = health || {};
  byId("disk-card").hidden = !disk || !disk.low;
  if (disk) {
    byId("disk-text").textContent =
      `${formatBytes(disk.free_bytes)} of ${formatBytes(disk.total_bytes)} are free. Backups fail ` +
      "once the disk is full. Keep fewer old backups, or add space.";
  }

  const repos = Map.groupBy(damaged || [], (snapshot) => snapshot.repo);
  byId("damage-card").hidden = repos.size === 0;
  byId("damage-list").replaceChildren(
    ...[...repos].map(([repo, snapshots]) =>
      el("div", {}, [
        el("strong", { text: repo }),
        el("ul", {}, [
          ...snapshots.slice(0, MAX_DAMAGED).map((snapshot) =>
            el("li", {}, [
              describeDamage(snapshot),
              // It may not be in the list of snapshots, and is of no use.
              state.who.admin && !snapshot.files
                ? el("button", {
                    class: "link",
                    text: "Forget",
                    onclick: () => forgetSnapshot(snapshot),
                  })
                : null,
            ]),
          ),
          snapshots.length > MAX_DAMAGED
            ? el("li", { text: `and ${snapshots.length - MAX_DAMAGED} more` })
            : null,
        ]),
      ]),
    ),
  );

  byId("check-card").hidden = !check;
  if (!check) return;
  const parts = [];
  if (check.finished_at) parts.push(`Last completed ${formatTime(check.finished_at)}.`);
  if (check.started_at && check.percent < 100) {
    parts.push(`${check.finished_at ? "The next one" : "The first check"} is ${check.percent}% done.`);
  }
  if (!check.started_at) parts.push("The first check starts in a minute.");
  if (damaged && damaged.length === 0) parts.push("No stored backup is known to be damaged.");
  byId("check-status").textContent = parts.join(" ");
  byId("check-problem").textContent = check.problem ? `It cannot go on: ${check.problem}` : "";
  byId("check-problem").hidden = !check.problem;
}

// ---- email alerts ---------------------------------------------------------

function renderMail() {
  const { mail } = state;
  byId("mail-status").textContent = mail
    ? `Alerts go to ${mail.to.join(", ")}.`
    : "Off. Nobody is told until they open this page.";
  byId("mail-change").textContent = mail ? "Change…" : "Set up…";
  byId("mail-test").hidden = byId("mail-remove").hidden = !mail;
  byId("mail-problem").hidden = !mail || !mail.last_error;
  byId("mail-problem").textContent = (mail && mail.last_error) || "";
}

function openMailDialog() {
  const mail = state.mail || { to: [], from: "", host: "", port: 587, security: "starttls" };
  byId("mail-form").reset();
  byId("mail-error").hidden = true;
  byId("mail-to").value = mail.to.join(", ");
  byId("mail-from").value = mail.from;
  byId("mail-host").value = mail.host;
  byId("mail-port").value = mail.port;
  byId("mail-security").value = mail.security;
  byId("mail-username").value = mail.username || "";
  byId("mail-password").placeholder = mail.username ? "unchanged" : "none";
  byId("mail-dialog").showModal();
}

/** Leaves no password behind. */
function closeMailDialog() {
  byId("mail-form").reset();
  if (byId("mail-dialog").open) byId("mail-dialog").close();
}

const MAIL_PORTS = { starttls: "587", tls: "465", none: "25" };

byId("mail-security").addEventListener("change", () => {
  // Only one that goes with another choice, and not one that somebody typed.
  if (Object.values(MAIL_PORTS).includes(byId("mail-port").value)) {
    byId("mail-port").value = MAIL_PORTS[byId("mail-security").value];
  }
});
byId("mail-change").addEventListener("click", openMailDialog);
byId("mail-cancel").addEventListener("click", closeMailDialog);
byId("mail-dialog").addEventListener("cancel", closeMailDialog);
byId("mail-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const button = event.target.querySelector("button[type=submit]");
  button.disabled = true;
  try {
    await api("/v1/mail", {
      method: "PUT",
      body: JSON.stringify({
        to: byId("mail-to").value.split(/[\s,;]+/).filter(Boolean),
        from: byId("mail-from").value.trim(),
        host: byId("mail-host").value.trim(),
        port: Number(byId("mail-port").value),
        security: byId("mail-security").value,
        username: byId("mail-username").value.trim() || null,
        password: byId("mail-password").value || null,
      }),
    });
    closeMailDialog();
    toast("Saved. Send a test to see whether it works.");
    await loadEverything();
  } catch (error) {
    if (byId("mail-dialog").open) {
      byId("mail-error").textContent = error.message;
      byId("mail-error").hidden = false;
    } else {
      toast(error.message, true);
    }
  } finally {
    button.disabled = false;
  }
});

byId("mail-test").addEventListener("click", async () => {
  const button = byId("mail-test");
  button.disabled = true;
  try {
    await api("/v1/mail/test", { method: "POST" });
    toast("Sent. It should arrive in a moment.");
  } catch (error) {
    toast(error.message, true);
  }
  button.disabled = false;
  await loadEverything().catch((error) => toast(error.message, true));
});

byId("mail-remove").addEventListener("click", async () => {
  const confirmed = await confirmAction(
    "Turn email alerts off?",
    "The mail server's settings and its password are deleted. Problems are only on this page then.",
  );
  if (!confirmed) return;
  try {
    await api("/v1/mail", { method: "DELETE" });
    toast("Email alerts are off");
    await loadEverything();
  } catch (error) {
    toast(error.message, true);
  }
});

function renderClients() {
  const rows = state.clients.map((client) => {
    return el("tr", {}, [
      el("td", { text: client.name }),
      ownerCell(client.repo, client.owner),
      el("td", { text: client.repo }),
      el("td", { text: client.last_seen ? formatTime(client.last_seen) : "never" }),
      el("td", {}, [
        client.last_backup ? formatTime(client.last_backup) : "never",
        client.late ? el("span", { class: "late", text: " (late)" }) : null,
      ]),
      lateAfterCell(client),
      el("td", {}, [
        el("button", { class: "link", text: "Revoke", onclick: () => revokeClient(client) }),
      ]),
    ]);
  });
  byId("clients-table").replaceChildren(
    table(withOwner(["Name", "Repository", "Last seen", "Last backup", "Late after", ""]), rows),
  );
}

byId("client-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const form = event.target;
  const name = byId("client-name").value.trim();
  const repo = byId("client-repo").value.trim() || null;
  try {
    const created = await apiJson("/v1/clients", {
      method: "POST",
      body: JSON.stringify({ name, repo }),
    });
    form.reset();
    showToken(created);
    await loadEverything();
  } catch (error) {
    toast(error.message, true);
  }
});

// This page may be open on the server itself, under a name that leads nowhere
// from another machine.
const local = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);
const serverAddress = local
  ? location.origin.replace(location.hostname, "<this server's address>")
  : location.origin;
byId("register-command").textContent = `sudo easybackup register ${serverAddress}`;

function showToken({ client, token, fingerprint }) {
  // Every value is limited to characters that need no quoting in any shell.
  // For the whole machine, which is what its agent and `job` commands go by.
  let command = `sudo easybackup --system config set --server ${serverAddress} --repo ${client.repo}`;
  if (fingerprint) command += ` --fingerprint ${fingerprint}`;
  command += ` --token ${token}`;
  byId("token-title").textContent = `Set up ${client.name}`;
  byId("token-command").value = command;
  byId("token-dialog").showModal();
}

function closeTokenDialog() {
  byId("token-command").value = "";
  byId("token-dialog").close();
}

byId("token-done").addEventListener("click", closeTokenDialog);
byId("token-dialog").addEventListener("cancel", closeTokenDialog);
byId("token-copy").addEventListener("click", async () => {
  const command = byId("token-command");
  command.select();
  try {
    await navigator.clipboard.writeText(command.value);
    byId("token-copy").textContent = "Copied";
  } catch {
    // Not every browser allows it; the text is selected, ready for Ctrl-C.
    byId("token-copy").textContent = "Press Ctrl-C or ⌘C";
  }
  setTimeout(() => {
    byId("token-copy").textContent = "Copy";
  }, 3000);
});

async function revokeClient(client) {
  const confirmed = await confirmAction(
    `Revoke ${client.name}?`,
    "Its token stops working now, so that machine can no longer back up or restore. " +
      "The backups it made are kept.",
  );
  if (!confirmed) return;
  try {
    await api(`/v1/clients/${encodeURIComponent(client.name)}`, { method: "DELETE" });
    toast(`Revoked ${client.name}`);
    await loadEverything();
  } catch (error) {
    toast(error.message, true);
  }
}

// ---- users ----------------------------------------------------------------

function renderUsers() {
  const rows = state.users.map((user) => {
    const own = user.name === state.who.name;
    return el("tr", {}, [
      el("td", { text: own ? `${user.name} (you)` : user.name }),
      el("td", { text: user.admin ? "Administrator" : "User" }),
      el("td", { text: formatTime(user.created_at) }),
      el(
        "td",
        {},
        own
          ? []
          : [
              el("button", {
                class: "link",
                text: "Reset password",
                onclick: () => openPasswordDialog(user.name),
              }),
              el("button", { class: "link", text: "Remove", onclick: () => removeUser(user) }),
            ],
      ),
    ]);
  });
  byId("users-table").replaceChildren(table(["Name", "Role", "Added", ""], rows));
}

byId("user-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const form = event.target;
  try {
    const user = await apiJson("/v1/users", {
      method: "POST",
      body: JSON.stringify({
        name: byId("user-name").value.trim(),
        password: byId("user-password").value,
        admin: byId("user-admin").checked,
      }),
    });
    form.reset();
    toast(`Added ${user.name}`);
    // Also offered as an owner now.
    await loadEverything();
  } catch (error) {
    toast(error.message, true);
  }
});

async function removeUser(user) {
  const confirmed = await confirmAction(
    `Remove ${user.name}?`,
    "They are signed out and can no longer sign in. Their machines keep backing up until you " +
      "revoke them, and only administrators see those from now on.",
  );
  if (!confirmed) return;
  try {
    await api(`/v1/users/${encodeURIComponent(user.name)}`, { method: "DELETE" });
    toast(`Removed ${user.name}`);
    await loadEverything();
  } catch (error) {
    toast(error.message, true);
  }
}

// Whose password the dialog changes; null for one's own.
let passwordFor = null;

function openPasswordDialog(name) {
  passwordFor = name;
  byId("password-form").reset();
  byId("password-error").hidden = true;
  byId("password-title").textContent = name ? `New password for ${name}` : "Change your password";
  byId("current-password-field").hidden = Boolean(name);
  byId("current-password").required = !name;
  byId("password-dialog").showModal();
}

function closePasswordDialog() {
  byId("password-form").reset();
  byId("password-dialog").close();
}

byId("change-password").addEventListener("click", () => openPasswordDialog(null));
byId("password-cancel").addEventListener("click", closePasswordDialog);
byId("password-dialog").addEventListener("cancel", closePasswordDialog);
byId("password-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const error = byId("password-error");
  const password = byId("new-password").value;
  error.hidden = true;
  try {
    if (password !== byId("repeat-password").value) {
      throw new Error("the new passwords are not the same");
    }
    if (passwordFor) {
      await api(`/v1/users/${encodeURIComponent(passwordFor)}/password`, {
        method: "PUT",
        body: JSON.stringify({ password }),
      });
    } else {
      await api("/v1/session/password", {
        method: "POST",
        body: JSON.stringify({ current: byId("current-password").value, password }),
      });
    }
    closePasswordDialog();
    toast("Password changed");
  } catch (failure) {
    error.textContent = failure.message;
    error.hidden = false;
  }
});

// ---- old backups ----------------------------------------------------------

function describeRetention(keep) {
  if (!keep) return "every backup";
  return [
    [keep.daily, "day"],
    [keep.weekly, "week"],
    [keep.monthly, "month"],
  ]
    .filter(([count]) => count > 0)
    .map(([count, unit]) => `${count} ${unit}${count === 1 ? "" : "s"}`)
    .join(", ");
}

const COMPRESSION_HINTS = {
  speed: "Takes the least work. For a slow server or a fast network.",
  balanced: "Takes less space than the fastest, and rarely slows a backup down.",
  size: "Takes the least space, but large first backups can take many times longer.",
};

function renderCompression(compression) {
  state.compression = compression;
  byId("compression").value = compression;
  byId("compression-hint").textContent = COMPRESSION_HINTS[compression];
}

byId("compression").addEventListener("change", async () => {
  const before = state.compression;
  const compression = byId("compression").value;
  renderCompression(compression);
  try {
    await api("/v1/settings", { method: "PUT", body: JSON.stringify({ compression }) });
    toast("Saved");
  } catch (error) {
    renderCompression(before);
    toast(error.message, true);
  }
});

function renderRetention() {
  if (!state.who.admin) return;
  if (!state.retention) {
    byId("retention-default").textContent =
      "The rules cannot be read, so nothing is deleted. Setting them again replaces them all.";
    return;
  }
  const keep = state.retention.default;
  byId("retention-default").textContent = keep
    ? `Keeps the last backup of each of the latest ${describeRetention(keep)}.`
    : "Keeps every backup, until the disk is full.";
}

const NO_RULES = { default: null, repos: {} };

// Which repository the dialog is about; null for all without a rule of their own.
let retentionFor = null;

function openRetentionDialog(repo) {
  const { default: shared, repos } = state.retention || NO_RULES;
  const own = repo !== null && Object.hasOwn(repos, repo);
  const keep = own ? repos[repo] : shared;
  retentionFor = repo;
  byId("retention-title").textContent = repo ? `Old backups of ${repo}` : "Old backups";
  byId("retention-error").hidden = true;
  const same = byId("retention-same");
  same.hidden = same.disabled = repo === null;
  same.textContent = `The same as other machines: ${describeRetention(shared)}`;
  let mode = keep ? "some" : "all";
  if (repo !== null && !own) mode = "default";
  byId("retention-mode").value = mode;
  const { daily, weekly, monthly } = keep || { daily: 7, weekly: 4, monthly: 6 };
  byId("retention-daily").value = daily;
  byId("retention-weekly").value = weekly;
  byId("retention-monthly").value = monthly;
  showRetentionCounts();
  byId("retention-dialog").showModal();
}

function showRetentionCounts() {
  const some = byId("retention-mode").value === "some";
  byId("retention-counts").hidden = !some;
  // Hidden fields must not keep the form from being sent.
  for (const input of byId("retention-counts").querySelectorAll("input")) input.disabled = !some;
}

byId("retention-mode").addEventListener("change", showRetentionCounts);
byId("retention-change").addEventListener("click", () => openRetentionDialog(null));
byId("retention-cancel").addEventListener("click", () => byId("retention-dialog").close());
byId("retention-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const button = event.target.querySelector("button[type=submit]");
  const mode = byId("retention-mode").value;
  const keep =
    mode === "some"
      ? {
          daily: Number(byId("retention-daily").value),
          weekly: Number(byId("retention-weekly").value),
          monthly: Number(byId("retention-monthly").value),
        }
      : null;
  const repo = retentionFor;
  const dialog = byId("retention-dialog");
  // The latest, as another administrator may have changed something else.
  const latest = () => (state.retention ? apiJson("/v1/retention") : structuredClone(NO_RULES));
  button.disabled = true;
  try {
    const rules = await latest();
    const before = JSON.stringify(rules);
    if (repo === null) rules.default = keep;
    else if (mode === "default") delete rules.repos[repo];
    else rules.repos[repo] = keep;

    const body = JSON.stringify(rules);
    const { due, snapshots } = await apiJson("/v1/retention/preview", { method: "POST", body });
    // Cancelled while the server was counting.
    if (!dialog.open) return;
    dialog.close();
    if (due > 0) {
      const confirmed = await confirmAction(
        "Delete old backups?",
        `With this, ${due} of the ${snapshots} backups on this server are old enough to be ` +
          "deleted. That happens within a day, and cannot be undone.",
      );
      if (!confirmed) return;
      if (JSON.stringify(await latest()) !== before) {
        await loadEverything();
        throw new Error("Somebody else changed the rules meanwhile. Nothing was saved; try again.");
      }
    }
    await api("/v1/retention", { method: "PUT", body });
    toast("Saved");
    await loadEverything();
  } catch (error) {
    if (dialog.open) {
      byId("retention-error").textContent = error.message;
      byId("retention-error").hidden = false;
    } else {
      toast(error.message, true);
    }
  } finally {
    button.disabled = false;
  }
});

// ---- maintenance ----------------------------------------------------------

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

byId("history-days").addEventListener("change", () => {
  graphs.days = Number(byId("history-days").value);
  loadHistory().catch((error) => toast(error.message, true));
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

  try {
    // Answers 401, which shows the sign-in form, unless a session is running.
    state.who = await apiJson("/v1/whoami");
    await loadEverything();
    showApp();
  } catch (error) {
    if (error.message !== "unauthorized") {
      showSignIn(error.message);
    }
  }
}

boot().catch((error) => toast(error.message, true));
