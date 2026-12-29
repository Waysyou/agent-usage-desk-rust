"use strict";

const $ = (id) => document.getElementById(id);
const SVG_NS = "http://www.w3.org/2000/svg";

const THEMES = [
  { id: "obsidian", name: "炭黑", tag: "深色", desc: "钢蓝单色强调", bg: "#0c0d0f", card: "#141518", accent: "#5b8def", muted: "#4c5360", hint: "starlight" },
  { id: "paper", name: "纸白", tag: "浅色", desc: "暖灰底与松青", bg: "#f4f2ee", card: "#fcfbf9", accent: "#2f6f65", muted: "#b8b3a8", hint: "classic" },
  { id: "phosphor", name: "墨绿", tag: "深色", desc: "低饱和暗绿", bg: "#0c0e0d", card: "#131614", accent: "#4aa87a", muted: "#4b544e", hint: "garden" },
  { id: "cobalt", name: "石蓝", tag: "浅色", desc: "冷灰底与钴蓝", bg: "#eff1f4", card: "#ffffff", accent: "#2563eb", muted: "#b5bcc8", hint: "classic" },
  { id: "aurora", name: "青灰", tag: "深色", desc: "灰蓝低对比", bg: "#0f1115", card: "#161920", accent: "#7aa2c9", muted: "#4b5260", hint: "starlight" },
];
const THEME_MAP = Object.fromEntries(THEMES.map((t) => [t.id, t]));

const TAB = {
  overview: ["模型明细", "模型", "按基础模型合并思考档位"],
  models: ["模型明细", "模型", "点击行可筛选"],
  projects: ["项目明细", "项目", "点击行可筛选"],
  sessions: ["会话明细", "会话", "点击行可筛选"],
};
const SOURCES = { codex: "Codex", agy: "Antigravity" };
const COL = {
  day: 0, source: 1, model: 2, project: 3, session: 4, fresh: 5, cache: 6,
  write: 7, output: 8, reasoning: 9, cost: 10, unpriced: 11, calls: 12, approximate: 13, charges: 14,
};
const DONUT_COLORS = ["var(--seg-1)", "var(--seg-2)", "var(--seg-3)", "var(--seg-4)", "var(--seg-5)"];

const root = document.documentElement;
const chartColors = {};
const intFmt = new Intl.NumberFormat("en-US");
const usdFmt = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD" });
const usdFineFmt = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD", maximumFractionDigits: 9 });
const dtFmt = new Intl.DateTimeFormat("zh-CN", { dateStyle: "short", timeStyle: "short", hour12: false });

const fmtInt = (n) => intFmt.format(n);
const fmtUSD = (v) => (v > 0 && v < 0.005 ? "< $0.01" : usdFmt.format(v));
const fmtPct = (f) => (f * 100).toFixed(1) + "%";
const fmtCompact = (n) => {
  for (const [size, unit] of [[1e9, "B"], [1e6, "M"], [1e3, "K"]]) {
    if (n >= size) return (n / size).toFixed(n / size >= 100 ? 1 : 2).replace(/\.?0+$/, "") + unit;
  }
  return fmtInt(n);
};
const rowTokens = (r) => r[COL.fresh] + r[COL.cache] + r[COL.write] + r[COL.output];

const state = {
  snapshot: null,
  overrides: {},
  source: "all",
  tab: "overview",
  range: "30",
  metric: "tokens",
  showMA: true,
  session: "",
  sort: "tokens",
  reverse: true,
  page: 0,
  summaries: [],
  chart: [],
  focus: -1,
  lastScan: "",
  today: "",
  running: false,
  closed: false,
  progress: {},
  report: null,
};

function el(tag, text = "", className = "") {
  const node = document.createElement(tag);
  if (text !== "") node.textContent = text;
  if (className) node.className = className;
  return node;
}

function svgEl(tag, attrs = {}) {
  const node = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, String(v));
  return node;
}

function makeIcon(paths) {
  const svg = svgEl("svg", { viewBox: "0 0 24 24", "aria-hidden": "true" });
  for (const d of paths) svg.append(svgEl("path", { d }));
  return svg;
}

function formatDate(d) {
  return d.getFullYear() + "-" + String(d.getMonth() + 1).padStart(2, "0") + "-" + String(d.getDate()).padStart(2, "0");
}

function dayDate(key) {
  const [y, m, d] = key.split("-").map(Number);
  return new Date(y, m - 1, d, 12);
}

function shifted(date, offset) {
  const d = dayDate(date);
  d.setDate(d.getDate() + offset);
  return formatDate(d);
}

function projectName(path) {
  return path.split(/[\\/]/).filter(Boolean).at(-1) || path;
}

function sessionName(id) {
  return state.snapshot?.titles?.[id] || "会话 " + id.split(":").slice(1).join(":").slice(0, 8);
}

function emptySummary() {
  return {
    tokens: 0, fresh: 0, cache: 0, write: 0, output: 0, reasoning: 0,
    cost: 0, unpriced: 0, calls: 0, approximate: 0, latest: "",
    sources: new Set(), projects: new Set(), models: new Set(),
  };
}

function addRow(sum, row) {
  sum.tokens += rowTokens(row);
  sum.fresh += row[COL.fresh];
  sum.cache += row[COL.cache];
  sum.write += row[COL.write];
  sum.output += row[COL.output];
  sum.reasoning += row[COL.reasoning];
  sum.cost += row[COL.cost];
  sum.unpriced += row[COL.unpriced];
  sum.calls += row[COL.calls];
  sum.approximate += row[COL.approximate];
  if (row[COL.day] > sum.latest) sum.latest = row[COL.day];
  sum.sources.add(row[COL.source]);
  sum.projects.add(row[COL.project]);
  sum.models.add(row[COL.model]);
}

function costLabel(sum) {
  if (sum.tokens === 0 || sum.unpriced === sum.tokens) return "—";
  return fmtUSD(sum.cost) + (sum.unpriced > 0 ? " *" : "");
}

function setOptions(select, entries, placeholder) {
  const cur = select.value;
  select.replaceChildren(
    new Option(placeholder, ""),
    ...entries.map(([v, label]) => {
      const opt = new Option(label, v);
      opt.title = v;
      return opt;
    }),
  );
  if (entries.some(([v]) => v === cur)) select.value = cur;
}

