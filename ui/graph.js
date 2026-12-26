const graphEl = id => document.getElementById(id);
const graphState = { projects: [], project: null, version: 0, history: [], loading: false };
let graphTimer;
const graphActive = () => document.querySelector('main').classList.contains('graph-open');
const cleanRoot = value => String(value || '').replace(/^\\\\\?\\/, '');
const graphName = id => graphState.projects.find(p => p.id === id)?.name || id.split('/').pop();

function graphLabels() {
  graphEl('memoryTab').textContent = t('gMemory');
  graphEl('graphTabLabel').textContent = t('gGraph');
  graphEl('tabNavStorage').textContent = t('gStorage');
  if (graphActive()) openGraph();
}

function graphProjectChanged(projects) {
  graphState.projects = projects;
  if (graphActive() && graphState.project !== currentProjectId) openGraph();
}

function graphTab(visible) {
  document.querySelector('main').classList.toggle('graph-open', visible);
  graphEl('memoryTab').setAttribute('aria-pressed', String(!visible));
  graphEl('graphTab').setAttribute('aria-pressed', String(visible));
  if (visible) openGraph();
  else {
    clearTimeout(graphTimer);
    graphState.version++;
    graphObserver.disconnect();
    graphEl('codeGraph').replaceChildren();
  }
}

function graphSizeList(indexes, removable) {
  return indexes.map(i => `<div class="graph-file">
    <button class="graph-choose" data-choose="${escapeHtml(i.project)}">
      <b>${escapeHtml(graphName(i.project))}</b>
      <small>${escapeHtml(i.project)}</small>
    </button>
    <strong>${formatBytes(i.bytes)}</strong>
    ${removable ? `<button type="button" class="danger btn-sm" data-clear="${escapeHtml(i.project)}">${t('gClear')}</button>` : ''}
  </div>`).join('');
}

function graphSelect(id) {
  currentProjectId = id;
  graphEl('settingsModal').classList.remove('open');
  graphTab(true);
  loadProjects();
  loadAnalytics();
  resetAndLoadMemories();
}

async function openGraph() {
  clearTimeout(graphTimer);
  const panel = graphEl('codeGraph');
  const id = currentProjectId;
  if (graphState.project !== id) graphState.current = "";
  graphState.project = id;
  graphState.history = [];
  const version = ++graphState.version;
  graphObserver.disconnect();
  panel.textContent = t('gLoading');
  try {
    if (['all','global'].includes(id)) {
      const storage = await invoke('graph_storage');
      if (version !== graphState.version) return;
      panel.innerHTML = `<h2>${t('gGraph')}</h2><p>${t('gChoose')}</p>${graphSizeList(storage.indexes, false)}`;
      return;
    }
    const stats = await invoke('graph_status', {projectId:id});
    if (version !== graphState.version) return;
    graphState.updated = stats?.updated || null;
    const root = cleanRoot(stats?.root);
    panel.innerHTML = `
      <div class="graph-title"><h2>${escapeHtml(graphName(id))}</h2><span class="badge">Tree-sitter · ${t('gLocal')}</span></div>
      ${stats ? `<details class="graph-options"><summary>${t('gIndex')} · ${formatBytes(stats.bytes)}</summary><div class="graph-metrics">${[['files','gFiles'],['symbols','gSymbols'],['calls','gCalls']].map(([key,title]) =>
        `<div><b>${stats[key].toLocaleString()}</b><small>${t(title)}</small></div>`).join('')}
        <div><b>${formatBytes(stats.bytes)}</b><small>SQLite</small></div></div>` : `<p>${t('gFolderHelp')}</p>`}
      <form class="graph-bar" id="graphIndex">
        <input id="graphRoot" required aria-label="${t('gFolder')}" placeholder="${t('gFolder')}" value="${escapeHtml(root)}">
        <button class="${stats ? '' : 'primary'}" type="submit">${t(stats ? 'gRefresh' : 'gBuild')}</button>
      </form>
      <small id="graphNote">${stats ? new Date(stats.updated).toLocaleString() + ' · ' + t('gNotice') : ''}${stats?.skipped ? ' · '+t('gSkipped')+' '+stats.skipped : ''}</small>
      ${stats ? `</details><div class="graph-bar">
        <button id="graphBack" disabled>← ${t('gBack')}</button>
        <button id="graphOverviewBtn" type="button" data-overview="1">${t('gOverview')}</button>
        <input id="graphQuery" type="search" aria-label="${t('gSearch')}" placeholder="${t('gSearch')}" autocomplete="off">
      </div>
      <div class="graph-layout">
        <div class="graph-tree-pane" id="graphTreePane"></div>
        <div class="graph-stage" id="graphBody"></div>
      </div>` : ''}`;
    graphEl('graphIndex').onsubmit = event => {
      event.preventDefault();
      buildGraph(id, graphEl('graphRoot').value.trim());
    };
    if (stats) {
      graphEl('graphQuery').oninput = event => {
        clearTimeout(graphTimer);
        graphState.version++;
        const value = event.target.value.trim();
        graphTimer = setTimeout(() => {
          if (!value) renderProjectOverview(graphEl('graphBody'));
          else graphSearch(value);
        }, 200);
      };
      graphEl('graphBack').onclick = () => {
        const prev = graphState.history.pop() || '';
        if (!prev) renderProjectOverview(graphEl('graphBody'));
        else graphSearch(prev);
      };
      const treeData = await invoke('graph_tree', {projectId:id});
      if (version !== graphState.version) return;
      setGraphTreeData(id, treeData);
      renderGlobalTreePane();
      if (graphState.current) graphSearch(graphState.current);
      else renderProjectOverview(graphEl('graphBody'));
    }
  } catch (e) { if (version === graphState.version) panel.textContent = String(e); }
}

