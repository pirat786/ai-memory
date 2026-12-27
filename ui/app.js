const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

let currentProjectId = 'all';
let searchTimer = null;
let isGoogleConnected = false;
let lang = localStorage.getItem('aimem_lang') || 'ru';
const PAGE_SIZE = 100;
let currentOffset = 0;
const loadedMemoriesMap = new Map();
const selectedIds = new Set();
let breakdownOpen = false;
let toolModalCopyPayload = '';
let availableUpdateVersion = null;

const ACCENT_PRESETS = {
  blue: { accent: '#58a6ff', soft: 'rgba(88, 166, 255, 0.14)' },
  purple: { accent: '#bc8cff', soft: 'rgba(188, 140, 255, 0.14)' },
  green: { accent: '#3fb950', soft: 'rgba(63, 185, 80, 0.14)' },
  amber: { accent: '#d29922', soft: 'rgba(210, 153, 34, 0.14)' },
};

const KIND_COLORS = {
  decision: 'var(--accent)',
  arch: 'var(--purple)',
  bug: 'var(--red)',
  pref: 'var(--green)',
  note: 'var(--amber)',
};

function loadUiPrefs() {
  try {
    const raw = JSON.parse(localStorage.getItem('aimem_ui_prefs') || '{}');
    return {
      showAnalytics: raw.showAnalytics !== false,
      compactCards: !!raw.compactCards,
      budgetWarnPct: Number(raw.budgetWarnPct) || 80,
      density: ['compact', 'normal', 'large'].includes(raw.density) ? raw.density : 'normal',
      accent: ACCENT_PRESETS[raw.accent] ? raw.accent : 'blue',
      analyticsCollapsed: !!raw.analyticsCollapsed,
      renderMarkdown: raw.renderMarkdown !== false,
    };
  } catch {
    return {
      showAnalytics: true,
      compactCards: false,
      budgetWarnPct: 80,
      density: 'normal',
      accent: 'blue',
      analyticsCollapsed: false,
      renderMarkdown: true,
    };
  }
}

let uiPrefs = loadUiPrefs();

function saveUiPrefs() {
  localStorage.setItem('aimem_ui_prefs', JSON.stringify(uiPrefs));
}

function applyUiPrefs() {
  const preset = ACCENT_PRESETS[uiPrefs.accent] || ACCENT_PRESETS.blue;
  document.documentElement.style.setProperty('--accent', preset.accent);
  document.documentElement.style.setProperty('--accent-soft', preset.soft);

  document.body.classList.toggle('cards-compact', uiPrefs.compactCards);
  document.body.classList.remove('density-compact', 'density-normal', 'density-large');
  document.body.classList.add(`density-${uiPrefs.density}`);

  const compactBtn = document.getElementById('compactToggleBtn');
  if (compactBtn) compactBtn.classList.toggle('active-pill', uiPrefs.compactCards);

  const panel = document.getElementById('analyticsPanel');
  if (panel) panel.style.display = uiPrefs.showAnalytics ? 'flex' : 'none';

  const body = document.getElementById('analyticsBody');
  const collapseBtn = document.getElementById('analyticsCollapseBtn');
  if (body && collapseBtn) {
    body.style.display = uiPrefs.analyticsCollapsed ? 'none' : 'flex';
    collapseBtn.textContent = t(uiPrefs.analyticsCollapsed ? 'expand' : 'collapse');
  }

  document.querySelectorAll('#accentSwatches .swatch').forEach((el) => {
    el.classList.toggle('active', el.dataset.accent === uiPrefs.accent);
  });
}

function t(key) {
  const dict = (window.AIMEM_I18N && window.AIMEM_I18N[lang]) || window.AIMEM_I18N.ru;
  return dict[key];
}

const HTML_ESCAPE_MAP = {
  '&': '&amp;',
  '<': '&lt;',
  '>': '&gt;',
  '"': '&quot;',
  "'": '&#39;',
};
let toastTimer = null;

function toast(msg) {
  const el = document.getElementById('toast');
  el.textContent = msg;
  el.classList.add('show');
  if (toastTimer) clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove('show'), 3200);
}

async function refreshDashboard({ status = false, projects = false, reset = false } = {}) {
  const tasks = [];
  if (status) tasks.push(loadStatus());
  if (projects) tasks.push(loadProjects());
  tasks.push(loadAnalytics());
  tasks.push(reset ? resetAndLoadMemories() : loadMemories());
  await Promise.all(tasks);
}

function setActiveProjectItem(projectId) {
  for (const node of document.querySelectorAll('#projectList .project-item')) {
    node.classList.toggle('active', node.dataset.projectId === projectId);
  }
}

function openToolModal({ title, bodyHtml, copyPayload = null }) {
  toolModalCopyPayload = copyPayload || '';
  document.getElementById('toolModalTitle').textContent = title;
  document.getElementById('toolModalCopyBtn').style.display = copyPayload != null ? 'inline-flex' : 'none';
  document.getElementById('toolModalBody').innerHTML = bodyHtml;
  document.getElementById('toolModal').classList.add('open');
}