function windowDates(rows, end) {
  if (state.range === "custom") return [$("from").value || "2000-01-01", $("to").value || end];
  if (state.range === "today") return [end, end];
  if (state.range === "yesterday") {
    const y = shifted(end, -1);
    return [y, y];
  }
  if (state.range === "week") return [shifted(end, -((dayDate(end).getDay() + 6) % 7)), end];
  if (state.range !== "all") return [shifted(end, 1 - Number(state.range)), end];
  if (!rows.length) return [end, end];
  let min = rows[0][COL.day], max = min;
  for (const r of rows) {
    if (r[COL.day] < min) min = r[COL.day];
    if (r[COL.day] > max) max = r[COL.day];
  }
  return [min, max];
}

function dimensionCol() {
  if (state.tab === "projects") return COL.project;
  if (state.tab === "sessions") return COL.session;
  return COL.model;
}

function syncControls() {
  $("custom-dates").hidden = state.range !== "custom";
  const all = state.snapshot?.rows || [];
  const scoped = all.filter((r) => state.source === "all" || r[COL.source] === state.source);
  const models = [...new Set(scoped.map((r) => r[COL.model]))].sort();
  const projects = [...new Set(scoped.map((r) => r[COL.project]))].sort();
  setOptions($("model-filter"), models.map((m) => [m, m]), "全部模型");
  setOptions($("project-filter"), projects.map((p) => [p, projectName(p)]), "全部项目");

  const sessBtn = $("session-filter");
  sessBtn.hidden = !state.session;
  sessBtn.replaceChildren();
  if (state.session) {
    sessBtn.append(makeIcon(["M18 6L6 18", "M6 6l12 12"]), el("span", sessionName(state.session).slice(0, 26)));
  }

  for (const btn of document.querySelectorAll("[data-tab]")) {
    const active = btn.dataset.tab === state.tab;
    btn.classList.toggle("active", active);
    btn.setAttribute("aria-current", active ? "page" : "false");
  }
  for (const btn of document.querySelectorAll("[data-source]")) {
    const active = btn.dataset.source === state.source;
    btn.classList.toggle("active", active);
    btn.setAttribute("aria-pressed", String(active));
  }
  for (const btn of document.querySelectorAll("[data-range]")) {
    btn.classList.toggle("active", btn.dataset.range === state.range);
  }
  for (const btn of document.querySelectorAll("[data-metric]")) {
    const active = btn.dataset.metric === state.metric;
    btn.classList.toggle("active", active);
    btn.setAttribute("aria-pressed", String(active));
  }
  $("ma-toggle").setAttribute("aria-pressed", String(state.showMA));
  $("legend-ma").hidden = !state.showMA;
}

function render() {
  syncControls();
  const [tableTitle, noun, subtitle] = TAB[state.tab];
  $("table-title").textContent = tableTitle;
  $("table-subtitle").textContent = subtitle;
  $("entity-head").textContent = noun;
  $("search").placeholder = "搜索" + noun;

  const all = state.snapshot?.rows || [];
  const mf = $("model-filter").value;
  const pf = $("project-filter").value;
  const dimRows = all.filter((r) =>
    (state.source === "all" || r[COL.source] === state.source)
    && (!mf || r[COL.model] === mf)
    && (!pf || r[COL.project] === pf)
    && (!state.session || r[COL.session] === state.session)
  );
  state.today = formatDate(new Date());
  const [start, end] = windowDates(dimRows, state.today);
  const rows = dimRows.filter((r) => r[COL.day] >= start && r[COL.day] <= end);

  const totals = emptySummary();
  const platforms = { codex: emptySummary(), agy: emptySummary() };
  const modelTotals = new Map();
  const dates = new Set();
  const sessions = new Set();
  const missingModels = new Set();
  const groups = new Map();
  const dim = dimensionCol();

  for (const r of rows) {
    addRow(totals, r);
    addRow(platforms[r[COL.source]], r);
    modelTotals.set(r[COL.model], (modelTotals.get(r[COL.model]) || 0) + rowTokens(r));
    if (r[COL.unpriced] > 0) missingModels.add(r[COL.model]);
    dates.add(r[COL.day]);
    sessions.add(r[COL.session]);
    const k = r[dim];
    if (!groups.has(k)) groups.set(k, { id: k, ...emptySummary() });
    addRow(groups.get(k), r);
  }
  state.report = { rows, totals, platforms, start, end };

  renderKPIs(totals, sessions, dates);
  renderDistribution(platforms, modelTotals, totals);
  renderHealth();
  renderNotice(totals, start, end, missingModels);

  for (const id of Object.keys(SOURCES)) {
    $("legend-" + id).hidden = state.source !== "all" && state.source !== id;
  }
  $("trend-heading").textContent = state.metric === "cost" ? "每日费用" : "每日用量";
  $("chart-caption").textContent = start <= end
    ? start + " – " + end + (state.metric === "cost" ? " · 已定价部分" : "")
    : "日期无效";
  prepareChart(rows, start, end);

  for (const item of groups.values()) {
    item.name = dim === COL.session ? sessionName(item.id) : dim === COL.project ? projectName(item.id) : item.id;
  }
  state.summaries = [...groups.values()];
  renderTable();
}

