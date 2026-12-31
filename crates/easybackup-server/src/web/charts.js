// The graphs on the Overview tab.
//
// Drawn as SVG by hand: the page loads nothing from anywhere else. Uses the
// helpers of app.js, and like there, what comes from the server is only ever
// put on the page as text. Loaded before app.js, so nothing here runs by itself.

"use strict";

const SVG = "http://www.w3.org/2000/svg";
const CHART_HEIGHT = 200;
const MARGIN = { top: 10, right: 12, bottom: 24, left: 64 };
// A longer list belongs in the table below it.
const MAX_REPO_BARS = 8;
const MAX_FAILURES = 20;

const graphs = { days: 30, turn: 0, data: null };

// ---- numbers --------------------------------------------------------------

function sum(values) {
  return values.reduce((total, value) => total + value, 0);
}

function formatCount(value) {
  return value.toLocaleString();
}

function formatDay(date, options = { day: "numeric", month: "short" }) {
  // Without a time, it would be midnight in Greenwich.
  return new Date(`${date}T00:00`).toLocaleDateString(undefined, options);
}

/** Round steps from 0 to at least `highest`; `base` is 1024 for sizes. */
function ticksFor(highest, base) {
  let unit = 1;
  while (base === 1024 && highest / unit >= 1024) unit *= 1024;
  const wanted = Math.max(highest / unit, base === 1024 ? 0 : 1) / 4;
  let step = 10 ** Math.floor(Math.log10(wanted || 1));
  step *= [1, 2, 5, 10].find((factor) => step * factor >= wanted) || 10;
  // There is no half backup, nor half a byte.
  if (unit === 1) step = Math.max(Math.ceil(step), 1);
  const count = Math.max(Math.ceil(highest / unit / step), 1);
  return Array.from({ length: count + 1 }, (_, index) => index * step * unit);
}

function formatTick(value, base) {
  if (base !== 1024) return formatCount(value);
  return formatBytes(value).replace(".0 ", " ");
}

/** What the server's numbers of one day come to, for the graphs. */
function summarize(day) {
  const repos = Object.values(day.repos);
  const measured = repos.filter((repo) => repo.used_bytes !== undefined);
  // Only administrators get the total, in which shared data counts once.
  const known = day.used_bytes ?? (measured.length > 0 ? sum(measured.map((r) => r.used_bytes)) : null);
  return {
    date: day.date,
    backups: sum(repos.map((repo) => repo.backups)),
    incomplete: sum(repos.map((repo) => repo.incomplete)),
    failed: sum(repos.map((repo) => repo.failed)),
    uploaded: sum(repos.map((repo) => repo.uploaded_bytes)),
    used: known,
    copies: known === null ? null : sum(measured.map((repo) => repo.backup_bytes)),
  };
}

function savedShare(day) {
  if (!day || !day.copies) return null;
  return Math.max(1 - day.used / day.copies, 0);
}

function formatShare(share) {
  if (share === null) return "-";
  // Never all of it, whatever rounding says.
  return `${Math.min(Math.floor(share * 1000) / 10, 99.9).toLocaleString()}%`;
}

// ---- drawing --------------------------------------------------------------

function svg(tag, props = {}, children = []) {
  const node = document.createElementNS(SVG, tag);
  for (const [key, value] of Object.entries(props)) {
    if (key === "text") node.textContent = value;
    else node.setAttribute(key, value);
  }
  node.append(...children);
  return node;
}

/** A bar that stands on the baseline, with only its upper corners rounded. */
function barPath(x, width, top, bottom, rounded) {
  const radius = rounded ? Math.min(4, width / 2, bottom - top) : 0;
  return (
    `M${x},${bottom}V${top + radius}Q${x},${top} ${x + radius},${top}` +
    `H${x + width - radius}Q${x + width},${top} ${x + width},${top + radius}V${bottom}Z`
  );
}

function drawBars(series, days, band, y) {
  const gap = band < 6 ? 1 : 2;
  const width = Math.min(band - gap, 24);
  const marks = [];
  days.forEach((day, index) => {
    const x = MARGIN.left + band * index + (band - width) / 2;
    const parts = series.filter(({ key }) => day[key] > 0);
    let below = 0;
    parts.forEach(({ key, color }, part) => {
      const bottom = y(below) - (part > 0 ? 2 : 0);
      below += day[key];
      // However little it is, it is not nothing.
      const top = Math.min(y(below), bottom - 2);
      const d = barPath(x, width, top, bottom, part === parts.length - 1);
      marks.push(svg("path", { d, class: `fill-${color}` }));
    });
  });
  return marks;
}