async function buildGraph(id, root) {
  if (graphState.loading) return;
  graphState.loading = true;
  const btn = graphEl('graphIndex').querySelector('button');
  btn.disabled = true;
  graphEl('graphNote').textContent = t('gBuilding');
  try {
    const report = await invoke('graph_index',{projectId:id,root,rebuild:false});
    if (graphActive() && currentProjectId === id) await openGraph();
    toast(`${t('gUpdated')} ${report.parsed} · ${t('gEvicted')} ${report.evicted.length}`);
  } catch (e) {
    if (btn.isConnected) graphEl('graphNote').textContent = String(e);
    else toast(String(e));
  } finally { graphState.loading = false; btn.disabled = false; }
}

function graphPages(key,total,offset) {
  if (total <= 6) return '';
  return `<div class="graph-pages">
    <button data-section="${key}" data-page="${offset-6}" ${offset ? '' : 'disabled'} aria-label="${t('gPrev')}">‹</button>
    ${offset+1}–${Math.min(total,offset+6)} / ${total}
    <button data-section="${key}" data-page="${offset+6}" ${offset+6 >= total ? 'disabled' : ''} aria-label="${t('gNext')}">›</button>
  </div>`;
}

function definitionList(data, offset) {
  return `<div class="graph-nodes">${data.definitions.map(d =>
    `<button class="graph-node" data-symbol="${escapeHtml(d.name)}" title="${escapeHtml(d.file)}:${d.line}">
      <b>${escapeHtml(d.label)}</b><small>${escapeHtml(d.file)}:${d.line}</small>
    </button>`).join('')}</div>${graphPages('definitions', data.matches, offset)}`;
}

function graphSection(key,data,offset) {
  const incoming = key === 'callers';
  const total = incoming ? data.caller_groups : data.callee_groups;
  graphState[key] = data[key];
  const cards = data[key].map((row, i) => {
    const lines = row.lines;
    const label = row.label === row.file ? t('gModule') : row.label;
    return `<button class="graph-node" data-side="${key}" data-idx="${i}" aria-pressed="false"
      title="${escapeHtml(row.file)} · ${lines.join(', ')}">
      <b>${escapeHtml(label)}</b>${lines.length > 1 ? `<i>×${lines.length}</i>` : ''}
      <small><span>${escapeHtml(row.file.split('/').pop())}</span><em>:${lines[0]}</em></small>
    </button>`;
  }).join('');
  return `<div class="graph-caption">${t(incoming ? 'gIncoming' : 'gOutgoing')}<span>${total}</span></div>
    <div class="graph-nodes">${cards || `<small>${t('gNoCalls')}</small>`}</div>${graphPages(key,total,offset)}`;
}