function renderKPIs(totals, sessions, dates) {
  const ready = !!state.snapshot;
  $("total-tokens").textContent = ready ? fmtCompact(totals.tokens) : "—";
  $("tokens-info").textContent = totals.tokens ? fmtInt(totals.tokens) : "—";

  const segs = $("token-stack").children;
  const denom = totals.tokens || 1;
  segs[0].style.width = ((totals.fresh / denom) * 100).toFixed(2) + "%";
  segs[1].style.width = ((totals.cache / denom) * 100).toFixed(2) + "%";
  segs[2].style.width = ((totals.write / denom) * 100).toFixed(2) + "%";
  segs[3].style.width = ((totals.output / denom) * 100).toFixed(2) + "%";

  $("leg-fresh").textContent = ready ? fmtCompact(totals.fresh) : "—";
  $("leg-cache").textContent = ready ? fmtCompact(totals.cache) : "—";
  $("leg-write").textContent = ready ? fmtCompact(totals.write) : "—";
  $("leg-output").textContent = ready ? fmtCompact(totals.output) : "—";

  const costBtn = $("total-cost");
  costBtn.textContent = costLabel(totals);
  costBtn.disabled = !totals.tokens;
  const cov = totals.tokens ? (totals.tokens - totals.unpriced) / totals.tokens : 0;
  $("coverage-bar").style.width = (cov * 100).toFixed(1) + "%";
  $("coverage").textContent = totals.tokens
    ? "覆盖 " + fmtPct(cov) + (totals.unpriced ? " · 缺价 " + fmtCompact(totals.unpriced) : "")
    : "无记录";

  const input = totals.fresh + totals.cache + totals.write;
  const rate = input ? totals.cache / input : 0;
  $("cache-rate").textContent = input ? fmtPct(rate) : "—";
  $("cache-info").textContent = input ? fmtCompact(totals.cache) + " / " + fmtCompact(input) : "—";
  const circ = 2 * Math.PI * 25;
  $("cache-ring").setAttribute("stroke-dashoffset", String(circ * (1 - rate)));

  $("sessions-count").textContent = ready ? fmtInt(sessions.size) : "—";
  $("calls-count").textContent = totals.calls ? fmtInt(totals.calls) + " calls" : "—";
  $("days-count").textContent = ready ? dates.size + " 天" : "—";
  $("avg-session").textContent = sessions.size ? "avg " + fmtCompact(Math.round(totals.tokens / sessions.size)) : "";

  const checked = state.snapshot?.pricing?.checkedAt;
  const ovCount = Object.keys(state.overrides || {}).length;
  $("pricing-checked").textContent = checked
    ? "pricing " + checked + (ovCount ? " · " + ovCount + " override" : "")
    : "";
}

function renderDistribution(platforms, modelTotals, totals) {
  const showModels = state.source !== "all";
  let entries;
  if (showModels) {
    $("dist-title").textContent = "模型分布";
    $("dist-sub").textContent = SOURCES[state.source];
    const sorted = [...modelTotals.entries()].sort((a, b) => b[1] - a[1]);
    entries = sorted.slice(0, 4).map(([name, val], i) => ({ name, val, color: DONUT_COLORS[i] }));
    const rest = sorted.slice(4).reduce((acc, [, v]) => acc + v, 0);
    if (rest > 0) entries.push({ name: "其他", val: rest, color: DONUT_COLORS[4] });
  } else {
    $("dist-title").textContent = "来源分布";
    $("dist-sub").textContent = "按总 Token";
    entries = [
      { name: "Codex", val: platforms.codex.tokens, color: "var(--series-1)" },
      { name: "Antigravity", val: platforms.agy.tokens, color: "var(--series-2)" },
    ];
  }

  const svg = $("donut-svg");
  const list = $("source-composition");
  svg.replaceChildren();
  const radius = 50;
  const circ = 2 * Math.PI * radius;
  const sum = totals.tokens || 0;
  svg.append(svgEl("circle", { cx: 60, cy: 60, r: radius, stroke: "var(--surface-2)" }));

  let offset = 0;
  const rows = [];
  for (const item of entries) {
    const frac = sum ? item.val / sum : 0;
    if (frac > 0) {
      const dash = frac * circ;
      svg.append(svgEl("circle", {
        cx: 60, cy: 60, r: radius,
        stroke: item.color,
        "stroke-dasharray": `${Math.max(0, dash - 2)} ${circ}`,
        "stroke-dashoffset": String(-offset),
      }));
      offset += dash;
    }
    const row = el("div", "", "dist-row");
    const head = el("div", "", "dist-row-head");
    const nameWrap = el("span", "", "dist-name");
    const dot = el("i", "", "swatch");
    dot.style.background = item.color;
    nameWrap.append(dot, el("span", item.name));
    nameWrap.title = item.name;
    const val = el("span", "", "dist-val");
    val.append(el("strong", fmtCompact(item.val)), el("small", fmtPct(frac)));
    head.append(nameWrap, val);
    const track = el("div", "", "dist-track");
    const fill = el("i");
    fill.style.width = (frac * 100).toFixed(1) + "%";
    fill.style.background = item.color;
    track.append(fill);
    row.append(head, track);
    rows.push(row);
  }
  list.replaceChildren(...rows);
  $("donut-value").textContent = sum ? fmtCompact(sum) : "—";
  $("donut-label").textContent = showModels ? SOURCES[state.source] : "总 Token";
}

function renderHealth() {
  const attempt = state.progress?.error ? state.progress.sources : null;
  const items = [];
  for (const [id, name] of Object.entries(SOURCES)) {
    const scan = attempt?.[id] || state.snapshot?.sources?.[id];
    const card = el("div", "", "health-item");
    const top = el("div", "", "health-top");
    top.append(el("strong", name));
    let badge = "—";
    let cls = "health-count";
    let meta = "待扫描";
    if (scan) {
      if (scan.state === "missing") {
        badge = "缺目录";
        cls += " warn";
        meta = "—";
      } else if (scan.state === "unreadable") {
        badge = "不可读";
        cls += " warn";
        meta = "权限受限";
      } else {
        badge = scan.errors ? `${scan.errors} err` : `${scan.read}/${scan.files}`;
        if (scan.errors) cls += " warn";
        meta = scan.scannedAt ? dtFmt.format(new Date(scan.scannedAt)) : "—";
        if (scan.retained) meta += ` · 沿用 ${scan.retained}`;
      }
    }
    top.append(el("span", badge, cls));
    card.append(top, el("span", meta, "health-meta"));
    items.push(card);
  }
  $("source-health").replaceChildren(...items);
}

function renderNotice(totals, start, end, missingModels) {
  const msgs = [];
  if (start > end) msgs.push("起始日期晚于结束日期");
  const names = [...missingModels].sort();
  if (totals.unpriced > 0) {
    const extra = names.length > 3 ? " 等 " + names.length + " 项" : "";
    msgs.push("缺价：" + fmtCompact(totals.unpriced) + " tokens（" + names.slice(0, 3).join(", ") + extra + "）");
  }
  if (totals.approximate > 0) {
    msgs.push("约 " + fmtCompact(totals.approximate) + " tokens 使用文件时间");
  }
  $("notice-text").textContent = msgs.join(" · ");
  $("notice").hidden = msgs.length === 0;
}