function drawLines(series, days, band, y) {
  return series.flatMap(({ key, color }) => {
    const points = days
      .map((day, index) => [MARGIN.left + band * (index + 0.5), day[key]])
      .filter(([, value]) => value !== null)
      .map(([x, value]) => [x, y(value)]);
    if (points.length === 0) return [];
    const [x, last] = points.at(-1);
    return [
      svg("path", { d: `M${points.map((point) => point.join(",")).join("L")}`, class: `line line-${color}` }),
      svg("circle", { cx: x, cy: last, r: 4, class: `dot fill-${color}` }),
    ];
  });
}

function legend(series) {
  return el(
    "div",
    { class: "legend" },
    series.map(({ color, label }) =>
      el("span", {}, [el("span", { class: `swatch swatch-${color}`, "aria-hidden": "true" }), label]),
    ),
  );
}

/**
 * A graph with a value for each day. `chart` has the `series` with their key,
 * label and color, whether they are `lines` instead of bars, the `base` of its
 * numbers, and `more(day)` for further lines in the tooltip.
 */
function dayChart(chart, days) {
  const { title, series, lines = false, base = 10, more = () => [] } = chart;
  const format = base === 1024 ? formatBytes : formatCount;
  const plot = el("div", {
    class: "plot",
    tabindex: "0",
    role: "group",
    "aria-label": `${title}, for each day. Use the arrow keys to go through the days.`,
  });
  const tooltip = el("div", { class: "tooltip", role: "status", hidden: "" });
  let geometry = null;
  let current = null;

  const draw = () => {
    const width = plot.clientWidth;
    // Not on the screen yet.
    if (width === 0) return;
    const highest = Math.max(
      ...days.map((day) => {
        const values = series.map(({ key }) => day[key] ?? 0);
        return lines ? Math.max(...values) : sum(values);
      }),
    );
    const ticks = ticksFor(highest, base);
    const bottom = CHART_HEIGHT - MARGIN.bottom;
    const y = (value) => bottom - (value / ticks.at(-1)) * (bottom - MARGIN.top);
    const right = width - MARGIN.right;
    const band = (right - MARGIN.left) / days.length;
    geometry = { band, width };

    const every = Math.ceil(64 / band);
    const labels = days.flatMap((day, index) => {
      if ((days.length - 1 - index) % every !== 0) return [];
      const x = MARGIN.left + band * (index + 0.5);
      // Neither end may stick out.
      const anchor = x + 24 > width ? "end" : "middle";
      const at = anchor === "end" ? right : x;
      return [svg("text", { x: at, y: CHART_HEIGHT - 6, "text-anchor": anchor, text: formatDay(day.date) })];
    });
    const picture = svg(
      "svg",
      { width, height: CHART_HEIGHT, viewBox: `0 0 ${width} ${CHART_HEIGHT}`, "aria-hidden": "true" },
      [
        svg("rect", { class: "marker", y: MARGIN.top, height: bottom - MARGIN.top, width: 0 }),
        ...ticks.flatMap((tick, index) => [
          svg("line", { x1: MARGIN.left, x2: right, y1: y(tick), y2: y(tick), class: index ? "grid" : "axis" }),
          svg("text", { x: MARGIN.left - 8, y: y(tick) + 4, "text-anchor": "end", text: formatTick(tick, base) }),
        ]),
        ...(lines ? drawLines : drawBars)(series, days, band, y),
        ...labels,
      ],
    );
    plot.replaceChildren(picture, tooltip);
    if (current !== null) show(current);
  };

  const show = (index) => {
    if (!geometry) return;
    current = Math.min(Math.max(index, 0), days.length - 1);
    const day = days[current];
    const { band, width } = geometry;
    const marker = plot.querySelector(".marker");
    marker.setAttribute("x", MARGIN.left + band * current);
    marker.setAttribute("width", band);
    const rows = series
      .filter(({ key }) => day[key] !== null)
      .map(({ key, label, color }) =>
        el("div", { class: "tooltip-row" }, [
          el("span", { class: `swatch swatch-${color}`, "aria-hidden": "true" }),
          el("strong", { text: format(day[key]) }),
          el("span", { class: "muted", text: label }),
        ]),
      );
    tooltip.replaceChildren(
      el("div", { text: formatDay(day.date, { weekday: "short", day: "numeric", month: "long" }) }),
      ...(rows.length > 0 ? rows : [el("div", { class: "muted", text: "Not measured" })]),
      ...more(day).map((text) => el("div", { class: "muted", text })),
    );
    tooltip.hidden = false;
    // Beside the day, on the side with more room.
    const x = MARGIN.left + band * (current + 0.5);
    const left = x > width / 2 ? x - band / 2 - tooltip.offsetWidth - 8 : x + band / 2 + 8;
    tooltip.style.left = `${Math.min(Math.max(left, 0), Math.max(width - tooltip.offsetWidth, 0))}px`;
  };
  const hide = () => {
    current = null;
    tooltip.hidden = true;
    plot.querySelector(".marker")?.setAttribute("width", 0);
  };

  const follow = (event) => {
    if (!geometry) return;
    const x = event.clientX - plot.getBoundingClientRect().left - MARGIN.left;
    show(Math.floor(x / geometry.band));
  };
  plot.addEventListener("pointermove", follow);
  plot.addEventListener("pointerdown", follow);
  plot.addEventListener("pointerleave", (event) => {
    // A finger leaves whenever it is lifted, and the numbers should stay.
    if (event.pointerType === "mouse") hide();
  });
  plot.addEventListener("focus", () => {
    if (current === null) show(days.length - 1);
  });
  plot.addEventListener("blur", hide);
  plot.addEventListener("keydown", (event) => {
    const from = current ?? days.length - 1;
    const to = { ArrowLeft: from - 1, ArrowRight: from + 1, Home: 0, End: days.length - 1 }[event.key];
    if (event.key === "Escape") hide();
    if (to === undefined) return;
    event.preventDefault();
    show(to);
  });

  new ResizeObserver(draw).observe(plot);
  return el("div", {}, [series.length > 1 ? legend(series) : null, plot, dayTable(chart, days, format)]);
}

