function debounce(fn, ms) { let t; return (...a) => { clearTimeout(t); t = setTimeout(() => fn(...a), ms); }; }

const COLORS = [
  '#f59e0b','#3b82f6','#10b981','#8b5cf6','#ec4899','#06b6d4',
  '#84cc16','#f43f5e','#14b8a6','#a855f7','#eab308','#6366f1',
  '#fb923c','#2dd4bf','#818cf8','#f472b6','#22d3ee','#d946ef',
  '#34d399','#fb7185','#a78bfa','#fbbf24','#60a5fa','#4ade80',
  '#c084fc','#f87171','#facc15','#38bdf8','#a3e635','#e879f9',
  '#6ee7b7','#7dd3fc','#fca5a5','#5eead4','#fdba74','#c4b5fd',
  '#86efac','#67e8f9','#fda4af','#d8b4fe'
];
function colorFor(value) {
  if (!value) return getMutedColor();
  let h = 0;
  for (let i = 0; i < value.length; i++) { h = ((h << 5) - h) + value.charCodeAt(i); h |= 0; }
  return COLORS[Math.abs(h) % COLORS.length];
}

let cachedMutedColor = '';
function getMutedColor() {
  if (!cachedMutedColor) cachedMutedColor = getComputedStyle(document.documentElement).getPropertyValue('--text-muted').trim() || '#8b949e';
  return cachedMutedColor;
}

const OP_COLORS = {
  select: '#569cd6', with: '#569cd6', insert: '#4ec9b0', update: '#dcdcaa',
  delete: '#f44747', create: '#c586c0', alter: '#d7ba7d', drop: '#f44747',
  merge: '#4ec9b0', exec: '#9cdcfe', begin: '#c586c0', commit: '#4ec9b0', truncate: '#f44747',
};

const pageLimit = 200;
let allRecords = [], currentFile = '', allTotal = 0, pageSkip = 0;
const container = document.getElementById('log-container');
const countEl = document.getElementById('count');
const totalEl = document.getElementById('total');
const viewStatus = document.getElementById('viewStatus');
const layoutToggle = document.getElementById('layoutToggle');
const clearFilters = document.getElementById('clearFilters');
const narrowWindow = matchMedia('(max-width: 1399px)');
let layoutPreference = '';
try { layoutPreference = localStorage.getItem('lv_layout') || ''; } catch (_) {}

const colFilters = { level: '', dateFrom: '', dateTo: '', comp: '', proc: '', thread: '', user: new Set(), msg: '', source: '', line: '', sourceC: '', lineC: '', showTriggers: false };
const hiddenInCompact = ['proc', 'thread', 'source', 'line', 'sourceC', 'lineC'];
const textAndDateFilters = Object.keys(colFilters).filter(key => typeof colFilters[key] === 'string');

function updateFilterActions() {
  const hiddenCount = hiddenInCompact.filter(key => colFilters[key]).length;
  layoutToggle.hidden = !currentFile;
  layoutToggle.textContent = container.dataset.layout === 'compact'
    ? 'All columns' + (hiddenCount ? ' · ' + hiddenCount + ' active' : '')
    : 'Compact view';
  clearFilters.hidden = !currentFile ||
    (!colFilters.user.size && !textAndDateFilters.some(key => colFilters[key]));
}

function updateLayout() {
  container.dataset.layout = layoutPreference === 'compact' || layoutPreference === 'full'
    ? layoutPreference : narrowWindow.matches ? 'compact' : 'full';
  closeUserDropdown();
  updateFilterActions();
}

narrowWindow.addEventListener('change', updateLayout);
layoutToggle.addEventListener('click', () => {
  layoutPreference = container.dataset.layout === 'compact' ? 'full' : 'compact';
  try { localStorage.setItem('lv_layout', layoutPreference); } catch (_) {}
  updateLayout();
  container.scrollLeft = 0;
});

clearFilters.addEventListener('click', () => {
  textAndDateFilters.forEach(key => { colFilters[key] = ''; });
  colFilters.user.clear();
  container.querySelectorAll('.col-filter, .date-range input').forEach(input => { input.value = ''; });
  container.querySelector('.user-dropbtn').textContent = userButtonLabel() + ' ▾';
  updateUserOptions();
  pageSkip = 0;
  updateFilterActions();
  document.getElementById('fmsg')?.focus();
  fetchPage();
});

const STORAGE_KEY = 'lv_colwidths';
const COL_KEYS = ['bar', 'level', 'ts', 'comp', 'proc', 'thread', 'user', 'msg', 'source', 'line', 'sourceC', 'lineC'];
const DEFAULT_WIDTHS = { bar: 38, level: 70, ts: 177, comp: 180, proc: 170, thread: 60, user: 130, msg: null, source: 160, line: 55, sourceC: 120, lineC: 55 };
let colWidths = {};