function summaryList() {
  const q = $("search").value.toLocaleLowerCase().trim();
  return state.summaries
    .filter((item) => !q || [item.name, item.id, ...item.projects, ...item.models].some((v) => v.toLocaleLowerCase().includes(q)))
    .sort((a, b) => {
      const k = state.sort;
      const cmp = k === "latest" ? a.latest.localeCompare(b.latest) : a[k] - b[k];
      return cmp * (state.reverse ? -1 : 1) || a.name.localeCompare(b.name);
    });
}

function renderTable() {
  const items = summaryList();
  const pageSize = 15;
  const pages = Math.max(1, Math.ceil(items.length / pageSize));
  state.page = Math.max(0, Math.min(pages - 1, state.page));
  $("table-count").textContent = items.length + " 条";
  $("page-number").textContent = (state.page + 1) + " / " + pages;
  $("prev").disabled = state.page === 0;
  $("next").disabled = state.page + 1 >= pages;
  $("export").disabled = items.length === 0;

  for (const btn of document.querySelectorAll("button[data-sort]")) {
    const active = btn.dataset.sort === state.sort;
    btn.parentElement.setAttribute("aria-sort", active ? (state.reverse ? "descending" : "ascending") : "none");
  }

  const body = $("table-body");
  body.replaceChildren();
  if (!items.length) {
    const tr = el("tr");
    const td = el("td", state.running && !state.snapshot ? "索引建立中…" : "无匹配记录", "empty-cell");
    td.colSpan = 7;
    tr.append(td);
    body.append(tr);
    return;
  }

  const maxTokens = items.reduce((m, it) => Math.max(m, it.tokens), 1);
  const frag = document.createDocumentFragment();
  for (const item of items.slice(state.page * pageSize, (state.page + 1) * pageSize)) {
    const tr = el("tr");
    const tdEntity = el("td");
    const wrap = el("div", "", "entity-cell");
    const btn = el("button", item.name, "entity-btn");
    btn.type = "button";
    btn.title = state.tab === "projects" ? item.id : item.name;
    btn.addEventListener("click", () => {
      if (state.tab === "projects") $("project-filter").value = item.id;
      else if (state.tab === "sessions") state.session = item.id;
      else $("model-filter").value = item.id;
      $("search").value = "";
      state.page = 0;
      render();
    });
    const srcText = [...item.sources].map((s) => SOURCES[s]).join(" / ");
    const subText = state.tab === "sessions"
      ? [srcText, [...item.projects].map(projectName).join(" / "), [...item.models].join(", ")].join(" · ")
      : `${srcText} · ${fmtInt(item.calls)} calls`;
    const sub = el("span", subText, "entity-sub");
    sub.title = subText;
    wrap.append(btn, sub);
    tdEntity.append(wrap);
    tr.append(tdEntity);

    const tdTok = el("td", "", "num");
    const tokWrap = el("div", "", "tok-wrap");
    tokWrap.append(el("span", fmtInt(item.tokens)));
    const bar = el("div", "", "row-bar");
    const fill = el("i");
    fill.style.width = Math.max(2, (item.tokens / maxTokens) * 100).toFixed(1) + "%";
    bar.append(fill);
    tokWrap.append(bar);
    tdTok.append(tokWrap);
    tr.append(tdTok);

    const tdFresh = el("td", fmtInt(item.fresh), "num");
    const tdCache = el("td", fmtInt(item.cache), "num");
    if (item.write) tdCache.title = "缓存写 " + fmtInt(item.write);
    const tdOut = el("td", fmtInt(item.output), "num");
    if (item.reasoning) tdOut.title = "推理 " + fmtInt(item.reasoning);
    tr.append(tdFresh, tdCache, tdOut);

    const tdCost = el("td", "", "num");
    const costBtn = el("button", costLabel(item), "cost-link" + (item.unpriced ? " partial" : ""));
    costBtn.type = "button";
    costBtn.setAttribute("aria-haspopup", "dialog");
    costBtn.setAttribute("aria-controls", "cost-dialog");
    if (item.unpriced) costBtn.title = "缺价 " + fmtInt(item.unpriced);
    costBtn.addEventListener("click", () => openCost(costBtn, item));
    tdCost.append(costBtn);
    tr.append(tdCost, el("td", item.latest, "num"));

    frag.append(tr);
  }
  body.append(frag);
}

/* Refined Telemetry Canvas Chart */
function prepareChart(rows, start, end) {
  state.focus = -1;
  $("chart-tip").hidden = true;
  state.chart = [];
  if (start > end) return drawChart();
  const span = Math.round((dayDate(end) - dayDate(start)) / 86400000);
  if (span > 36500) return drawChart();
  const weekly = span > 170;
  const bucket = (d) => (weekly ? shifted(d, -((dayDate(d).getDay() + 6) % 7)) : d);
  const step = weekly ? 7 : 1;
  const map = new Map();
  for (let d = bucket(start); d <= end; d = shifted(d, step)) {
    map.set(d, { date: d, codex: emptySummary(), agy: emptySummary() });
  }
  for (const r of rows) {
    const b = bucket(r[COL.day]);
    if (map.has(b)) addRow(map.get(b)[r[COL.source]], r);
  }
  state.chart = [...map.values()];
  if (weekly) {
    $("trend-heading").textContent = state.metric === "cost" ? "每周费用" : "每周用量";
    $("chart-caption").textContent += " · 周一分组";
  }
  drawChart();
}

function chartBounds(w, h) {
  return { top: 16, left: 54, bottom: h - 26, right: w - 12 };
}

function drawSmoothCurve(ctx, pts) {
  if (pts.length < 2) return;
  ctx.moveTo(pts[0].x, pts[0].y);
  for (let i = 1; i < pts.length - 1; i++) {
    const xc = (pts[i].x + pts[i + 1].x) / 2;
    const yc = (pts[i].y + pts[i + 1].y) / 2;
    ctx.quadraticCurveTo(pts[i].x, pts[i].y, xc, yc);
  }
  const last = pts[pts.length - 1];
  ctx.lineTo(last.x, last.y);
}