function applyTranslations() {
  graphLabels();
  document.documentElement.lang = lang;
  document.getElementById('langBtn').textContent = t('langBtn');
  document.getElementById('agentsReadyText').textContent = t('agentsReady');
  document.getElementById('settingsBtn').textContent = t('settings');
  document.getElementById('googleLogoutBtn').textContent = t('signOut');
  document.getElementById('searchInput').placeholder = t('searchPh');
  document.getElementById('importBtn').textContent = t('importBtn');
  document.getElementById('newBtn').textContent = t('newBtn');
  document.getElementById('newContent').placeholder = t('contentPh');
  document.getElementById('newTags').placeholder = t('tagsPh');
  document.getElementById('saveMemBtn').textContent = t('save');
  document.getElementById('settingsTitle').textContent = t('settingsTitle');
  document.getElementById('cfgDeviceLabel').textContent = t('pcName');
  document.getElementById('cfgScanDirsLabel').textContent = t('scanDirsLabel');
  document.getElementById('cfgAutoSyncLabel').textContent = t('autoSyncLabel');
  document.getElementById('cfgAutostartLabel').textContent = t('autostart');
  document.getElementById('inboxTitle').textContent = t('inboxTitle');
  document.getElementById('inboxHelp').textContent = t('inboxHelp');
  document.getElementById('inboxDirectoryLabel').textContent = t('inboxDirectory');
  document.getElementById('inboxProjectsLabel').textContent = t('inboxProjects');
  document.getElementById('importInboxBtn').textContent = t('importInbox');
  document.getElementById('reauthBtn').textContent = t('reauth');
  document.getElementById('closeModalBtn').textContent = t('close');
  document.getElementById('saveCfgBtn').textContent = t('save');
  document.getElementById('loadMoreBtn').textContent = t('loadMore');

  document.getElementById('compactToggleBtn').textContent = t('compactModeBtn');
  document.getElementById('analyticsTitle').textContent = t('analyticsTitle');
  document.getElementById('compactDbBtn').textContent = t('compactDb');
  document.getElementById('analyticsCollapseBtn').textContent = t(uiPrefs.analyticsCollapsed ? 'expand' : 'collapse');
  document.getElementById('typesMeterLabel').textContent = t('typesBreakdownLabel');
  document.getElementById('toggleBreakdownBtn').textContent = t(breakdownOpen ? 'hideBreakdowns' : 'showBreakdowns');
  document.getElementById('tabNavGeneral').textContent = t('navGeneral');
  document.getElementById('tabNavSync').textContent = t('navSync');
  document.getElementById('tabNavInbox').textContent = t('navInbox');
  document.getElementById('tabNavAppearance').textContent = t('navAppearance');
  document.getElementById('appearanceTitle').textContent = t('appearanceTitle');
  document.getElementById('optShowAnalyticsLabel').textContent = t('showAnalyticsLabel');
  document.getElementById('optCompactCardsLabel').textContent = t('compactCardsLabel');
  document.getElementById('optBudgetWarnLabel').textContent = t('budgetWarnLabel');
  document.getElementById('optDensityLabel').textContent = t('uiDensityLabel');
  document.getElementById('optAccentLabel').textContent = t('accentColorLabel');
  document.getElementById('modalSyncNowBtn').textContent = t('syncNowBtn');
  document.getElementById('modalSyncLastLabel').textContent = t('syncLastLabel') + ':';
  document.getElementById('healthBtn').textContent = t('health');
  document.getElementById('newTags').title = t('policyHelp');
  document.getElementById('previewContextBtn').textContent = t('previewContextBtn');
  document.getElementById('findDuplicatesBtn').textContent = t('findDuplicatesBtn');
  document.getElementById('optRenderMarkdownLabel').textContent = t('renderMarkdownLabel');
  document.getElementById('cfgContextLimitLabel').textContent = t('contextLimitLabel');
  document.getElementById('runDoctorBtn').textContent = t('runDoctorBtn');
  const chkUpd = document.getElementById('checkUpdateBtn');
  if (chkUpd) chkUpd.textContent = t('checkUpdateBtn');
  if (availableUpdateVersion) {
    document.getElementById('updateBtn').textContent = t('updateTo') + availableUpdateVersion;
  }
  document.getElementById('bulkKindBtn').textContent = t('bulkChangeKind');
  document.getElementById('bulkMoveBtn').textContent = t('bulkMoveProject');
  document.getElementById('bulkDeleteBtn').textContent = t('bulkDelete');
  document.getElementById('bulkClearBtn').textContent = t('bulkClear');
  document.getElementById('toolModalCopyBtn').textContent = t('copyBtn');
  document.getElementById('toolModalCloseBtn').textContent = t('close');

  const sortSel = document.getElementById('sortSelect');
  if (sortSel && sortSel.options.length === 3) {
    sortSel.options[0].textContent = t('sortNewest');
    sortSel.options[1].textContent = t('sortLargest');
    sortSel.options[2].textContent = t('sortOldest');
  }

  const bulkKindSel = document.getElementById('bulkKindSelect');
  if (bulkKindSel) {
    const prevBulkKind = bulkKindSel.value;
    bulkKindSel.innerHTML = t('kinds').map(([v]) => `<option value="${v}">${v}</option>`).join('');
    if (prevBulkKind) bulkKindSel.value = prevBulkKind;
  }

  const densitySel = document.getElementById('optDensity');
  if (densitySel && densitySel.options.length === 3) {
    densitySel.options[0].textContent = t('densityCompact');
    densitySel.options[1].textContent = t('densityNormal');
    densitySel.options[2].textContent = t('densityLarge');
  }

  const kindSel = document.getElementById('newKind');
  const prevKind = kindSel.value;
  kindSel.innerHTML = t('kinds')
    .map(([v, lbl]) => `<option value="${v}">${lbl}</option>`)
    .join('');
  kindSel.value = prevKind || 'decision';

  const filterKindSel = document.getElementById('filterKind');
  const prevFilterKind = filterKindSel.value || 'all';
  filterKindSel.innerHTML = `<option value="all">${escapeHtml(t('allKinds'))}</option>` +
    t('kinds').map(([v]) => `<option value="${v}">${v}</option>`).join('');
  filterKindSel.value = prevFilterKind;

  const filterAgentSel = document.getElementById('filterAgent');
  if (filterAgentSel.options.length > 0) {
    filterAgentSel.options[0].textContent = t('allAgents');
  }
}

async function toggleLang() {
  lang = lang === 'ru' ? 'en' : 'ru';
  localStorage.setItem('aimem_lang', lang);
  applyTranslations();
  await refreshDashboard({ status: true, projects: true });
}