function numbersTable(headers, rows) {
  return el("details", {}, [el("summary", { text: "Show the numbers" }), table(headers, rows)]);
}

function dayTable({ series }, days, format) {
  return numbersTable(
    ["Day", ...series.map(({ label }) => label)],
    days.toReversed().map((day) =>
      el("tr", {}, [
        el("td", { text: formatDay(day.date, { dateStyle: "medium" }) }),
        ...series.map(({ key }) => el("td", { text: day[key] === null ? "-" : format(day[key]) })),
      ]),
    ),
  );
}

// ---- the cards ------------------------------------------------------------

function chartCard(title, hint, content, wide = false) {
  return el("div", { class: wide ? "card wide" : "card" }, [
    el("h2", { text: title }),
    el("p", { class: "muted hint", text: hint }),
    content,
  ]);
}

const NOTHING_MEASURED = "The server measures this a few minutes after a backup.";

function repoCard(days) {
  const title = "Storage of each repository";
  const hint =
    "What its backups take on the server's disk. Data that several repositories share counts in each.";
  const latest = days.findLast((day) =>
    Object.values(day.repos).some((repo) => repo.used_bytes !== undefined),
  );
  const repos = Object.entries(latest?.repos ?? {})
    .filter(([, repo]) => repo.used_bytes !== undefined)
    .map(([name, repo]) => ({ name, used: repo.used_bytes, copies: repo.backup_bytes }))
    .toSorted((a, b) => b.used - a.used || a.name.localeCompare(b.name));
  if (repos.length === 0) {
    return chartCard(title, hint, el("p", { class: "empty", text: NOTHING_MEASURED }));
  }
  const highest = Math.max(repos[0].used, 1);
  const bars = repos.slice(0, MAX_REPO_BARS).map(({ name, used }) => {
    const bar = el("div", { class: "bar" });
    bar.style.width = `${(used / highest) * 100}%`;
    return el("li", {}, [
      el("div", { class: "bar-label" }, [
        el("span", { class: "bar-name", text: name }),
        el("span", { text: formatBytes(used) }),
      ]),
      bar,
    ]);
  });
  const rest = repos.length - bars.length;
  return chartCard(
    title,
    hint,
    el("div", {}, [
      el("ul", { class: "bars" }, bars),
      rest > 0 ? el("p", { class: "muted", text: `And ${rest} smaller, in the numbers below.` }) : null,
      numbersTable(
        ["Repository", "On the disk", "As full copies", "Saved"],
        repos.map(({ name, used, copies }) =>
          el("tr", {}, [
            el("td", { text: name }),
            el("td", { text: formatBytes(used) }),
            el("td", { text: formatBytes(copies) }),
            el("td", { text: formatShare(savedShare({ used, copies })) }),
          ]),
        ),
      ),
    ]),
  );
}