function drawChart() {
  const canvas = $("chart");
  const { width, height } = canvas.getBoundingClientRect();
  if (width < 100 || height < 80) return;
  const dpr = window.devicePixelRatio || 1;
  const pw = Math.round(width * dpr);
  const ph = Math.round(height * dpr);
  if (canvas.width !== pw) canvas.width = pw;
  if (canvas.height !== ph) canvas.height = ph;

  const ctx = canvas.getContext("2d");
  ctx.setTransform(pw / width, 0, 0, ph / height, 0, 0);
  ctx.clearRect(0, 0, width, height);

  const series = state.chart;
  const field = state.metric;
  const sums = series.map((pt) => pt.codex[field] + pt.agy[field]);
  const maxVal = Math.max(0, ...sums);
  const monoFont = getComputedStyle(root).getPropertyValue("--font-mono").trim() || "Consolas, monospace";

  if (!maxVal) {
    ctx.fillStyle = chartColors["chart-axis"] || "#767d88";
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.font = "12px " + monoFont;
    ctx.fillText(
      state.running && !state.snapshot ? "扫描中…" : field === "cost" ? "无可绘制费用" : "无数据",
      width / 2,
      height / 2,
    );
    return;
  }

  const mag = 10 ** Math.floor(Math.log10(maxVal / 4));
  const step = [1, 1.25, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10].map((k) => k * mag).find((t) => t * 4 >= maxVal);
  const { top, left, bottom, right } = chartBounds(width, height);
  const span = right - left;
  const stride = span / series.length;
  const y = (v) => bottom - (v / (4 * step)) * (bottom - top);
  const phys = ph / height;

  // Hairline horizontal dashed gridlines
  ctx.font = "10.5px " + monoFont;
  ctx.textBaseline = "middle";
  ctx.textAlign = "right";
  for (let i = 0; i <= 4; i++) {
    const val = step * i;
    const py = Math.round(y(val) * phys) / phys;
    ctx.save();
    ctx.strokeStyle = chartColors[i === 0 ? "chart-base" : "chart-grid"];
    ctx.lineWidth = 1 / phys;
    if (i > 0) ctx.setLineDash([3, 4]);
    ctx.beginPath();
    ctx.moveTo(left, py);
    ctx.lineTo(right, py);
    ctx.stroke();
    ctx.restore();
    ctx.fillStyle = chartColors["chart-axis"];
    ctx.fillText(field === "cost" ? "$" + Number(val.toPrecision(3)) : fmtCompact(Math.round(val)), left - 10, py);
  }

  // Hover band + hairline crosshair
  if (state.focus >= 0 && state.focus < series.length) {
    const fx = left + state.focus * stride;
    ctx.fillStyle = chartColors["chart-focus"];
    ctx.fillRect(fx, top, stride, bottom - top);
    ctx.save();
    ctx.strokeStyle = chartColors["chart-crosshair"];
    ctx.lineWidth = 1 / phys;
    ctx.setLineDash([2, 3]);
    ctx.beginPath();
    ctx.moveTo(fx + stride * 0.5, top);
    ctx.lineTo(fx + stride * 0.5, bottom);
    ctx.stroke();
    ctx.restore();
  }

  // Slender stacked bars with crisp subtle separation
  const maxLabels = Math.max(2, Math.min(series.length, Math.floor(span / 76)));
  const labeled = new Set(Array.from({ length: maxLabels }, (_, i) => Math.round((i * (series.length - 1)) / (maxLabels - 1))));
  const barW = Math.min(14, Math.max(2, stride * 0.52));

  ctx.textAlign = "center";
  for (let i = 0; i < series.length; i++) {
    const cx = left + (i + 0.5) * stride;
    let acc = 0;
    const active = Object.keys(SOURCES).filter((id) => series[i][id][field] > 0);
    const dimmed = state.focus >= 0 && state.focus !== i;
    active.forEach((id, idx) => {
      const v = series[i][id][field];
      const segGap = idx > 0 ? 1.5 : 0;
      const bh = Math.max(1.5, y(acc) - y(acc + v) - segGap);
      const topY = y(acc + v);
      const rad = idx === active.length - 1 ? Math.min(2, barW / 2, bh / 2) : 0;
      ctx.save();
      ctx.globalAlpha = dimmed ? 0.42 : 1;
      ctx.fillStyle = chartColors[id === "codex" ? "series-1" : "series-2"];
      ctx.beginPath();
      ctx.roundRect(cx - barW / 2, topY, barW, bh, [rad, rad, 0, 0]);
      ctx.fill();
      ctx.restore();
      acc += v;
    });
    if (labeled.has(i)) {
      ctx.fillStyle = chartColors["chart-axis"];
      ctx.fillText(series[i].date.slice(5), Math.max(left + 16, Math.min(right - 16, cx)), bottom + 15);
    }
  }

  // Smooth hairline moving-average curve + whisper area fill
  if (state.showMA && series.length >= 3) {
    const win = Math.min(7, Math.max(3, Math.floor(series.length / 4)));
    const pts = [];
    for (let i = 0; i < series.length; i++) {
      let s = 0, cnt = 0;
      for (let j = Math.max(0, i - win + 1); j <= i; j++) {
        s += sums[j];
        cnt++;
      }
      pts.push({ x: left + (i + 0.5) * stride, y: y(s / cnt) });
    }
    ctx.save();
    ctx.beginPath();
    drawSmoothCurve(ctx, pts);
    ctx.lineTo(pts[pts.length - 1].x, bottom);
    ctx.lineTo(pts[0].x, bottom);
    ctx.closePath();
    const grad = ctx.createLinearGradient(0, top, 0, bottom);
    grad.addColorStop(0, chartColors["chart-area"]);
    grad.addColorStop(1, "rgba(0,0,0,0)");
    ctx.fillStyle = grad;
    ctx.fill();
    ctx.restore();

    ctx.save();
    ctx.strokeStyle = chartColors["chart-ma"];
    ctx.lineWidth = 1.4;
    ctx.globalAlpha = 0.72;
    ctx.beginPath();
    drawSmoothCurve(ctx, pts);
    ctx.stroke();
    ctx.restore();

    if (state.focus >= 0 && state.focus < pts.length) {
      const fp = pts[state.focus];
      ctx.save();
      ctx.fillStyle = chartColors["surface"] || "#141518";
      ctx.strokeStyle = chartColors["chart-ma"];
      ctx.lineWidth = 1.5;
      ctx.beginPath();
      ctx.arc(fp.x, fp.y, 3, 0, Math.PI * 2);
      ctx.fill();
      ctx.stroke();
      ctx.restore();
    }
  }
}