function graphInspect(node) {
  const detail = graphEl('graphDetail');
  if (!node || !detail) return;
  const {side,idx} = node.dataset;
  const row = graphState[side][idx];
  const label = row.label === row.file ? t('gModule') : row.label;
  const [from,to] = side === 'callers' ? [label,graphState.focus] : [graphState.focus,label];
  for (const other of document.querySelectorAll('.graph-node[data-side]')) {
    other.setAttribute('aria-pressed',String(other === node));
  }
  const lines = [...new Set(row.lines)];
  detail.innerHTML = `<div class="relation"><b>${escapeHtml(from)}</b> ${t('gCallsVerb')} <b>${escapeHtml(to)}</b>
    <small>${escapeHtml(row.file)} · ${t('gLines')} ${lines.join(', ')}</small></div>
    ${row.name === '<module>' || row.name === row.file ? '' :
      `<button data-symbol="${escapeHtml(row.name)}">${t('gFollow')} →</button>`}`;
  const svg = document.querySelector('.graph-map svg.graph-links');
  if (svg) {
    for (const edge of svg.querySelectorAll('path[data-edge-side]')) {
      edge.classList.toggle('selected', edge.dataset.edgeSide === side && edge.dataset.edgeIdx === idx);
    }
  } else {
    drawGraphLinks();
  }
  if (node === document.activeElement && !graphEl('graphDetail').matches(':hover')) {
    detail.scrollIntoView({block:'nearest'});
  }
}

function drawGraphLinks() {
  const box = document.querySelector('.graph-map');
  if (!box) return;
  box.querySelector('svg')?.remove();
  if (box.clientWidth <= 560) return;
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('class','graph-links');
  const area = box.getBoundingClientRect();
  const focus = box.querySelector('.graph-focus').getBoundingClientRect();
  const middle = focus.top + focus.height / 2 - area.top;
  for (const node of box.querySelectorAll('[data-side]')) {
    const incoming = node.dataset.side === 'callers';
    const active = node.getAttribute('aria-pressed') === 'true';
    const rect = node.getBoundingClientRect();
    const y = rect.top + rect.height/2 - area.top;
    const x1 = (incoming ? rect.right : focus.right) - area.left;
    const x2 = (incoming ? focus.left : rect.left) - area.left;
    const y1 = incoming ? y : middle;
    const y2 = incoming ? middle : y;
    const edge = document.createElementNS(svg.namespaceURI,'path');
    const bend = (x2-x1)*.65;
    edge.setAttribute('d',`M${x1} ${y1} C${x1+bend} ${y1} ${x2-bend} ${y2} ${x2} ${y2} m-5 -3 l5 3 -5 3`);
    edge.setAttribute('stroke', incoming ? 'var(--green)' : 'var(--purple)');
    edge.dataset.edgeSide = node.dataset.side;
    edge.dataset.edgeIdx = node.dataset.idx;
    if (active) edge.classList.add('selected');
    svg.append(edge);
  }
  box.prepend(svg);
}
const graphObserver = new ResizeObserver(drawGraphLinks);

function renderDiagram(target,result) {
  const selected = result.symbol;
  const ready = selected && (result.incoming || result.outgoing || result.exact);
  const def = result.exact ? result.definitions[0] : null;
  const title = result.example ? t('gExample') : t('gDefinition');
  const header = def && result.exact === 1 ? `${escapeHtml(def.file)}:${def.line}` :
    result.exact > 1 ? `${t('gAmbiguous')} ${result.exact}` : t('gExternal');
  const results = `<div id="graph-definitions">${definitionList(result,0)}</div>`;
  graphState.focus = selected;
  graphObserver.disconnect();
  if (!ready) {
    target.innerHTML = `<p>${t(result.matches ? 'gPick' : 'gEmpty')}</p>${results}`;
    return;
  }
  target.innerHTML = `<div class="graph-summary">
      <div><small>${title}</small></div>
      <small>${header}</small>
      <button type="button" class="btn-sm" data-overview="1">← ${t('gOverview')}</button></div>
    ${result.matches > 1 || (!result.exact && result.matches) ? `<details class="other-symbols"><summary>${t('gDefs')} · ${result.matches}</summary>${results}</details>` : ''}
    <div class="diagram-frame">
      <div class="graph-map">
        <div id="graph-callers">${graphSection('callers',result,0)}</div>
        <div class="graph-focus"><small>${t('gSelected')}</small><b>${escapeHtml(selected)}</b></div>
        <div id="graph-callees">${graphSection('callees',result,0)}</div>
      </div>
      <div id="graphDetail" aria-live="polite"></div>
    </div>
    <small class="graph-help">${t('gGuide')}</small>`;
  graphObserver.observe(target.querySelector('.graph-map'));
  graphInspect(target.querySelector('[data-side]'));
  if (typeof revealSymbolInTree === 'function') {
    revealSymbolInTree(def ? def.file : null, selected);
  }
}