async function loadStatus() {
  const st = await invoke('get_status');
  isGoogleConnected = !!st.google_connected;
  const dot = document.getElementById('syncDot');
  const txt = document.getElementById('syncStatusText');
  const btn = document.getElementById('googleActionBtn');
  const logoutBtn = document.getElementById('googleLogoutBtn');
  const modalDot = document.getElementById('modalSyncDot');
  const modalStatus = document.getElementById('modalSyncStatus');
  const modalLastVal = document.getElementById('modalSyncLastVal');
  const modalErr = document.getElementById('modalSyncError');

  dot.classList.remove('ok', 'err');
  modalDot.classList.remove('ok', 'err');

  if (isGoogleConnected) {
    if (st.last_sync_error) {
      dot.classList.add('err');
      modalDot.classList.add('err');
      txt.textContent = t('syncErrorPrefix') + st.last_sync_error;
      modalErr.textContent = st.last_sync_error;
      modalErr.style.display = 'block';
    } else {
      dot.classList.add('ok');
      modalDot.classList.add('ok');
      txt.textContent = st.last_sync_at
        ? t('syncPrefix') + new Date(st.last_sync_at).toLocaleString()
        : t('googleConnected');
      modalErr.style.display = 'none';
    }
    modalStatus.textContent = `${t('googleConnected')} (${st.auto_sync !== false ? t('autoSyncActive') : t('autoSyncPaused')})`;
    modalLastVal.textContent = st.last_sync_at ? new Date(st.last_sync_at).toLocaleString() : t('syncNever');
    btn.textContent = t('syncNow');
    btn.classList.remove('primary');
    logoutBtn.style.display = 'inline-flex';
  } else {
    txt.textContent = t('googleDisconnected');
    modalStatus.textContent = t('googleDisconnected');
    modalLastVal.textContent = t('syncNever');
    modalErr.style.display = 'none';
    btn.textContent = t('connectGoogle');
    btn.classList.add('primary');
    logoutBtn.style.display = 'none';
  }
  if (st.version) {
    document.getElementById('appVersion').textContent = `v${st.version}`;
  }
  if (st.available_update) {
    showUpdateButton(st.available_update);
  }
  document.getElementById('cfgDevice').value = st.device_name || '';
  document.getElementById('cfgAutoSync').checked = st.auto_sync !== false;
  document.getElementById('cfgScanDirs').value = (st.scan_dirs || []).join('\n');
  document.getElementById('cfgContextMaxChars').value = st.context_max_chars || 12000;
}

async function handleGoogleAction() {
  if (isGoogleConnected) {
    await syncNow();
  } else {
    await authGoogle();
  }
}

function selectProject(projectId, { reloadProjects = false } = {}) {
  currentProjectId = projectId;
  setActiveProjectItem(projectId);
  refreshDashboard({ projects: reloadProjects, reset: true });
}

async function withBusyButton(btnOrId, fn, { busyText = null, restoreText = null } = {}) {
  const btn = typeof btnOrId === 'string' ? document.getElementById(btnOrId) : btnOrId;
  if (btn) {
    btn.disabled = true;
    if (busyText !== null) btn.textContent = busyText;
  }
  try {
    return await fn();
  } finally {
    if (btn) {
      btn.disabled = false;
      if (restoreText !== null) {
        const next = typeof restoreText === 'function' ? restoreText() : restoreText;
        if (next !== null && (busyText === null || btn.textContent === busyText)) {
          btn.textContent = next;
        }
      }
    }
  }
}

async function loadProjects() {
  const projects = await invoke('list_projects');
  graphProjectChanged(projects);
  const list = document.getElementById('projectList');
  list.innerHTML = '';

  const allEl = document.createElement('div');
  allEl.className = 'project-item' + (currentProjectId === 'all' ? ' active' : '');
  allEl.dataset.projectId = 'all';
  allEl.innerHTML = `<div><div class="project-name">${escapeHtml(t('allProjects'))}</div><div class="project-sub">${escapeHtml(t('allProjectsSub'))}</div></div>`;
  allEl.onclick = () => selectProject('all');
  list.appendChild(allEl);

  for (const p of projects) {
    const el = document.createElement('div');
    el.className = 'project-item' + (currentProjectId === p.id ? ' active' : '');
    el.dataset.projectId = p.id;
    el.innerHTML = `
      <div style="min-width:0">
        <div class="project-name">${escapeHtml(p.name)}</div>
        <div class="project-sub">${escapeHtml(p.id)}</div>
      </div>
      <span class="badge">${p.count}</span>
    `;
    el.onclick = () => selectProject(p.id);
    list.appendChild(el);
  }

  const bulkProjSel = document.getElementById('bulkProjectSelect');
  if (bulkProjSel) {
    const prev = bulkProjSel.value;
    const ids = new Set(['global', ...projects.map((p) => p.id)]);
    bulkProjSel.innerHTML = [...ids].map((id) => `<option value="${escapeHtml(id)}">${escapeHtml(id)}</option>`).join('');
    if (prev && ids.has(prev)) bulkProjSel.value = prev;
  }
}