function focusChart(index) {
  const pt = state.chart[index];
  if (!pt) return;
  state.focus = index;
  drawChart();
  const width = $("chart").getBoundingClientRect().width;
  const { left, right } = chartBounds(width, 0);
  const cx = left + ((index + 0.5) * (right - left)) / state.chart.length;
  const lines = [pt.date];
  for (const [id, name] of Object.entries(SOURCES)) {
    if (state.source !== "all" && state.source !== id) continue;
    lines.push(name.padEnd(12, " ") + (state.metric === "tokens" ? fmtInt(pt[id].tokens) : costLabel(pt[id])));
  }
  const tip = $("chart-tip");
  tip.textContent = lines.join("\n");
  tip.hidden = false;
  tip.style.left = Math.max(4, Math.min(width - tip.offsetWidth - 4, cx + 14)) + "px";
}

function clearChartFocus() {
  state.focus = -1;
  $("chart-tip").hidden = true;
  drawChart();
}

/* Cost Breakdown Modal */
function buildCostGroups(rows, plans) {
  const map = new Map();
  for (const row of rows) {
    for (const [pid, ...counts] of row[COL.charges]) {
      const k = row[COL.source] + ":" + pid;
      if (!map.has(k)) map.set(k, { plan: plans[pid], source: row[COL.source], amounts: [0, 0, 0, 0] });
      const g = map.get(k);
      counts.forEach((c, i) => { g.amounts[i] += c; });
    }
  }
  for (const g of map.values()) {
    g.cost = 0;
    g.priced = 0;
    g.unpriced = 0;
    g.plan.rates.forEach((r, i) => {
      if (r === null) g.unpriced += g.amounts[i];
      else {
        g.priced += g.amounts[i];
        g.cost += (g.amounts[i] * r) / 1e6;
      }
    });
  }
  return [...map.values()].sort((a, b) => b.cost - a.cost || b.unpriced - a.unpriced);
}

let costOpener = null;
function openCost(opener, item) {
  const { rows, totals, start, end } = state.report;
  const scope = item || totals;
  const selected = item ? rows.filter((r) => r[dimensionCol()] === item.id) : rows;
  const pricing = state.snapshot.pricing;
  const period = start === end ? start : start + " – " + end;
  $("cost-scope").textContent = [item?.name || "全部", SOURCES[state.source] || "Codex / Antigravity", period].join(" · ");
  $("cost-amount").textContent = scope.unpriced === scope.tokens ? "—" : usdFineFmt.format(scope.cost);
  $("cost-priced").textContent = fmtInt(scope.tokens - scope.unpriced);
  $("cost-unpriced").textContent = fmtInt(scope.unpriced);
  $("cost-note").textContent = pricing
    ? "按标准 API 文本单价折算 · 核对日期：" + pricing.checkedAt
    : "索引建立中";

  const groups = pricing ? buildCostGroups(selected, pricing.plans) : [];
  const nodes = groups.map((g, idx) => {
    const details = el("details", "", "rate-card");
    if (idx === 0) details.open = true;
    const summary = el("summary");
    const left = el("span", "", "rate-title");
    const name = g.plan.model || g.plan.recordedModel;
    left.append(el("strong", name));
    const subParts = [SOURCES[g.source]];
    if (g.plan.model && g.plan.recordedModel !== name) subParts.push(g.plan.recordedModel);
    if (g.plan.threshold) subParts.push(g.plan.longContext ? "长上下文" : "标准上下文");
    left.append(el("small", subParts.join(" · ")));

    const right = el("span", "", "rate-sum");
    right.append(el("strong", g.priced ? usdFineFmt.format(g.cost) : "—", "mono"));
    if (g.unpriced) right.append(el("small", "缺价 " + fmtInt(g.unpriced)));
    summary.append(left, right);

    const table = el("table", "", "rate-table");
    const hr = table.createTHead().insertRow();
    for (const [i, colName] of ["类型", "Token", "单价 / 1M", "小计 USD"].entries()) {
      const th = el("th", colName, i ? "num" : "");
      th.scope = "col";
      hr.append(th);
    }
    const tb = table.createTBody();
    for (const [i, label] of ["新输入", "缓存读", "缓存写", "输出（含推理）"].entries()) {
      const rate = g.plan.rates[i];
      const tr = tb.insertRow();
      tr.append(
        el("td", label),
        el("td", fmtInt(g.amounts[i]), "num"),
        el("td", rate === null ? "—" : usdFineFmt.format(rate), "num"),
        el("td", rate === null ? (g.amounts[i] ? "缺价" : "—") : usdFineFmt.format((g.amounts[i] * rate) / 1e6), "num"),
      );
    }

    const meta = el("div", "", "rate-meta");
    if (g.plan.effectiveFrom) meta.append(el("span", g.plan.effectiveFrom + " 起", "tag-sm"));
    else if (g.plan.effectiveBefore) meta.append(el("span", g.plan.effectiveBefore + " 前", "tag-sm"));
    if (g.plan.threshold) meta.append(el("span", (g.plan.longContext ? "> " : "≤ ") + fmtInt(g.plan.threshold), "tag-sm"));
    if (!g.plan.model) {
      meta.append(el("span", "未匹配单价"));
    } else {
      const prov = name.startsWith("gemini-") ? "google" : name.startsWith("claude-") ? "anthropic" : "openai";
      const link = el("a", "");
      link.href = pricing.sources[prov];
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      link.append(el("span", "官方定价"), makeIcon(["M7 17L17 7", "M9 7h8v8"]));
      meta.append(link);
    }
    details.append(summary, table, meta);
    return details;
  });

  $("cost-rates").replaceChildren(...nodes);
  costOpener = opener;
  $("cost-dialog").showModal();
}