function failuresCard(failures) {
  const latest = failures.slice(0, MAX_FAILURES);
  const more = failures.length - latest.length;
  return chartCard(
    "Failed jobs",
    more > 0 ? `The latest ${latest.length}; ${more} older ones are not shown.` : "Newest first, one line for each job and day.",
    table(
      ["Last failure", "Repository", "Job", "Times that day", "Error"],
      latest.map((failure) =>
        el("tr", {}, [
          el("td", { text: formatTime(failure.at) }),
          el("td", { text: failure.repo }),
          el("td", { text: failure.job }),
          el("td", { text: formatCount(failure.times) }),
          el("td", { class: "message", text: failure.error }),
        ]),
      ),
    ),
    true,
  );
}

function renderHistory() {
  const { data } = graphs;
  byId("history").hidden = data === null;
  if (data === null) return;
  const days = data.days.map(summarize);
  const measured = days.findLast((day) => day.used !== null);
  const failed = sum(days.map((day) => day.failed));
  const tiles = [
    ["Backups", formatCount(sum(days.map((day) => day.backups)))],
    ["Failed jobs", failed > 0 ? `⚠ ${formatCount(failed)}` : "0", failed > 0],
    ["New data", formatBytes(sum(days.map((day) => day.uploaded)))],
    ["Storage saved now", formatShare(savedShare(measured))],
  ];
  byId("history-tiles").replaceChildren(
    ...tiles.map(([label, value, bad]) =>
      el("div", { class: "stat" }, [
        el("div", { class: bad ? "value bad" : "value", text: value }),
        el("div", { class: "label", text: label }),
      ]),
    ),
  );

  const cards = [
    chartCard(
      "Backups each day",
      "A job that failed counts once a day, even if it worked later.",
      dayChart(
        {
          title: "Backups",
          series: [
            { key: "backups", label: "Finished", color: "main" },
            { key: "failed", label: "Failed jobs", color: "bad" },
          ],
          more: (day) => (day.incomplete > 0 ? [`${day.incomplete} left out unreadable files`] : []),
        },
        days,
      ),
    ),
    chartCard(
      "New data each day",
      "What machines sent, because the server did not have it yet.",
      dayChart(
        { title: "New data", base: 1024, series: [{ key: "uploaded", label: "New data", color: "main" }] },
        days,
      ),
    ),
    repoCard(data.days),
    chartCard(
      "Storage saved",
      "The space all backups take, and what they would take as full copies.",
      measured
        ? dayChart(
            {
              title: "Storage saved",
              base: 1024,
              lines: true,
              series: [
                { key: "used", label: "On the disk", color: "main" },
                { key: "copies", label: "As full copies", color: "other" },
              ],
              more: (day) => (day.copies ? [`${formatShare(savedShare(day))} saved`] : []),
            },
            days,
          )
        : el("p", { class: "empty", text: NOTHING_MEASURED }),
    ),
  ];
  if (data.failures.length > 0) cards.push(failuresCard(data.failures));
  byId("history-charts").replaceChildren(...cards);
}

/** Forgets what was shown, for when somebody else signs in. */
function clearHistory() {
  graphs.turn += 1;
  graphs.data = null;
  byId("history").hidden = true;
  byId("history-tiles").replaceChildren();
  byId("history-charts").replaceChildren();
}

async function loadHistory() {
  const turn = ++graphs.turn;
  // The old graphs stay until the new ones are there.
  byId("history").classList.add("loading");
  try {
    const data = await apiJson(`/v1/history?days=${graphs.days}`);
    if (turn !== graphs.turn) return;
    graphs.data = data;
    renderHistory();
  } finally {
    if (turn === graphs.turn) byId("history").classList.remove("loading");
  }
}