async function graphSearch(value,section,offset=0) {
  clearTimeout(graphTimer);
  const target = graphEl('graphBody');
  if (!target) return;
  const version = ++graphState.version;
  graphEl('graphQuery').value = value;
  graphEl('graphBack').disabled = !graphState.history.length;
  try {
    const query = section && !value ? graphState.focus : value;
    const result = await invoke('graph_view',{projectId:currentProjectId,query,offset});
    if (version !== graphState.version) return;
    if (!section) {
      graphState.current = value;
      renderDiagram(target,result);
      return;
    }
    const panel = graphEl('graph-'+section);
    if (section === 'definitions') panel.innerHTML = definitionList(result,offset);
    else {
      panel.innerHTML = graphSection(section,result,offset);
      const firstNode = panel.querySelector('[data-side]');
      if (firstNode) graphInspect(firstNode);
      drawGraphLinks();
    }
  } catch (e) { if (version === graphState.version) target.textContent = String(e); }
}

async function loadStorage() {
  const el = graphEl('storagePanel');
  try {
    const s = await invoke('graph_storage');
    el.innerHTML = `<div class="graph-title"><h3>${t('gStorage')}</h3><b>${formatBytes(s.total)}</b></div>
      ${[['memory','gDatabase'],['wal','gWal'],['backups','gBackups'],['graphs','gGraphs']].map(([key,title]) =>
        `<div class="graph-usage">${t(title)}<strong>${formatBytes(s[key])}</strong></div>`).join('')}
      <progress value="${s.graphs}" max="${s.limit}"></progress>
      <div class="graph-bar"><label for="cacheLimit">${t('gLimit')}</label><input id="cacheLimit" type="number" min="16" max="8192" required value="${s.limit/1048576}">
      <button type="button" id="applyLimit">${t('gApply')}</button></div>
      <small>${t('gRetention')}</small>
      <div>${graphSizeList(s.indexes,true)}</div>`;
    graphEl('applyLimit').onclick = async () => {
      const field = graphEl('cacheLimit');
      if (!field.reportValidity()) return;
      const mib = Number(field.value);
      if (mib * 1048576 < s.graphs && !confirm(t('gConfirmLimit'))) return;
      try {
        const removed = await invoke('graph_limit',{mib});
        await loadStorage();
        if (graphActive() && removed.includes(currentProjectId)) openGraph();
        toast(t('gEvicted') + ' ' + removed.length);
      } catch (e) { toast(String(e)); }
    };
  } catch (e) { el.textContent = String(e); }
}

document.addEventListener('click',async event => {
  const button = event.target.closest('#codeGraph button, #storagePanel button');
  if (!button) return;
  const {symbol,page,section,choose,clear,dir,file,treeToggle,overview,focusDir} = button.dataset;
  if (choose) graphSelect(choose);
  if (overview) {
    const previous = graphEl('graphQuery')?.value || '';
    if (previous) graphState.history.push(previous);
    renderProjectOverview(graphEl('graphBody'));
  }
  if (dir) handleTreeDirClick(dir);
  if (file) handleTreeFileClick(file);
  if (treeToggle) handleTreeToggleAll();
  if (focusDir) focusDirInTree(focusDir);
  if (button.dataset.side) graphInspect(button);
  if (symbol) {
    const previous = graphEl('graphQuery').value;
    if (previous !== symbol) graphState.history.push(previous);
    graphSearch(symbol);
  }
  if (page) graphSearch(graphState.current,section,Number(page));
  if (clear && confirm(t('gConfirmClear')+' '+clear+'?')) {
    try {
      await invoke('graph_clear',{projectId:clear});
      await loadStorage();
      if (graphActive() && currentProjectId === clear) openGraph();
    } catch (e) { toast(String(e)); }
  }
});

window.addEventListener('focus', async () => {
  if (!graphActive() || graphState.loading || ['all', 'global'].includes(currentProjectId)) return;
  try {
    const st = await invoke('graph_status', { projectId: currentProjectId });
    if (st?.updated && st.updated !== graphState.updated) {
      openGraph();
    }
  } catch { /* Ignore transient status errors on window focus. */ }
});