/* Themes */
let themeSave = Promise.resolve();
function buildThemeGrid() {
  const grid = $("theme-grid");
  const cards = THEMES.map((t) => {
    const btn = el("button", "", "theme-card");
    btn.type = "button";
    btn.dataset.themeChoice = t.id;

    const pv = el("div", "", "theme-preview");
    pv.style.background = t.bg;
    const top = el("div", "", "pv-top");
    const bar = el("div", "", "pv-bar");
    bar.style.background = t.card;
    const dot = el("div", "", "pv-dot");
    dot.style.background = t.accent;
    top.append(bar, dot);

    const kpis = el("div", "", "pv-cards");
    for (let i = 0; i < 2; i++) {
      const c = el("div", "", "pv-card");
      c.style.background = t.card;
      kpis.append(c);
    }

    const ch = el("div", "", "pv-chart");
    ch.style.background = t.card;
    [34, 62, 48, 86, 68, 100, 56].forEach((h, i) => {
      const b = el("i");
      b.style.height = h + "%";
      b.style.background = i % 3 === 0 ? t.muted : t.accent;
      ch.append(b);
    });

    pv.append(top, kpis, ch);
    const meta = el("div", "", "theme-meta");
    meta.append(el("strong", t.name), el("span", t.tag, "theme-tag"));
    btn.append(pv, meta, el("span", t.desc, "theme-desc"));

    btn.addEventListener("click", () => {
      applyTheme(t.id);
      $("theme-dialog").close();
      $("appearance-status").textContent = "";
      themeSave = themeSave
        .then(() => request("theme/" + t.id, "POST"))
        .catch(() => { $("appearance-status").textContent = "未能保存至本地。"; });
    });
    return btn;
  });
  grid.replaceChildren(...cards);
}

function applyTheme(id) {
  const theme = THEME_MAP[id] || THEMES[0];
  root.dataset.theme = theme.id;
  $("theme-current").textContent = theme.name;
  for (const btn of document.querySelectorAll("[data-theme-choice]")) {
    btn.setAttribute("aria-pressed", String(btn.dataset.themeChoice === theme.id));
  }
  const style = getComputedStyle(root);
  for (const key of [
    "surface", "series-1", "series-2", "chart-axis", "chart-crosshair",
    "chart-focus", "chart-grid", "chart-base", "chart-ma", "chart-area",
  ]) {
    chartColors[key] = style.getPropertyValue("--" + key).trim();
  }
  const metaColor = document.querySelector('meta[name="theme-color"]');
  if (metaColor) metaColor.setAttribute("content", theme.bg);
  window.chrome?.webview?.postMessage("theme:" + theme.hint);
  drawChart();
}

/* Pricing Overrides */
async function loadOverrides() {
  try {
    const res = await request("pricing/overrides");
    state.overrides = res.overrides || {};
  } catch {
    state.overrides = {};
  }
  renderOverrideList();
}

function renderOverrideList() {
  const wrap = $("override-list");
  const entries = Object.entries(state.overrides || {}).sort((a, b) => a[0].localeCompare(b[0]));
  if (!entries.length) {
    wrap.replaceChildren(el("div", "无覆盖规则", "modal-note"));
    return;
  }
  wrap.replaceChildren(...entries.map(([model, entry]) => {
    const row = el("div", "", "override-row");
    const r = entry.rates || [];
    const desc = r.map((v) => (v === null || v === undefined ? "—" : "$" + v)).join(" / ");
    row.append(el("code", model), el("span", desc, "mono"));
    const del = el("button", "删除", "ghost-btn");
    del.type = "button";
    del.addEventListener("click", async () => {
      try {
        await request("pricing/overrides", "POST", { model, rates: null });
        $("pricing-status").textContent = "已删除 " + model;
        await loadOverrides();
        await loadData();
      } catch {
        $("pricing-status").textContent = "删除失败";
      }
    });
    row.append(del);
    return row;
  }));
}