function formatBytes(bytes) {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${bytes} B`;
}

function approxTokens(chars) {
  return Math.max(1, Math.round(chars / 3.5));
}

function toggleUiPref(key) {
  uiPrefs[key] = !uiPrefs[key];
  saveUiPrefs();
  applyUiPrefs();
}

function toggleCompactCards() {
  toggleUiPref('compactCards');
}

function toggleAnalyticsCollapse() {
  toggleUiPref('analyticsCollapsed');
}

function toggleBreakdowns() {
  breakdownOpen = !breakdownOpen;
  document.getElementById('analyticsBreakdown').style.display = breakdownOpen ? 'grid' : 'none';
  document.getElementById('toggleBreakdownBtn').textContent = t(breakdownOpen ? 'hideBreakdowns' : 'showBreakdowns');
}

function selectAccentPreset(accent) {
  uiPrefs.accent = accent;
  applyUiPrefs();
}

function switchSettingsTab(tab) {
  if (tab === 'storage') loadStorage();
  document.querySelectorAll('.settings-tab').forEach((btn) => {
    btn.classList.toggle('active', btn.dataset.tab === tab);
  });
  document.querySelectorAll('.settings-pane').forEach((pane) => {
    pane.classList.toggle('active', pane.dataset.pane === tab);
  });
}

function filterByKindFromAnalytics(kind) {
  const sel = document.getElementById('filterKind');
  sel.value = sel.value === kind ? 'all' : kind;
  resetAndLoadMemories();
}

function filterByAgentFromAnalytics(agent) {
  const sel = document.getElementById('filterAgent');
  if ([...sel.options].some((o) => o.value === agent)) {
    sel.value = sel.value === agent ? 'all' : agent;
    resetAndLoadMemories();
  }
}

async function compactDatabase() {
  await withBusyButton('compactDbBtn', async () => {
    try {
      const rep = await invoke('compact_db');
      toast(`${t('compactDone')}: ${formatBytes(rep.size_before)} -> ${formatBytes(rep.size_after)}`);
      await loadAnalytics();
    } catch (e) {
      toast(String(e));
    }
  });
}

async function loadAnalytics() {
  if (!uiPrefs.showAnalytics) return;
  try {
    const a = await invoke('get_analytics', {
      projectId: currentProjectId === 'all' ? null : currentProjectId,
    });
    const isAll = currentProjectId === 'all';
    document.getElementById('analyticsSub').textContent = t(isAll ? 'analyticsSubAll' : 'analyticsSubProj');
    document.getElementById('analyticsDbBadge').textContent =
      `${a.active_count} ${t('entriesShort')} · ${formatBytes(a.db_size_bytes)} · ${a.deleted_count} ${t('tombstonesShort')}`;

    const budgetLabel = document.getElementById('budgetMeterLabel');
    const budgetValue = document.getElementById('budgetMeterValue');
    const budgetTrack = document.getElementById('budgetMeterTrack');
    const warnEl = document.getElementById('budgetOmittedWarn');

    if (isAll) {
      budgetLabel.textContent = t('allStorageLabel');
      budgetValue.textContent = `${a.total_chars.toLocaleString()} ${t('charsShort')} (~${approxTokens(a.total_chars).toLocaleString()} ${t('tokensApprox')})`;
      budgetTrack.innerHTML = `<div class="meter-seg" style="width:100%;background:var(--accent);"></div>`;
      warnEl.style.display = 'none';
    } else {
      budgetLabel.textContent = t('contextBudgetLabel');
      const used = a.used_chars;
      const limit = a.context_limit_chars || 12000;
      const pct = Math.min(100, (used / limit) * 100);
      const gPct = Math.min(100, (a.global_context_chars / limit) * 100);
      const pPct = Math.min(100 - gPct, (a.project_context_chars / limit) * 100);
      budgetValue.textContent = `${used.toLocaleString()} / ${limit.toLocaleString()} ${t('charsShort')} (~${approxTokens(used).toLocaleString()} ${t('tokensApprox')}) · ${pct.toFixed(1)}%`;
      budgetTrack.innerHTML = `
        <div class="meter-seg" style="width:${gPct}%;background:var(--green);" title="Global: ${a.global_context_chars} ${t('charsShort')}"></div>
        <div class="meter-seg" style="width:${pPct}%;background:var(--accent);" title="Project: ${a.project_context_chars} ${t('charsShort')}"></div>
      `;
      warnEl.style.display = 'block';
      warnEl.className = pct >= uiPrefs.budgetWarnPct ? 'analytics-warn' : 'analytics-note';
      warnEl.textContent = [
        a.saved_chars ? t('savedChars') + a.saved_chars.toLocaleString() : '',
        a.context_omitted ? t('omittedWarn') + a.context_omitted : '',
      ].filter(Boolean).join(' · ');
      if (!warnEl.textContent) warnEl.style.display = 'none';
    }

    const totalChars = Math.max(1, a.total_chars);
    document.getElementById('typesMeterValue').textContent =
      `${a.active_count} ${t('entriesShort')} · ${a.total_chars.toLocaleString()} ${t('charsShort')}`;

    const trackEl = document.getElementById('typesMeterTrack');
    const legendEl = document.getElementById('analyticsLegend');
    trackEl.innerHTML = a.by_kind
      .map((item) => {
        const pct = (item.chars / totalChars) * 100;
        const color = KIND_COLORS[item.key] || 'var(--muted)';
        return `<div class="meter-seg" style="width:${pct}%;background:${color};" title="${escapeHtml(item.key)}: ${item.count} (${pct.toFixed(1)}%)" data-analytics-kind="${escapeHtml(item.key)}"></div>`;
      })
      .join('');

    legendEl.innerHTML = a.by_kind
      .map((item) => {
        const pct = ((item.chars / totalChars) * 100).toFixed(1);
        const color = KIND_COLORS[item.key] || 'var(--muted)';
        return `<span class="legend-item" data-analytics-kind="${escapeHtml(item.key)}"><span class="dot" style="background:${color};"></span><strong>${escapeHtml(item.key)}</strong> ${item.count} (${pct}%)</span>`;
      })
      .join('');

    const bdEl = document.getElementById('analyticsBreakdown');
    const renderBreakdownCol = (title, items, dataAttr, prefix = '') => `
      <div class="breakdown-col">
        <h4>${escapeHtml(title)}</h4>
        ${items.map((item) => `
          <div class="breakdown-row" ${dataAttr}="${escapeHtml(item.key)}">
            <span>${prefix}${escapeHtml(item.key)}</span>
            <span>${item.count} ${escapeHtml(t('entriesShort'))} · ${item.chars.toLocaleString()}</span>
          </div>
        `).join('')}
      </div>
    `;
    let bdHtml = renderBreakdownCol(
      t('agentsBreakdownLabel'),
      a.by_agent,
      'data-analytics-agent',
      '@'
    );
    if (isAll && a.top_projects.length) {
      bdHtml += renderBreakdownCol(
        t('topProjectsLabel'),
        a.top_projects,
        'data-analytics-project'
      );
    }
    bdEl.innerHTML = bdHtml;
  } catch (e) {
    console.error('analytics error', e);
  }
}

function debouncedLoadMemories() {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(resetAndLoadMemories, 180);
}

async function resetAndLoadMemories() {
  currentOffset = 0;
  await loadMemories(false);
}

async function loadMoreMemories() {
  currentOffset += PAGE_SIZE;
  await loadMemories(true);
}

function renderMarkdownSafe(raw) {
  if (!uiPrefs.renderMarkdown) {
    return escapeHtml(raw);
  }
  const codeBlocks = [];
  let text = String(raw).replace(/```([a-zA-Z0-9_-]*)\n?([\s\S]*?)```/g, (_, _lang, code) => {
    const idx = codeBlocks.length;
    codeBlocks.push(`<pre><code>${escapeHtml(code.trimEnd())}</code></pre>`);
    return `\u0000CODEBLOCK${idx}\u0000`;
  });

  const lines = text.split(/\r?\n/);
  const out = [];
  let inList = false;
  for (const line of lines) {
    if (line.includes('\u0000CODEBLOCK')) {
      if (inList) {
        out.push('</ul>');
        inList = false;
      }
      out.push(line);
      continue;
    }
    const trimmed = line.trim();
    const hMatch = /^(#{1,3})\s+(.+)$/.exec(trimmed);
    if (hMatch) {
      if (inList) {
        out.push('</ul>');
        inList = false;
      }
      const lvl = hMatch[1].length;
      out.push(`<h${lvl}>${formatInlineMd(hMatch[2])}</h${lvl}>`);
      continue;
    }
    const liMatch = /^[-*]\s+(.+)$/.exec(trimmed);
    if (liMatch) {
      if (!inList) {
        out.push('<ul>');
        inList = true;
      }
      out.push(`<li>${formatInlineMd(liMatch[1])}</li>`);
      continue;
    }
    if (inList) {
      out.push('</ul>');
      inList = false;
    }
    if (trimmed === '') {
      out.push('');
    } else {
      out.push(`<p>${formatInlineMd(line)}</p>`);
    }
  }
  if (inList) out.push('</ul>');

  let html = out.join('');
  codeBlocks.forEach((block, i) => {
    html = html.replace(`\u0000CODEBLOCK${i}\u0000`, block);
  });
  return html;
}

function formatInlineMd(s) {
  return escapeHtml(s)
    .replace(/`([^`]+)`/g, '<code>$1</code>')
    .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>')
    .replace(/\*([^*]+)\*/g, '<em>$1</em>');
}

function updateBulkBar() {
  const bar = document.getElementById('bulkBar');
  if (!bar) return;
  if (selectedIds.size > 0) {
    bar.style.display = 'flex';
    document.getElementById('bulkCount').textContent = t('selectedCount') + selectedIds.size;
  } else {
    bar.style.display = 'none';
  }
}

function toggleSelectMemory(id, checked) {
  if (checked) selectedIds.add(id);
  else selectedIds.delete(id);
  updateBulkBar();
}

function clearSelection() {
  selectedIds.clear();
  document.querySelectorAll('.card-select-cb').forEach((cb) => {
    cb.checked = false;
  });
  updateBulkBar();
}

async function bulkDeleteSelected() {
  if (!selectedIds.size) return;
  try {
    const n = await invoke('bulk_delete_memories', { ids: [...selectedIds] });
    toast(`${t('deleted')}: ${n}`);
    selectedIds.clear();
    updateBulkBar();
    await refreshDashboard({ projects: true });
  } catch (e) {
    toast(String(e));
  }
}

async function bulkChangeKind() {
  if (!selectedIds.size) return;
  const kind = document.getElementById('bulkKindSelect').value;
  try {
    const n = await invoke('bulk_update_memories', { ids: [...selectedIds], kind, projectId: null });
    toast(`${t('saved')}: ${n}`);
    clearSelection();
    await refreshDashboard();
  } catch (e) {
    toast(String(e));
  }
}

async function bulkMoveProject() {
  if (!selectedIds.size) return;
  const projectId = document.getElementById('bulkProjectSelect').value;
  try {
    const n = await invoke('bulk_update_memories', { ids: [...selectedIds], kind: null, projectId });
    toast(`${t('saved')}: ${n}`);
    clearSelection();
    await refreshDashboard({ projects: true });
  } catch (e) {
    toast(String(e));
  }
}

function closeToolModal() {
  document.getElementById('toolModal').classList.remove('open');
}

async function copyToolModalText() {
  if (!toolModalCopyPayload) return;
  try {
    await navigator.clipboard.writeText(toolModalCopyPayload);
    toast(t('copied'));
  } catch (e) {
    toast(String(e));
  }
}

async function openDuplicatesFinder() {
  try {
    const groups = await invoke('find_duplicates', {
      projectId: currentProjectId === 'all' ? null : currentProjectId,
    });
    const bodyHtml = !groups.length
      ? `<div style="color:var(--muted);font-size:13px;">${escapeHtml(t('noDuplicates'))}</div>`
      : groups.map((g) => `
        <div class="dup-group-card">
          <div style="display:flex;justify-content:space-between;margin-bottom:6px;">
            <span class="badge">${escapeHtml(g.reason === 'exact' ? t('dupExact') : t('dupSimilar'))}</span>
            <span class="memory-time">${g.memories.length} ${escapeHtml(t('entriesShort'))}</span>
          </div>
          ${g.memories.map((m) => `
            <div class="preview-item-row" style="margin-top:6px;display:flex;justify-content:space-between;gap:10px;align-items:flex-start;">
              <div style="min-width:0;flex:1;">
                <div><span class="pill kind-${escapeHtml(m.kind)}">${escapeHtml(m.kind)}</span> <span class="badge">${escapeHtml(m.project_id)}</span> <span class="memory-time">${new Date(m.updated_at).toLocaleString()}</span></div>
                <div style="margin-top:4px;white-space:pre-wrap;">${escapeHtml(m.content)}</div>
              </div>
              <button class="btn-sm danger" data-delete-dup="${escapeHtml(m.id)}">${escapeHtml(t('delete'))}</button>
            </div>
          `).join('')}
        </div>
      `).join('');
    openToolModal({ title: t('findDuplicatesBtn'), bodyHtml });
  } catch (e) {
    toast(String(e));
  }
}

async function deleteDuplicateItem(id) {
  await deleteMemory(id);
  await openDuplicatesFinder();
}

async function runDoctorCheck() {
  const box = document.getElementById('doctorResults');
  box.style.display = 'flex';
  try {
    const checks = await invoke('run_doctor');
    box.innerHTML = checks.map((c) => `
      <div class="doctor-row">
        <div class="status-line" style="font-size:12px;color:var(--text);">
          <span class="dot ${c.status === 'ok' ? 'ok' : c.status === 'warn' ? 'warn' : 'err'}"></span>
          <strong>${escapeHtml(c.name)}</strong>
        </div>
        <span style="color:var(--muted);font-size:12px;text-align:right;">${escapeHtml(c.detail)}</span>
      </div>
    `).join('');
  } catch (e) {
    toast(String(e));
  }
}

function filterByTag(tag) {
  const inp = document.getElementById('searchInput');
  inp.value = inp.value.trim() === tag ? '' : tag;
  resetAndLoadMemories();
}

function renderMemoryCard(m) {
  const card = document.createElement('div');
  card.className = 'memory-card';
  card.dataset.cardId = m.id;
  const tagsHtml = m.tags
    ? m.tags
        .split(',')
        .map((x) => x.trim())
        .filter(Boolean)
        .map((x) => `<span class="badge tag-btn" data-tag="${escapeHtml(x)}">#${escapeHtml(x)}</span>`)
        .join('')
    : '';
  const bodyClass = uiPrefs.renderMarkdown ? 'memory-body md-body' : 'memory-body';
  const checked = selectedIds.has(m.id) ? 'checked' : '';
  card.innerHTML = `
    <div class="memory-meta">
      <div class="pills">
        <input type="checkbox" class="card-select-cb" data-select-id="${escapeHtml(m.id)}" ${checked} />
        <span class="pill kind-${escapeHtml(m.kind)}">${escapeHtml(m.kind)}</span>
        <span class="badge">${escapeHtml(m.project_id)}</span>
        <span class="badge">@${escapeHtml(m.source_agent)}</span>
        ${tagsHtml}
      </div>
      <div style="display:flex;align-items:center;gap:8px;">
        <span class="memory-time">${new Date(m.updated_at).toLocaleString()}</span>
        <button style="padding:3px 8px;font-size:11px;" data-edit-id="${escapeHtml(m.id)}">${escapeHtml(t('edit'))}</button>
        <button class="danger" style="padding:3px 8px;font-size:11px;" data-delete-id="${escapeHtml(m.id)}">${escapeHtml(t('delete'))}</button>
      </div>
    </div>
    <div class="${bodyClass}">${renderMarkdownSafe(m.content)}</div>
  `;
  return card;
}

function openInlineEdit(id) {
  const m = loadedMemoriesMap.get(id);
  const card = document.querySelector(`[data-card-id="${CSS.escape(id)}"]`);
  if (!m || !card) return;
  const kindOptions = t('kinds')
    .map(([v]) => `<option value="${v}"${v === m.kind ? ' selected' : ''}>${v}</option>`)
    .join('');
  card.innerHTML = `
    <div style="display:flex;flex-direction:column;gap:8px;">
      ${policyFields(m.tags || '')}
      <textarea class="edit-content" style="min-height:80px;">${escapeHtml(m.content)}</textarea>
      <div class="composer-row">
        <select class="edit-kind">${kindOptions}</select>
        <input class="edit-tags" value="${escapeHtml(regularTags(m.tags || ''))}" placeholder="${escapeHtml(t('tagsPh'))}" style="flex:1;" />
        <button data-cancel-edit="${escapeHtml(m.id)}">${escapeHtml(t('cancel'))}</button>
        <button class="primary" data-save-edit="${escapeHtml(m.id)}">${escapeHtml(t('save'))}</button>
      </div>
    </div>
  `;
}

async function saveInlineEdit(id) {
  const card = document.querySelector(`[data-card-id="${CSS.escape(id)}"]`);
  if (!card) return;
  const content = card.querySelector('.edit-content').value.trim();
  if (!content) return toast(t('enterText'));
  const kind = card.querySelector('.edit-kind').value;
  const status = card.querySelector('.edit-status').value;
  const priority = card.querySelector('.edit-priority').value;
  const tags = [
    card.querySelector('.edit-tags').value.trim(),
    card.querySelector('.edit-pin').checked ? 'pinned' : '',
    status === 'active' ? '' : 'status:' + status,
    priority === '3' ? '' : 'importance:' + priority,
  ].filter(Boolean).join(', ');
  try {
    const updated = await invoke('update_memory', { id, kind, content, tags });
    if (updated) {
      loadedMemoriesMap.set(id, updated);
      card.replaceWith(renderMemoryCard(updated));
      await loadAnalytics();
    } else {
      await resetAndLoadMemories();
    }
    toast(t('saved'));
  } catch (e) {
    toast(String(e));
  }
}

async function loadMemories(append = false) {
  const q = document.getElementById('searchInput').value.trim();
  const kind = document.getElementById('filterKind').value;
  const agent = document.getElementById('filterAgent').value;
  const sort = document.getElementById('sortSelect').value;
  const items = await invoke('list_memories', {
    projectId: currentProjectId === 'all' ? null : currentProjectId,
    query: q || null,
    kind: kind === 'all' ? null : kind,
    agent: agent === 'all' ? null : agent,
    sort: sort || null,
    limit: PAGE_SIZE,
    offset: currentOffset,
  });
  const box = document.getElementById('memoriesList');
  if (!append) {
    box.innerHTML = '';
    loadedMemoriesMap.clear();
  }

  if (!append && !items.length) {
    box.innerHTML = `<div style="color:var(--muted);font-size:13px;padding:16px;">${escapeHtml(t('noMemories'))}</div>`;
    document.getElementById('loadMoreBtn').style.display = 'none';
    return;
  }

  for (const m of items) {
    loadedMemoriesMap.set(m.id, m);
    box.appendChild(renderMemoryCard(m));
  }
  document.getElementById('loadMoreBtn').style.display = items.length >= PAGE_SIZE ? 'inline-flex' : 'none';
}

async function addMemory() {
  const content = document.getElementById('newContent').value.trim();
  if (!content) return toast(t('enterText'));
  const projectId = currentProjectId === 'all' ? 'global' : currentProjectId;
  try {
    await invoke('add_memory', {
      projectId,
      kind: document.getElementById('newKind').value,
      content,
      tags: document.getElementById('newTags').value,
      sourceAgent: document.getElementById('newAgent').value,
    });
    document.getElementById('newContent').value = '';
    document.getElementById('newTags').value = '';
    toast(t('saved'));
    await refreshDashboard({ projects: true });
  } catch (e) {
    toast(String(e));
  }
}

async function deleteMemory(id) {
  try {
    await invoke('delete_memory', { id });
    toast(t('deleted'));
    await refreshDashboard({ projects: true });
  } catch (e) {
    toast(String(e));
  }
}

async function importMemories() {
  try {
    const res = await invoke('import_memories', { projectsDir: null });
    toast(`+${res.memories_imported} (${res.projects_touched} projects)`);
    await refreshDashboard({ projects: true });
  } catch (e) {
    toast(String(e));
  }
}

async function syncNow() {
  const btn = document.getElementById('googleActionBtn');
  const prev = btn.textContent;
  await withBusyButton(btn, async () => {
    try {
      const res = await invoke('sync_now');
      toast(`+${res.merged.memories_added} / ~${res.merged.memories_updated}`);
      await refreshDashboard({ status: true, projects: true });
    } catch (e) {
      toast(String(e));
      await loadStatus();
    }
  }, { busyText: t('syncing'), restoreText: prev });
}

async function openSettings() {
  try {
    const [autostart, inbox] = await Promise.all([invoke('get_autostart'), invoke('get_inbox_settings')]);
    document.getElementById('cfgAutostart').checked = autostart;
    document.getElementById('inboxDirectory').value = cleanRoot(inbox.directory);
    document.getElementById('inboxProjects').value = inbox.projects.join('\n');
    document.getElementById('optShowAnalytics').checked = uiPrefs.showAnalytics;
    document.getElementById('optCompactCards').checked = uiPrefs.compactCards;
    document.getElementById('optRenderMarkdown').checked = uiPrefs.renderMarkdown;
    document.getElementById('optBudgetWarn').value = String(uiPrefs.budgetWarnPct);
    document.getElementById('optDensity').value = uiPrefs.density;
    document.getElementById('doctorResults').style.display = 'none';
    applyUiPrefs();
    document.getElementById('settingsModal').classList.add('open');
    if (document.getElementById('tabNavStorage').classList.contains('active')) loadStorage();
  } catch (err) {
    toast(String(err));
  }
}

async function importInbox() {
  await withBusyButton('importInboxBtn', async () => {
    try {
      const report = await invoke('import_inbox_now');
      const labels = {
        imported: 'inboxImported',
        duplicates: 'inboxDuplicates',
        skipped: 'inboxSkipped',
        invalid: 'inboxInvalid',
        pending: 'inboxPending',
      };
      toast(Object.entries(labels).map(([key, label]) => `${t(label)} ${report[key]}`).join(' · '));
      if (report.imported) {
        await loadProjects();
        await loadMemories();
      }
    } catch (err) {
      toast(String(err));
    }
  });
}

function closeSettings() {
  document.getElementById('settingsModal').classList.remove('open');
}

async function disconnectGoogle() {
  await invoke('disconnect_google');
  toast(t('signedOut'));
  await loadStatus();
}

async function saveSettings() {
  await withBusyButton('saveCfgBtn', async () => {
    try {
      const scanDirs = document.getElementById('cfgScanDirs').value.split(/[\r\n,;]+/)
        .map((value) => value.trim()).filter(Boolean);
      const projects = document.getElementById('inboxProjects').value.split(/\r?\n/)
        .map((value) => value.trim()).filter(Boolean);

      await invoke('save_inbox_settings', {
        directory: document.getElementById('inboxDirectory').value,
        projects,
      });
      await invoke('save_settings', {
        deviceName: document.getElementById('cfgDevice').value,
        googleClientId: null,
        googleClientSecret: null,
        autoSync: document.getElementById('cfgAutoSync').checked,
        scanDirs,
        contextMaxChars: Number(document.getElementById('cfgContextMaxChars').value) || 12000,
      });
      await invoke('set_autostart', {
        enabled: document.getElementById('cfgAutostart').checked,
      });

      uiPrefs.showAnalytics = document.getElementById('optShowAnalytics').checked;
      uiPrefs.compactCards = document.getElementById('optCompactCards').checked;
      const mdChanged = uiPrefs.renderMarkdown !== document.getElementById('optRenderMarkdown').checked;
      uiPrefs.renderMarkdown = document.getElementById('optRenderMarkdown').checked;
      uiPrefs.budgetWarnPct = Number(document.getElementById('optBudgetWarn').value) || 80;
      uiPrefs.density = document.getElementById('optDensity').value || 'normal';
      saveUiPrefs();
      applyUiPrefs();

      toast(t('settingsSaved'));
      closeSettings();
      await loadStatus();
      await loadAnalytics();
      if (mdChanged) await loadMemories();
    } catch (err) {
      toast(String(err));
    }
  });
}

async function authGoogle() {
  await withBusyButton('googleActionBtn', async () => {
    try {
      await invoke('auth_google');
      toast(t('googleOk'));
      closeSettings();
      await loadStatus();
      await syncNow();
    } catch (e) {
      toast(String(e));
      await loadStatus();
    }
  }, { busyText: t('waitingBrowser') });
}

function showUpdateButton(version) {
  if (!version) return;
  availableUpdateVersion = version;
  const btn = document.getElementById('updateBtn');
  btn.textContent = t('updateTo') + version;
  btn.style.display = 'inline-flex';
}

async function checkForUpdates() {
  await withBusyButton('checkUpdateBtn', async () => {
    try {
      const version = await invoke('check_update');
      if (version) {
        showUpdateButton(version);
        toast(t('updateAvailable') + version);
      } else {
        toast(t('upToDate'));
      }
    } catch (e) {
      toast(t('updateErr') + e);
    }
  }, { busyText: t('checkingUpdates'), restoreText: () => t('checkUpdateBtn') });
}

async function installUpdate() {
  await withBusyButton('updateBtn', async () => {
    try {
      await invoke('install_update');
    } catch (e) {
      toast(t('updateErr') + e);
    }
  }, {
    busyText: t('updating'),
    restoreText: () => (availableUpdateVersion ? t('updateTo') + availableUpdateVersion : t('updateTo')),
  });
}

function escapeHtml(str) {
  return String(str).replace(/[&<>"']/g, (c) => HTML_ESCAPE_MAP[c]);
}

(async () => {
  document.getElementById('analyticsPanel').addEventListener('click', (e) => {
    const kindEl = e.target.closest('[data-analytics-kind]');
    if (kindEl) return filterByKindFromAnalytics(kindEl.dataset.analyticsKind);
    const agentEl = e.target.closest('[data-analytics-agent]');
    if (agentEl) return filterByAgentFromAnalytics(agentEl.dataset.analyticsAgent);
    const projEl = e.target.closest('[data-analytics-project]');
    if (projEl) return selectProject(projEl.dataset.analyticsProject, { reloadProjects: true });
  });
  document.getElementById('toolModalBody').addEventListener('click', (e) => {
    const dupBtn = e.target.closest('[data-delete-dup]');
    if (dupBtn) return deleteDuplicateItem(dupBtn.dataset.deleteDup);
  });
  document.getElementById('memoriesList').addEventListener('change', (e) => {
    const cb = e.target.closest('[data-select-id]');
    if (cb) toggleSelectMemory(cb.dataset.selectId, cb.checked);
  });
  document.getElementById('memoriesList').addEventListener('click', (e) => {
    const tagEl = e.target.closest('[data-tag]');
    if (tagEl) return filterByTag(tagEl.dataset.tag);
    const delBtn = e.target.closest('[data-delete-id]');
    if (delBtn) return deleteMemory(delBtn.dataset.deleteId);
    const editBtn = e.target.closest('[data-edit-id]');
    if (editBtn) return openInlineEdit(editBtn.dataset.editId);
    const saveBtn = e.target.closest('[data-save-edit]');
    if (saveBtn) return saveInlineEdit(saveBtn.dataset.saveEdit);
    const cancelBtn = e.target.closest('[data-cancel-edit]');
    if (cancelBtn) {
      const m = loadedMemoriesMap.get(cancelBtn.dataset.cancelEdit);
      const card = document.querySelector(`[data-card-id="${CSS.escape(cancelBtn.dataset.cancelEdit)}"]`);
      if (m && card) card.replaceWith(renderMemoryCard(m));
    }
  });
  document.addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && (e.key.toLowerCase() === 'k' || e.key.toLowerCase() === 'f')) {
      e.preventDefault();
      const search = document.getElementById('graphQuery') || document.getElementById('searchInput');
      search.focus();
      search.select();
    } else if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
      const active = document.activeElement;
      if (active && active.id === 'newContent') {
        e.preventDefault();
        addMemory();
      } else if (active && active.classList.contains('edit-content')) {
        const card = active.closest('[data-card-id]');
        if (card) {
          e.preventDefault();
          saveInlineEdit(card.dataset.cardId);
        }
      }
    } else if (e.key === 'Escape') {
      if (document.getElementById('toolModal').classList.contains('open')) {
        closeToolModal();
      } else if (document.getElementById('settingsModal').classList.contains('open')) {
        closeSettings();
      }
    }
  });
  applyTranslations();
  applyUiPrefs();
  await listen('update-available', (e) => showUpdateButton(e.payload));
  await listen('update-check-done', (e) => {
    if (e.payload) {
      showUpdateButton(e.payload);
      toast(t('updateAvailable') + e.payload);
    } else {
      toast(t('upToDate'));
    }
  });
  await listen('update-check-error', (e) => toast(t('updateErr') + e.payload));
  await refreshDashboard({ status: true, projects: true });
  await listen('memory-synced', () => refreshDashboard({ status: true, projects: true }));
})();