function loadWidths() {
  try {
    const saved = JSON.parse(localStorage.getItem(STORAGE_KEY) || '{}');
    COL_KEYS.forEach(k => {
      colWidths[k] = Number.isFinite(saved[k]) && saved[k] >= 30 && saved[k] <= 2400
        ? saved[k] : DEFAULT_WIDTHS[k];
    });
  } catch (_) { COL_KEYS.forEach(k => { colWidths[k] = DEFAULT_WIDTHS[k]; }); }
}
function saveWidths() {
  try { localStorage.setItem(STORAGE_KEY, JSON.stringify(colWidths)); } catch (_) {}
}
loadWidths();

const resizeState = { col: null, startX: 0, startW: 0 };

function esc(s) { return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;'); }

const newUserList = () => ({ names: [], total: null, loading: false });
let userList = newUserList();

function userButtonLabel() {
  const count = colFilters.user.size;
  return count ? count + ' selected' : 'All users';
}

function renderUserOptions() {
  const selectedCount = colFilters.user.size;
  let html = '<label class="user-opt"><input type="checkbox" data-all-users' + (selectedCount === 0 ? ' checked' : '') + '> All</label>';
  for (const name of userList.names) {
    html += '<label class="user-opt"><input type="checkbox" data-user="' + esc(name) + '"' +
      (colFilters.user.has(name) ? ' checked' : '') + '> ' + esc(name) + '</label>';
  }
  if (userList.loading) html += '<div class="user-opt" role="status">Loading users…</div>';
  else if (userList.total === null || userList.names.length < userList.total) {
    html += '<button class="user-more" type="button">Load more users</button>';
  }
  return html;
}

function updateUserOptions() {
  const content = document.querySelector('.user-dropdown-content');
  if (!content) return;
  const scroll = content.scrollTop;
  content.innerHTML = renderUserOptions();
  content.scrollTop = scroll;
}

async function loadUsers() {
  const list = userList;
  if (list.loading || !currentFile) return;
  list.loading = true;
  updateUserOptions();
  try {
    const data = await apiQuery(new URLSearchParams({
      file: currentFile, users: 'true', skip: list.names.length, limit: pageLimit
    }));
    if (list !== userList) return;
    if (!data.active) return;
    list.names.push(...data.u);
    list.total = data.ut;
  } catch (error) {
    if (list === userList) setStatus(error.message);
  } finally {
    if (list === userList) {
      list.loading = false;
      updateUserOptions();
    }
  }
}

function simplifyLevel(lv) {
  if (!lv) return '';
  const m = lv.match(/^(\d+|[a-zA-Z]+)/);
  return m ? m[1] : lv;
}

function formatSql(sql) {
  const keywords = 'SELECT|FROM|WHERE|AND|OR|JOIN|LEFT|RIGHT|INNER|OUTER|CROSS|FULL|ON|INSERT|UPDATE|DELETE|CREATE|ALTER|DROP|TABLE|INDEX|INTO|VALUES|SET|GROUP\\s+BY|ORDER\\s+BY|HAVING|LIMIT|OFFSET|AS|DISTINCT|UNION|ALL|BETWEEN|IN|NOT|NULL|IS|LIKE|EXISTS|CASE|WHEN|THEN|ELSE|END|BEGIN|COMMIT|ROLLBACK|TRUNCATE|MERGE|USING|WITH|RECURSIVE|FETCH|NEXT|ROWS|ONLY|ASC|DESC|COUNT|SUM|AVG|MIN|MAX|COALESCE|CAST|CONVERT|SUBSTRING|TRIM|UPPER|LOWER|LENGTH|REPLACE|ROUND|NVL|DECODE|EXTRACT|TO_CHAR|TO_DATE|TO_NUMBER';
  const re = new RegExp('\\b(' + keywords + ')\\b', 'gi');
  let formatted = sql
    .replace(re, m => m.toUpperCase())
    .replace(/\b(SELECT)\b/g, '\n$1')
    .replace(/\b(FROM)\b/g, '\n$1')
    .replace(/\b(WHERE)\b/g, '\n$1')
    .replace(/\b(AND|OR)\b(?=\s+\w)/g, '\n  $1')
    .replace(/\b(ORDER\s+BY)\b/g, '\n$1')
    .replace(/\b(GROUP\s+BY)\b/g, '\n$1')
    .replace(/\b(HAVING)\b/g, '\n$1')
    .replace(/\b(LIMIT)\b/g, '\n$1')
    .replace(/\b((LEFT|RIGHT|INNER|CROSS|FULL)?\s*JOIN)\b/gi, '\n$1')
    .replace(/\b(ON)\b/g, '\n  $1')
    .replace(/\b(UNION)\b/g, '\n$1\n')
    .replace(/\b(INSERT\s+INTO)\b/g, '\n$1')
    .replace(/\b(VALUES)\b/g, '\n$1')
    .replace(/\b(SET)\b/g, '\n$1')
    .replace(/^\n+/, '')
    .trim();
  return formatted;
}

function formatSqlHtml(sql, op) {
  const f = formatSql(sql);
  let html = esc(f)
    .replace(/\b(SELECT|FROM|WHERE|AND|OR|JOIN|LEFT|RIGHT|INNER|OUTER|CROSS|FULL|ON|INSERT|UPDATE|DELETE|CREATE|ALTER|DROP|TABLE|INDEX|INTO|VALUES|SET|GROUP\s+BY|ORDER\s+BY|HAVING|LIMIT|OFFSET|AS|DISTINCT|UNION|ALL|BETWEEN|IN|NOT|NULL|IS|LIKE|EXISTS|CASE|WHEN|THEN|ELSE|END|BEGIN|COMMIT|ROLLBACK|TRUNCATE|MERGE|USING|WITH|RECURSIVE|FETCH|NEXT|ROWS|ONLY|ASC|DESC)\b/gi, '<span class="kw">$&</span>')
    .replace(/\b(COUNT|SUM|AVG|MIN|MAX|COALESCE|CAST|CONVERT|SUBSTRING|TRIM|UPPER|LOWER|LENGTH|REPLACE|ROUND|NVL|DECODE|EXTRACT|TO_CHAR|TO_DATE|TO_NUMBER)\b/gi, '<span class="fn">$&</span>')
    .replace(/'[^']*'/g, '<span class="str">$&</span>');
  if (op) {
    html = html.replace('<span class="kw">' + op.toUpperCase() + '</span>', '<span class="kw kw-' + op + '">' + op.toUpperCase() + '</span>');
  }
  return html;
}

function formatXml(xml) {
  let indent = 0;
  let result = '';
  let s = xml.replace(/>\s+</g, '><').trim();
  const parts = s.match(/<[^>]+>|[^<]+/g) || [];
  for (let i = 0; i < parts.length; i++) {
    const p = parts[i];
    if (p.startsWith('</')) {
      indent = Math.max(0, indent - 1);
      result += '\n' + '  '.repeat(indent) + p;
    } else if (p.startsWith('<')) {
      if (p.endsWith('/>') || p.startsWith('<?')) {
        result += '\n' + '  '.repeat(indent) + p;
      } else {
        const next = parts[i + 1];
        const afterNext = parts[i + 2];
        if (next && next.startsWith('</')) {
          result += '\n' + '  '.repeat(indent) + p + next;
          i += 1;
        } else if (next && afterNext && !next.startsWith('<') && afterNext.startsWith('</')) {
          result += '\n' + '  '.repeat(indent) + p + next.trim() + afterNext;
          i += 2;
        } else {
          result += '\n' + '  '.repeat(indent) + p;
          indent++;
        }
      }
    } else {
      const trimmed = p.trim();
      if (trimmed) {
        result += '\n' + '  '.repeat(indent) + trimmed;
      }
    }
  }
  return result.trim();
}

function formatXmlHtml(xml) {
  const pretty = formatXml(xml);
  return (pretty.match(/<[^>]+>|[^<]+|</g) || []).map(part => {
    if (part.startsWith('<?')) return '<span class="pi">' + esc(part) + '</span>';
    const tag = /^(<\/?)([\w:-]+)([\s\S]*)$/.exec(part);
    if (!tag) return esc(part);
    const attributes = tag[3].split(/([\w:-]+\s*=\s*(?:"[^"]*"|'[^']*'))/);
    const markup = attributes.map(value => {
      const attr = /^([\w:-]+)(\s*=\s*)([\s\S]+)$/.exec(value);
      return attr
        ? '<span class="attr">' + esc(attr[1]) + '</span>' + esc(attr[2]) +
          '<span class="str">' + esc(attr[3]) + '</span>'
        : esc(value);
    }).join('');
    return esc(tag[1]) + '<span class="tag">' + esc(tag[2]) + '</span>' + markup;
  }).join('');
}

function formatJson(str) {
  try { return JSON.stringify(JSON.parse(str), null, 2); } catch (_) { return str; }
}

function formatJsonHtml(str) {
  const pretty = formatJson(str);
  const tokens = /"(?:\\.|[^"\\])*"(?:\s*:)?|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|\b(?:true|false|null)\b/g;
  let html = '';
  let end = 0;
  for (const token of pretty.matchAll(tokens)) {
    const [value] = token;
    html += esc(pretty.slice(end, token.index));
    if (value.startsWith('"') && value.endsWith(':')) {
      html += '<span class="json-key">' + esc(value.slice(0, -1)) + '</span>:';
    } else {
      const type = value.startsWith('"') ? 'str' : value === 'null' ? 'json-null'
        : /^(true|false)$/.test(value) ? 'json-bool' : 'json-num';
      html += '<span class="' + type + '">' + esc(value) + '</span>';
    }
    end = token.index + value.length;
  }
  return html + esc(pretty.slice(end));
}

const sqlModal = document.getElementById('sqlModal');
const sqlModalBody = document.getElementById('sqlModalBody');
function closeModal() {
  sqlModal.classList.remove('open');
  sqlModalBody.className = 'modal-body';
  const btn = document.getElementById('sqlModalCopy');
  btn.textContent = 'Copy';
  modalOpener?.focus();
  btn.classList.remove('copied');
}
document.getElementById('sqlModalClose').addEventListener('click', closeModal);
sqlModal.addEventListener('click', (e) => { if (e.target === sqlModal) closeModal(); });
document.addEventListener('keydown', (event) => {
  if (!sqlModal.classList.contains('open')) return;
  if (event.key === 'Escape') closeModal();
  if (event.key === 'Tab') {
    event.preventDefault();
    const copy = document.getElementById('sqlModalCopy');
    const close = document.getElementById('sqlModalClose');
    (document.activeElement === copy ? close : copy).focus();
  }
});

function detectSqlOp(sql) {
  const s = sql.trimStart().toUpperCase();
  if (/^WITH\b/.test(s)) return 'with';
  if (/^SELECT\b/.test(s)) return 'select';
  if (/^INSERT\b/.test(s)) return 'insert';
  if (/^UPDATE\b/.test(s)) return 'update';
  if (/^DELETE\b/.test(s)) return 'delete';
  if (/^CREATE\b/.test(s)) return 'create';
  if (/^ALTER\b/.test(s)) return 'alter';
  if (/^DROP\b/.test(s) || /^TRUNCATE\b/.test(s)) return 'drop';
  if (/^MERGE\b/.test(s)) return 'merge';
  if (/^EXEC\b/.test(s) || /^CALL\b/.test(s) || /^DECLARE\b/.test(s)) return 'exec';
  if (/^BEGIN\b/.test(s)) return 'begin';
  if (/^COMMIT\b/.test(s)) return 'commit';
  return '';
}

let copyText = '';
let modalOpener;

function openSqlModal(msg, opClass) {
  const isXml = /^\s*</.test(msg) && msg.includes('>') && (/<\//.test(msg) || /\/\s*>/.test(msg));
  const isSql = !isXml && Boolean(opClass || detectSqlOp(msg));
  const isJson = !isXml && !isSql && /^\s*[\{\[]/.test(msg);
  let title;
  if (isSql) { title = 'SQL Query'; copyText = formatSql(msg); }
  else if (isXml) { title = 'XML'; copyText = formatXml(msg); }
  else if (isJson) { title = 'JSON'; copyText = formatJson(msg); }
  else { title = 'Mensaje completo'; copyText = msg; }
  document.getElementById('sqlModalTitle').textContent = title;
  const op = opClass || (isSql ? detectSqlOp(msg) : '');
  sqlModalBody.className = 'modal-body' + (op ? ' op-' + op : '');
  sqlModalBody.innerHTML = isSql ? formatSqlHtml(msg, op) : isXml ? formatXmlHtml(msg) : isJson ? formatJsonHtml(msg) : esc(msg);
  modalOpener = document.activeElement;
  sqlModal.classList.add('open');
  document.getElementById('sqlModalClose').focus();
}

document.getElementById('sqlModalCopy').addEventListener('click', () => {
  navigator.clipboard.writeText(copyText).then(() => {
    const btn = document.getElementById('sqlModalCopy');
    btn.textContent = '✓ Copied';
    btn.classList.add('copied');
    setTimeout(() => { btn.textContent = 'Copy'; btn.classList.remove('copied'); }, 2000);
  }).catch(() => {});
});

function colStyle(key) {
  const w = colWidths[key];
  return w ? 'width:' + w + 'px' : '';
}

function startResize(col, e) {
  resizeState.col = col;
  resizeState.startX = e.clientX;
  resizeState.startW = e.currentTarget.parentElement.getBoundingClientRect().width;
  document.body.style.cursor = 'col-resize';
  document.body.style.userSelect = 'none';
  e.stopPropagation();
  e.preventDefault();
}

function buildResizeHandlers(table) {
  const thead = table.querySelector('thead');
  if (!thead) return;
  const hRow = thead.querySelector('.h-row');
  if (!hRow) return;
  hRow.querySelectorAll('th').forEach((th, i) => {
    const key = COL_KEYS[i];
    if (!key) return;
    const handle = document.createElement('div');
    handle.className = 'resize-handle';
    handle.addEventListener('mousedown', (e) => startResize(key, e));
    th.appendChild(handle);
    // Apply stored width
    if (colWidths[key]) {
      th.style.width = colWidths[key] + 'px';
    }
  });
}

document.addEventListener('mousemove', (e) => {
  if (!resizeState.col) return;
  const dx = e.clientX - resizeState.startX;
  const newW = Math.min(2400, Math.max(30, Math.round(resizeState.startW + dx)));
  // Find matching col
  const key = resizeState.col;
  colWidths[key] = newW;
  saveWidths();
  // Update all col elements and th elements for this column
  const idx = COL_KEYS.indexOf(key);
  if (idx >= 0) {
    document.querySelectorAll('table').forEach(tbl => {
      const colEl = tbl.querySelector('colgroup col:nth-child(' + (idx+1) + ')');
      if (colEl) colEl.style.width = newW + 'px';
      const hRow = tbl.querySelector('thead .h-row');
      if (hRow) {
        const th = hRow.children[idx];
        if (th) th.style.width = newW + 'px';
      }
    });
  }
});

document.addEventListener('mouseup', () => {
  if (!resizeState.col) return;
  resizeState.col = null;
  document.body.style.cursor = '';
  document.body.style.userSelect = '';
});

function closeUserDropdown() {
  for (const dropdown of document.querySelectorAll('.user-dropdown.open')) {
    dropdown.classList.remove('open');
    dropdown.querySelector('button').setAttribute('aria-expanded', 'false');
  }
}

document.addEventListener('click', (event) => {
  if (!event.target.closest('.user-dropdown')) closeUserDropdown();
});
container.addEventListener('scroll', closeUserDropdown, { passive: true });

function getFiltered() {
  return allRecords;
}

function renderRows(records) {
  const parts = new Array(records.length * 14);
  let idx = 0;
  for (const rec of records) {
    const color = rec.c;
    let barColor = 'transparent', dotColor = getMutedColor(), badgeText = '';
    if (color && typeof color === 'object') {
      if (color.fromValue) { badgeText = simplifyLevel((color.fromValue.value||'')).toUpperCase(); dotColor = colorFor(color.fromValue.value); barColor = dotColor; }
      else if (color.fixed && /^#[\da-f]{3,8}$/i.test(color.fixed.color)) { dotColor = color.fixed.color; barColor = dotColor; }
    }
    const vars = rec.v||{};
    const ts = esc(vars.timestamp||vars.time||'');
    const comp = esc(vars.component||'');
    const proc = esc(vars.proc||'');
    const thread = esc(vars.thread||'');
    const user = esc(vars.user||'');
    const rawMsg = vars.message ?? rec.text ?? '';
    const source = esc(vars.source||'');
    const line = esc(vars.line||'');
    const sourceC = esc(vars.sourceC||'');
    const lineC = esc(vars.lineC||'');
    const mShort = rawMsg.length > 200 ? esc(rawMsg.slice(0,200))+'...' : esc(rawMsg);
    const opClass = rec.op || '';
    const opColor = OP_COLORS[opClass] || '';
    const opBar = opColor ? '<span class="op-bar" style="background:'+opColor+';box-shadow:0 0 6px '+opColor+'55"></span>' : '';
    const fnShort = source.replace(/^.*[/\\]/, '');
    const scShort = sourceC.replace(/^.*[/\\]/, '');

    parts[idx++] = '<tr>';
    parts[idx++] = '<td><span class="bar" style="background:' + barColor + ';' + (barColor!=='transparent'?'box-shadow:0 0 6px '+barColor+'55':'') + '"></span></td>';
    parts[idx++] = '<td>' + (badgeText ? '<span class="badge" style="background:'+dotColor+'18;color:'+dotColor+'">' + esc(badgeText) + '</span>' : esc(vars.level || '')) + '</td>';
    parts[idx++] = '<td>' + ts + '</td>';
    parts[idx++] = '<td>' + comp + '</td>';
    parts[idx++] = '<td>' + proc + '</td>';
    parts[idx++] = '<td>' + thread + '</td>';
    parts[idx++] = '<td>' + user + '</td>';
    parts[idx++] = '<td class="msg-cell" tabindex="0">' + opBar + mShort + '</td>';
    parts[idx++] = '<td title="' + esc(source) + '">' + fnShort + '</td>';
    parts[idx++] = '<td>' + line + '</td>';
    parts[idx++] = '<td title="' + esc(sourceC) + '">' + scShort + '</td>';
    parts[idx++] = '<td>' + lineC + '</td>';
    parts[idx++] = '</tr>';
  }
  return parts.join('');
}

function buildPagin() {
  const prev = pageSkip === 0;
  const next = pageSkip + pageLimit >= allTotal;
  return '<div class="pagin">' +
    '<button id="pgPrev"' + (prev ? ' disabled' : '') + '>&#9664; Prev</button> ' +
    '<span class="pgInfo">' + (allTotal > 0 ? (pageSkip + 1) + '&ndash;' + Math.min(pageSkip + pageLimit, allTotal) : '0') + ' of ' + allTotal + '</span> ' +
    '<button id="pgNext"' + (next ? ' disabled' : '') + '>&#9654; Next</button>' +
    '</div>';
}

const debouncedFetch = debounce(function() {
  pageSkip = 0;
  fetchPage();
}, 400);

// Delegated events — siempre activos, no importa si la tabla se recrea
container.addEventListener('input', (e) => {
  const inp = e.target.closest('.col-filter, .date-range input');
  if (!inp) return;
  pageSkip = 0;
  const id = inp.id;
  if (id === 'flevel') colFilters.level = inp.value;
  else if (id === 'fdateFrom') colFilters.dateFrom = inp.value;
  else if (id === 'fdateTo') colFilters.dateTo = inp.value;
  else if (id === 'fcomp') colFilters.comp = inp.value;
  else if (id === 'fproc') colFilters.proc = inp.value;
  else if (id === 'fthread') colFilters.thread = inp.value;
  else if (id === 'fmsg') colFilters.msg = inp.value;
  else if (id === 'fsource') colFilters.source = inp.value;
  else if (id === 'fline') colFilters.line = inp.value;
  else if (id === 'fsourceC') colFilters.sourceC = inp.value;
  else if (id === 'flineC') colFilters.lineC = inp.value;
  updateFilterActions();
  debouncedFetch();
});

container.addEventListener('click', (e) => {
  if (e.target.closest('.user-more')) {
    e.stopPropagation();
    loadUsers();
    return;
  }
  // User dropdown toggle
  const ddBtn = e.target.closest('.user-dropbtn');
  if (ddBtn) {
    e.stopPropagation();
    const dd = ddBtn.closest('.user-dropdown');
    if (!dd) return;
    const open = dd.classList.toggle('open');
    ddBtn.setAttribute('aria-expanded', String(open));
    if (open) {
      const r = ddBtn.getBoundingClientRect();
      const content = dd.querySelector('.user-dropdown-content');
      if (content) {
        content.style.left = r.left + 'px';
        content.style.top = (r.bottom + 4) + 'px';
        content.style.width = r.width + 'px';
      }
      if (userList.total === null) loadUsers();
    }
    return;
  }
  const row = e.target.closest('tbody tr');
  if (!row) return;
  const msgCell = e.target.closest('.msg-cell');
  if (msgCell) {
    msgCell.focus();
    const idx = row.dataset.idx;
    if (idx !== undefined) {
      const record = allRecords[parseInt(idx)];
      if (record) openSqlModal(record.v?.message ?? record.text ?? '', record.op);
    }
    return;
  }
});

container.addEventListener('keydown', (event) => {
  if ((event.key === 'Enter' || event.key === ' ') && event.target.matches('.msg-cell')) {
    event.preventDefault();
    event.target.click();
  }
});

// Trigger toggle (está fuera de #log-container, necesita listener directo)
document.getElementById('fhideTriggers').addEventListener('change', (e) => {
  colFilters.showTriggers = e.target.checked;
  pageSkip = 0;
  fetchPage();
});

container.addEventListener('change', (e) => {
  // User dropdown checkboxes
  const cb = e.target.closest('.user-opt input');
  if (cb) {
    pageSkip = 0;
    const u = cb.dataset.user;
    if (cb.hasAttribute('data-all-users')) {
      colFilters.user.clear();
      container.querySelectorAll('[data-user]:checked').forEach(input => { input.checked = false; });
    }
    else {
      if (cb.checked) colFilters.user.add(u);
      else colFilters.user.delete(u);
      const allCb = container.querySelector('[data-all-users]');
      if (allCb) allCb.checked = colFilters.user.size === 0;
    }
    container.querySelector('.user-dropbtn').textContent = userButtonLabel() + ' ▾';
    updateFilterActions();
    fetchPage();
    return;
  }
});

function setStatus(message = '', empty = false) {
  viewStatus.textContent = message;
  viewStatus.toggleAttribute('data-empty', empty);
  viewStatus.hidden = !message;
}

function doRenderAll(message) {
  updateFilterActions();
  const filtered = getFiltered();
  const colgroup = '<colgroup>' +
    COL_KEYS.map(k => '<col style="' + colStyle(k) + '">').join('') +
    '</colgroup>';

  if (!currentFile) {
    container.replaceChildren();
    document.getElementById('paginator').replaceChildren();
    countEl.textContent = '0';
    totalEl.textContent = '0';
    setStatus(message ?? 'Open a log file to start.', true);
    return;
  }
  setStatus(message ?? (filtered.length ? '' : 'No entries match the current filters.'));

  const existingTbl = container.querySelector('table');
  if (existingTbl) {
    existingTbl.querySelector('tbody').innerHTML = renderRows(filtered);
  } else {
    container.innerHTML = '<table>' + colgroup + '<thead>' +
      '<tr class="h-row"><th></th><th>VM</th><th>Fecha</th><th>Objeto</th><th>Procedimiento</th><th>Thr</th><th>Usuario</th><th>Texto</th><th>Fuente</th><th>L&iacute;nea</th><th>Fuente C</th><th>L&iacute;nea C</th></tr>' +
      '<tr class="f-row">' +
        '<th></th>' +
        '<th><input class="col-filter" id="flevel" placeholder="vm..." value="' + esc(colFilters.level) + '"></th>' +
        '<th><div class="date-range"><label>From<input aria-label="From date and time" type="datetime-local" id="fdateFrom" value="' + esc(colFilters.dateFrom) + '"></label><label>To<input aria-label="To date and time" type="datetime-local" id="fdateTo" value="' + esc(colFilters.dateTo) + '"></label></div></th>' +
        '<th><input class="col-filter" id="fcomp" placeholder="obj..." value="' + esc(colFilters.comp) + '"></th>' +
        '<th><input class="col-filter" id="fproc" placeholder="proc..." value="' + esc(colFilters.proc) + '"></th>' +
        '<th><input class="col-filter" id="fthread" placeholder="thr..." value="' + esc(colFilters.thread) + '"></th>' +
        '<th><div class="user-dropdown"><button class="user-dropbtn" aria-expanded="false" aria-controls="user-options">' +
        userButtonLabel() + ' ▾</button><div class="user-dropdown-content" id="user-options">' + renderUserOptions() + '</div></div></th>' +
        '<th><input class="col-filter" id="fmsg" placeholder="texto..." value="' + esc(colFilters.msg) + '"></th>' +
        '<th><input class="col-filter" id="fsource" placeholder="src..." value="' + esc(colFilters.source) + '"></th>' +
        '<th><input class="col-filter" id="fline" placeholder="ln..." value="' + esc(colFilters.line) + '"></th>' +
        '<th><input class="col-filter" id="fsourceC" placeholder=".cpp..." value="' + esc(colFilters.sourceC) + '"></th>' +
        '<th><input class="col-filter" id="flineC" placeholder="ln..." value="' + esc(colFilters.lineC) + '"></th>' +
      '</tr>' +
      '</thead><tbody>' + renderRows(filtered) + '</tbody></table>';
    const tbl = container.querySelector('table');
    if (tbl) buildResizeHandlers(tbl);
  }

  // Attach data-idx to each row
  const tbody = container.querySelector('tbody');
  const rows = tbody.querySelectorAll('tr');
  for (let i = 0; i < rows.length; i++) rows[i].dataset.idx = String(i);

  document.getElementById('paginator').innerHTML = buildPagin();

  document.getElementById('pgPrev')?.addEventListener('click', () => {
    if (pageSkip > 0) { pageSkip = Math.max(0, pageSkip - pageLimit); fetchPage(); }
  });
  document.getElementById('pgNext')?.addEventListener('click', () => {
    if (pageSkip + pageLimit < allTotal) { pageSkip += pageLimit; fetchPage(); }
  });

  countEl.textContent = filtered.length;
  totalEl.textContent = allTotal;

  container.scrollTop = 0;
}

let currentQuery = null;
let loadGeneration = 0;

async function fetchPage(forceRefresh) {
  if (!currentFile) return;
  if (currentQuery) currentQuery.abort();
  const controller = new AbortController();
  currentQuery = controller;
  const generation = loadGeneration;
  showSpinner();
  const params = new URLSearchParams();
  if (currentFile) params.set('file', currentFile);
  params.set('skip', pageSkip);
  params.set('limit', pageLimit);
  if (forceRefresh === true) params.set('refresh', 'true');
  if (colFilters.level) params.set('level', colFilters.level);
  if (colFilters.comp) params.set('comp', colFilters.comp);
  if (colFilters.proc) params.set('proc', colFilters.proc);
  if (colFilters.thread) params.set('thread', colFilters.thread);
  if (colFilters.user.size > 0) {
    params.set('userJson', JSON.stringify([...colFilters.user]));
  }
  if (colFilters.msg) params.set('msg', colFilters.msg);
  if (colFilters.source) params.set('source', colFilters.source);
  if (colFilters.line) params.set('line', colFilters.line);
  if (colFilters.sourceC) params.set('sourceC', colFilters.sourceC);
  if (colFilters.lineC) params.set('lineC', colFilters.lineC);
  if (colFilters.dateFrom) params.set('dateFrom', colFilters.dateFrom);
  if (colFilters.dateTo) params.set('dateTo', colFilters.dateTo);
  if (colFilters.showTriggers) params.set('showTriggers', 'true');
  try {
    const data = await apiQuery(params, controller.signal);
    if (currentQuery !== controller || generation !== loadGeneration) return;
    allRecords = data.r || [];
    allTotal = data.t || 0;
    if (!data.active) {
      currentFile = '';
      doRenderAll('This file has expired. Open it again to continue.');
      return;
    }
  } catch (err) {
    if (currentQuery !== controller || generation !== loadGeneration) return;
    console.error('query failed', err);
    allRecords = [];
    allTotal = 0;
    doRenderAll(err.message);
    return;
  } finally {
    if (currentQuery === controller) {
      currentQuery = null;
      if (generation === loadGeneration) hideSpinner();
    }
  }
  doRenderAll();
}

document.getElementById('uploadBtn').addEventListener('click', () => {
  document.getElementById('file-input').click();
});
document.getElementById('file-input').addEventListener('change', async (e) => {
  const file = e.target.files && e.target.files[0];
  e.target.value = '';
  if (!file) return;
  const generation = ++loadGeneration;
  currentQuery?.abort();
  currentQuery = null;
  currentFile = '';
  userList = newUserList();
  allRecords = [];
  allTotal = 0;
  doRenderAll('Opening ' + file.name + '…');
  showSpinner();
  try {
    const data = await apiUploadFile(file);
    if (generation !== loadGeneration) return;
    await resetAndLoadFile(data.path, generation);
  } catch (error) {
    if (generation !== loadGeneration) return;
    doRenderAll(error.message);
  } finally {
    if (generation === loadGeneration) hideSpinner();
  }
});

async function resetAndLoadFile(path, generation = loadGeneration) {
  if (generation !== loadGeneration) return;
  container.innerHTML = '';
  allRecords = [];
  allTotal = 0;
  currentFile = path;
  document.getElementById('count').textContent = '0';
  document.getElementById('total').textContent = '0';
  pageSkip = 0;
  colFilters.dateFrom = ''; colFilters.dateTo = '';
  colFilters.level = ''; colFilters.comp = ''; colFilters.proc = ''; colFilters.thread = '';
  colFilters.user = new Set(); colFilters.msg = '';
  colFilters.source = ''; colFilters.line = ''; colFilters.sourceC = ''; colFilters.lineC = '';
  await fetchPage();
}



document.getElementById('refreshBtn')?.addEventListener('click', () => {
  const btn = document.getElementById('refreshBtn');
  btn.classList.remove('spin');
  void btn.offsetWidth;
  btn.classList.add('spin');
  fetchPage(true);
});

function setTheme(t) {
  document.documentElement.setAttribute('data-theme', t);
  cachedMutedColor = '';
  const btn = document.getElementById('themeToggle');
  if (btn) btn.textContent = t === 'dark' ? '\u2600' : '\u263E';
  try { localStorage.setItem('lv_theme', t); } catch (_) {}
}

document.getElementById('themeToggle')?.addEventListener('click', () => {
  const cur = document.documentElement.getAttribute('data-theme') || 'dark';
  setTheme(cur === 'dark' ? 'light' : 'dark');
});

(function initTheme() {
  const saved = (() => { try { return localStorage.getItem('lv_theme'); } catch (_) { return null; } })();
  setTheme(saved || 'dark');
})();

(function init() {
  const refreshBtn = document.getElementById('refreshBtn');
  if (refreshBtn) refreshBtn.textContent = '\u21BB';
  updateLayout();
  doRenderAll();
})();

function showSpinner() { document.getElementById('spinner').style.display = 'flex'; }
function hideSpinner() { document.getElementById('spinner').style.display = 'none'; }