/* CSV Export */
function exportCSV() {
  const label = TAB[state.tab][1];
  const header = [
    label, "来源", "总 Token", "新输入", "缓存读", "缓存写",
    "输出（含推理）", "推理", "USD（已定价）", "缺价 Token", "调用次数", "最近活动",
  ];
  const q = (v) => {
    const raw = String(v);
    const safe = typeof v === "string" && /^[=+\-@\t\r\n]/.test(raw) ? "'" + raw : raw;
    return '"' + safe.replaceAll('"', '""') + '"';
  };
  const lines = [
    header,
    ...summaryList().map((it) => [
      it.name, [...it.sources].map((s) => SOURCES[s]).join(" / "),
      it.tokens, it.fresh, it.cache, it.write, it.output, it.reasoning,
      it.unpriced === it.tokens ? "" : it.cost.toFixed(6), it.unpriced, it.calls, it.latest,
    ]),
  ];
  const url = URL.createObjectURL(new Blob(["\ufeff", lines.map((r) => r.map(q).join(",")).join("\r\n")], { type: "text/csv;charset=utf-8" }));
  const a = el("a");
  a.href = url;
  a.download = "agent-usage-" + state.tab + ".csv";
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/* Networking */
async function request(path, method = "GET", jsonBody = null) {
  const opts = { method, cache: "no-store" };
  if (jsonBody !== null) {
    opts.headers = { "Content-Type": "application/json" };
    opts.body = JSON.stringify(jsonBody);
  }
  const resp = await fetch("./api/" + path, opts);
  if (!resp.ok) throw new Error("HTTP " + resp.status);
  return resp.json();
}

function updateStatus(progress) {
  state.progress = progress || {};
  state.running = !!state.progress.running;
  $("refresh").disabled = state.running || state.closed;
  $("quit").disabled = state.running || state.closed;
  $("refresh-icon").classList.toggle("spin", state.running);

  const dot = $("status-dot");
  dot.classList.remove("busy", "err");
  const count = state.progress.total ? ` ${state.progress.done || 0}/${state.progress.total}` : "";
  if (state.running) {
    dot.classList.add("busy");
    $("as-of").textContent = (state.progress.rebuilding ? "重建" : "扫描") + count;
  } else if (state.progress.error) {
    dot.classList.add("err");
    $("as-of").textContent = "异常";
  } else if (state.lastScan) {
    $("as-of").textContent = dtFmt.format(new Date(state.lastScan));
  } else {
    $("as-of").textContent = "待扫描";
  }
  renderHealth();
}

async function loadData() {
  const data = await request("data");
  state.snapshot = data.snapshot;
  state.lastScan = data.scannedAt || "";
  updateStatus(data.progress);
  if (!$("from").value) $("from").value = shifted(data.snapshot?.today || formatDate(new Date()), -29);
  if (!$("to").value) $("to").value = data.snapshot?.today || formatDate(new Date());
  render();
}

async function poll() {
  if (state.closed) return;
  try {
    const reply = await request("status");
    if ((reply.scannedAt || "") !== state.lastScan || (state.running && !reply.progress.running)) {
      await loadData();
    } else {
      updateStatus(reply.progress);
      if (state.today && state.today !== formatDate(new Date())) render();
    }
  } catch {
    $("status-dot").classList.add("err");
    $("as-of").textContent = "连接断开";
  }
  if (!state.closed) setTimeout(poll, state.running ? 650 : 2200);
}

/* Events */
buildThemeGrid();
applyTheme(root.dataset.theme || "obsidian");

for (const btn of document.querySelectorAll("[data-tab]")) {
  btn.addEventListener("click", () => {
    state.tab = btn.dataset.tab;
    $("search").value = "";
    state.page = 0;
    render();
  });
}
for (const btn of document.querySelectorAll("[data-source]")) {
  btn.addEventListener("click", () => {
    state.source = btn.dataset.source;
    state.session = "";
    state.page = 0;
    render();
  });
}
for (const btn of document.querySelectorAll("[data-range]")) {
  btn.addEventListener("click", () => {
    state.range = btn.dataset.range;
    state.page = 0;
    render();
  });
}
for (const btn of document.querySelectorAll("[data-metric]")) {
  btn.addEventListener("click", () => {
    state.metric = btn.dataset.metric;
    render();
  });
}
$("ma-toggle").addEventListener("click", () => {
  state.showMA = !state.showMA;
  syncControls();
  drawChart();
});
for (const id of ["from", "to", "model-filter", "project-filter"]) {
  $(id).addEventListener("change", () => { state.page = 0; render(); });
}
$("search").addEventListener("input", () => { state.page = 0; renderTable(); });
$("session-filter").addEventListener("click", () => { state.session = ""; render(); });
$("clear").addEventListener("click", () => {
  state.source = "all";
  state.range = "30";
  state.session = "";
  state.page = 0;
  $("model-filter").value = "";
  $("project-filter").value = "";
  $("search").value = "";
  render();
});
for (const btn of document.querySelectorAll("button[data-sort]")) {
  btn.addEventListener("click", () => {
    state.reverse = state.sort === btn.dataset.sort ? !state.reverse : true;
    state.sort = btn.dataset.sort;
    state.page = 0;
    renderTable();
  });
}
$("prev").addEventListener("click", () => { state.page--; renderTable(); });
$("next").addEventListener("click", () => { state.page++; renderTable(); });
$("export").addEventListener("click", exportCSV);

$("total-cost").addEventListener("click", (e) => openCost(e.currentTarget));
$("cost-dialog").addEventListener("close", () => {
  const target = costOpener?.isConnected ? costOpener : $("total-cost");
  target.focus({ preventScroll: true });
});

$("theme-btn").addEventListener("click", () => $("theme-dialog").showModal());
$("theme-dialog").addEventListener("close", () => $("theme-btn").focus({ preventScroll: true }));

$("pricing-btn").addEventListener("click", async () => {
  $("pricing-status").textContent = "";
  await loadOverrides();
  $("pricing-dialog").showModal();
});
$("open-pricing-from-cost").addEventListener("click", async () => {
  $("cost-dialog").close();
  $("pricing-status").textContent = "";
  await loadOverrides();
  $("pricing-dialog").showModal();
});
$("pricing-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const model = $("ov-model").value.trim();
  const parse = (id) => {
    const raw = $(id).value.trim();
    if (!raw) return null;
    const n = Number(raw);
    return Number.isFinite(n) && n >= 0 && n <= 1_000_000 ? n : NaN;
  };
  const rates = [parse("ov-fresh"), parse("ov-read"), parse("ov-write"), parse("ov-output")];
  if (!model || rates.some(Number.isNaN) || rates.every((v) => v === null)) {
    $("pricing-status").textContent = "请输入模型 ID 和有效单价";
    return;
  }
  try {
    await request("pricing/overrides", "POST", { model, rates });
    $("pricing-status").textContent = "已保存 " + model;
    $("ov-model").value = "";
    for (const id of ["ov-fresh", "ov-read", "ov-write", "ov-output"]) $(id).value = "";
    await loadOverrides();
    await loadData();
  } catch {
    $("pricing-status").textContent = "保存失败";
  }
});

$("refresh").addEventListener("click", async () => {
  updateStatus({ running: true, done: 0, total: 0 });
  try {
    await request("refresh", "POST");
  } catch {
    updateStatus({ running: false, error: "刷新未启动" });
  }
});
$("quit").addEventListener("click", async () => {
  try {
    await themeSave;
    await request("quit", "POST");
    state.closed = true;
    $("as-of").textContent = "已退出";
    $("quit").disabled = $("refresh").disabled = true;
    window.chrome?.webview?.postMessage("quit");
  } catch {
    $("as-of").textContent = "扫描中";
  }
});

$("chart").addEventListener("pointermove", (e) => {
  if (!state.chart.length) return;
  const rect = $("chart").getBoundingClientRect();
  const { left, right } = chartBounds(rect.width, rect.height);
  const f = (e.clientX - rect.left - left) / (right - left);
  focusChart(Math.min(state.chart.length - 1, Math.max(0, Math.floor(f * state.chart.length))));
});
$("chart").addEventListener("pointerleave", clearChartFocus);
$("chart").addEventListener("blur", clearChartFocus);
$("chart").addEventListener("keydown", (e) => {
  if (!state.chart.length || !["ArrowLeft", "ArrowRight", "Escape"].includes(e.key)) return;
  e.preventDefault();
  if (e.key === "Escape") clearChartFocus();
  else focusChart(Math.max(0, Math.min(state.chart.length - 1, state.focus + (e.key === "ArrowLeft" ? -1 : 1))));
});

new ResizeObserver(() => drawChart()).observe($("chart"));
loadOverrides().finally(() => loadData().catch(() => {}).finally(poll));
