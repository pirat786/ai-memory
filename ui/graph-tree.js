const graphTreeState = {
  project: null,
  data: null,
  root: null,
  expandedDirs: new Set(),
  expandedFiles: new Set(),
  fileCache: new Map(),
  loadingFiles: new Set(),
  filter: '',
  activeFile: null,
  activeSymbol: null,
  allExpanded: false,
};

function kindMeta(kind) {
  switch (kind) {
    case 'function': return { short: 'fn', cls: 'k-fn' };
    case 'method': return { short: 'm', cls: 'k-method' };
    case 'class': return { short: 'cls', cls: 'k-class' };
    case 'struct': return { short: 'st', cls: 'k-struct' };
    case 'interface':
    case 'trait': return { short: 'if', cls: 'k-iface' };
    case 'enum': return { short: 'en', cls: 'k-enum' };
    case 'type': return { short: 'tp', cls: 'k-type' };
    case 'object': return { short: 'obj', cls: 'k-class' };
    case 'const': return { short: 'val', cls: 'k-type' };
    case 'module': return { short: 'mod', cls: 'k-mod' };
    default: return { short: String(kind || 'sym').slice(0, 3), cls: 'k-other' };
  }
}

function resetGraphTree(projectId) {
  graphTreeState.project = projectId;
  graphTreeState.data = null;
  graphTreeState.root = null;
  graphTreeState.expandedDirs = new Set();
  graphTreeState.expandedFiles = new Set();
  graphTreeState.fileCache = new Map();
  graphTreeState.loadingFiles = new Set();
  graphTreeState.filter = '';
  graphTreeState.activeFile = null;
  graphTreeState.activeSymbol = null;
  graphTreeState.allExpanded = false;
}

function buildFolderTree(files) {
  const root = { name: '', path: '', dirs: new Map(), files: [], fileCount: 0, symbolCount: 0, callCount: 0 };
  for (const f of files || []) {
    const parts = f.path.split('/').filter(Boolean);
    const fileName = parts.pop() || f.path;
    let node = root;
    node.fileCount++;
    node.symbolCount += f.symbol_count;
    node.callCount += f.call_count;
    let acc = '';
    for (const seg of parts) {
      acc = acc ? `${acc}/${seg}` : seg;
      let child = node.dirs.get(seg);
      if (!child) {
        child = { name: seg, path: acc, dirs: new Map(), files: [], fileCount: 0, symbolCount: 0, callCount: 0 };
        node.dirs.set(seg, child);
      }
      child.fileCount++;
      child.symbolCount += f.symbol_count;
      child.callCount += f.call_count;
      node = child;
    }
    node.files.push({ ...f, name: fileName });
  }
  return root;
}

function setGraphTreeData(projectId, data) {
  resetGraphTree(projectId);
  graphTreeState.data = data;
  graphTreeState.root = buildFolderTree(data.files);
  const topDirs = [...graphTreeState.root.dirs.values()];
  if (topDirs.length <= 6) {
    for (const d of topDirs) {
      graphTreeState.expandedDirs.add(d.path);
      if (data.files.length <= 30) {
        for (const sub of d.dirs.values()) graphTreeState.expandedDirs.add(sub.path);
      }
    }
  }
}

function collectAllDirPaths(node, out) {
  for (const d of node.dirs.values()) {
    out.push(d.path);
    collectAllDirPaths(d, out);
  }
  return out;
}

function renderTreeFileSymbols(filePath, depth) {
  if (graphTreeState.loadingFiles.has(filePath) && !graphTreeState.fileCache.has(filePath)) {
    return `<div class="tree-empty" style="padding-left:${depth * 12 + 22}px">${t('gLoading')}</div>`;
  }
  const syms = graphTreeState.fileCache.get(filePath);
  if (!syms) return '';
  if (!syms.length) {
    return `<div class="tree-empty" style="padding-left:${depth * 12 + 22}px">${t('gNoSymbolsInFile')}</div>`;
  }
  return syms.map(s => {
    const km = kindMeta(s.kind);
    const active = graphTreeState.activeSymbol === s.name ? ' active' : '';
    const rel = (s.incoming || s.outgoing)
      ? `<span class="tree-counts"><em>←${s.incoming}</em><i>→${s.outgoing}</i></span>`
      : '';
    return `<button type="button" class="tree-row tree-sym${active}" data-symbol="${escapeHtml(s.name)}" data-sym-file="${escapeHtml(filePath)}" style="padding-left:${depth * 12 + 18}px" title="${escapeHtml(s.label)} (${escapeHtml(s.kind)}) :${s.line}">
      <span class="kind-badge ${km.cls}">${km.short}</span>
      <span class="tree-label">${escapeHtml(s.name)}</span>
      <span class="tree-line">:${s.line}</span>
      ${rel}
    </button>`;
  }).join('');
}

function renderTreeNode(node, depth, filter) {
  const dirs = [...node.dirs.values()].sort((a, b) => a.name.localeCompare(b.name));
  const files = [...node.files].sort((a, b) => a.name.localeCompare(b.name));
  let html = '';

  for (const d of dirs) {
    const inner = renderTreeNode(d, depth + 1, filter);
    if (filter && !inner && !d.path.toLowerCase().includes(filter)) continue;
    const expanded = filter ? true : graphTreeState.expandedDirs.has(d.path);
    html += `<div class="tree-dir-group">
      <button type="button" class="tree-row tree-dir" data-dir="${escapeHtml(d.path)}" aria-expanded="${expanded}" style="padding-left:${depth * 12 + 6}px" title="${escapeHtml(d.path)}">
        <span class="tree-caret">${expanded ? '▾' : '▸'}</span>
        <span class="tree-label">${escapeHtml(d.name)}</span>
        <span class="tree-meta">${d.fileCount} · ${d.symbolCount}</span>
      </button>
      ${expanded ? inner : ''}
    </div>`;
  }

  for (const f of files) {
    if (filter && !f.path.toLowerCase().includes(filter)) continue;
    const expanded = graphTreeState.expandedFiles.has(f.path);
    const active = graphTreeState.activeFile === f.path ? ' active' : '';
    html += `<div class="tree-file-group">
      <button type="button" class="tree-row tree-file${active}" data-file="${escapeHtml(f.path)}" aria-expanded="${expanded}" style="padding-left:${depth * 12 + 6}px" title="${escapeHtml(f.path)}">
        <span class="tree-caret">${f.symbol_count ? (expanded ? '▾' : '▸') : '·'}</span>
        <span class="tree-label">${escapeHtml(f.name)}</span>
        <span class="tree-meta">${f.symbol_count}</span>
      </button>
      ${expanded ? renderTreeFileSymbols(f.path, depth + 1) : ''}
    </div>`;
  }
  return html;
}

function renderGlobalTreePane() {
  const pane = graphEl('graphTreePane');
  if (!pane || !graphTreeState.data || !graphTreeState.root) return;
  const filter = graphTreeState.filter.trim().toLowerCase();
  const prevInput = graphEl('treeFilter');
  const hadFocus = prevInput && document.activeElement === prevInput;
  const caretPos = hadFocus ? prevInput.selectionStart : null;

  const hubs = (graphTreeState.data.hubs || []).slice(0, 8);
  const hubsHtml = hubs.length ? `<details class="tree-hubs" open>
    <summary>${t('gTopHubs')} <span>${hubs.length}</span></summary>
    <div class="tree-hub-list">${hubs.map(h => {
      const km = kindMeta(h.kind);
      const active = graphTreeState.activeSymbol === h.name ? ' active' : '';
      return `<button type="button" class="tree-hub${active}" data-symbol="${escapeHtml(h.name)}" data-sym-file="${escapeHtml(h.file)}" title="${escapeHtml(h.file)}:${h.line}">
        <span class="kind-badge ${km.cls}">${km.short}</span>
        <span class="tree-label">${escapeHtml(h.name)}</span>
        <span class="tree-counts"><em>←${h.incoming}</em><i>→${h.outgoing}</i></span>
      </button>`;
    }).join('')}</div>
  </details>` : '';

  const treeHtml = renderTreeNode(graphTreeState.root, 0, filter) ||
    `<div class="tree-empty">${t('gEmpty')}</div>`;

  pane.innerHTML = `<div class="tree-head">
      <b>${t('gTreeTitle')}</b>
      <button type="button" class="btn-link" data-tree-toggle="1">${t(graphTreeState.allExpanded ? 'gCollapseAll' : 'gExpandAll')}</button>
    </div>
    <input id="treeFilter" class="tree-filter" type="search" placeholder="${t('gTreeFilter')}" aria-label="${t('gTreeFilter')}" value="${escapeHtml(graphTreeState.filter)}" autocomplete="off">
    ${hubsHtml}
    <div class="tree-scroll">${treeHtml}</div>`;

  const input = graphEl('treeFilter');
  if (input) {
    input.oninput = e => {
      graphTreeState.filter = e.target.value;
      renderGlobalTreePane();
    };
    if (hadFocus) {
      input.focus();
      if (caretPos != null) input.setSelectionRange(caretPos, caretPos);
    }
  }
}

function collectOverviewModules(files) {
  const map = new Map();
  for (const f of files || []) {
    const parts = f.path.split('/').filter(Boolean);
    let key = '(root)';
    if (parts.length > 1) {
      const first = parts[0];
      if (['crates', 'packages', 'apps', 'services', 'src'].includes(first) && parts.length >= 3) {
        key = `${first}/${parts[1]}`;
      } else {
        key = first;
      }
    }
    let m = map.get(key);
    if (!m) {
      m = { key, files: 0, symbols: 0, calls: 0 };
      map.set(key, m);
    }
    m.files++;
    m.symbols += f.symbol_count;
    m.calls += f.call_count;
  }
  return [...map.values()].sort((a, b) => b.calls - a.calls || b.symbols - a.symbols || a.key.localeCompare(b.key));
}

function renderProjectOverview(target) {
  const data = graphTreeState.data;
  if (!target || !data) return;
  graphObserver.disconnect();
  graphTreeState.activeFile = null;
  graphTreeState.activeSymbol = null;
  graphState.current = '';
  graphState.focus = '';
  if (graphEl('graphQuery')) graphEl('graphQuery').value = '';
  renderGlobalTreePane();

  const modules = collectOverviewModules(data.files);
  const edges = data.module_edges || [];
  const hubs = data.hubs || [];

  target.innerHTML = `<div class="graph-overview">
    <div class="graph-metrics overview-metrics">
      <div><b>${data.total_files.toLocaleString()}</b><small>${t('gFiles')}</small></div>
      <div><b>${data.total_symbols.toLocaleString()}</b><small>${t('gSymbols')}</small></div>
      <div><b>${data.total_calls.toLocaleString()}</b><small>${t('gCalls')}</small></div>
      <div><b>${modules.length.toLocaleString()}</b><small>${t('gModules')}</small></div>
    </div>

    <section class="overview-section">
      <h3>${t('gModules')}</h3>
      <div class="overview-modules">${modules.map(m => {
        const isRoot = m.key === '(root)';
        return `<button type="button" class="module-card" ${isRoot ? '' : `data-focus-dir="${escapeHtml(m.key)}"`}>
          <b>${escapeHtml(m.key)}</b>
          <small>${m.files} ${t('gFiles').toLowerCase()} · ${m.symbols} ${t('gSymbols').toLowerCase()} · ${m.calls} ${t('gCalls').toLowerCase()}</small>
        </button>`;
      }).join('')}</div>
    </section>

    ${edges.length ? `<section class="overview-section">
      <h3>${t('gModuleLinks')}</h3>
      <div class="overview-edges">${edges.slice(0, 14).map(e =>
        `<div class="edge-pill">
          <button type="button" class="edge-mod" data-focus-dir="${escapeHtml(e.from)}">${escapeHtml(e.from)}</button>
          <span class="edge-arrow">→</span>
          <button type="button" class="edge-mod" data-focus-dir="${escapeHtml(e.to)}">${escapeHtml(e.to)}</button>
          <span class="edge-count">${e.count}</span>
        </div>`
      ).join('')}</div>
    </section>` : ''}

    ${hubs.length ? `<section class="overview-section">
      <h3>${t('gCoreSymbols')}</h3>
      <div class="overview-hubs">${hubs.map(h => {
        const km = kindMeta(h.kind);
        return `<button type="button" class="hub-card" data-symbol="${escapeHtml(h.name)}" data-sym-file="${escapeHtml(h.file)}">
          <div class="hub-top">
            <span class="kind-badge ${km.cls}">${km.short}</span>
            <b>${escapeHtml(h.label)}</b>
          </div>
          <small>${escapeHtml(h.file)}:${h.line}</small>
          <div class="hub-stats">
            <span class="in-pill">← ${h.incoming} ${t('gInShort')}</span>
            <span class="out-pill">→ ${h.outgoing} ${t('gOutShort')}</span>
          </div>
        </button>`;
      }).join('')}</div>
    </section>` : ''}
  </div>`;
}

function renderFileOverview(target, filePath, symbols) {
  if (!target) return;
  graphObserver.disconnect();
  graphState.focus = '';
  const list = symbols || [];
  target.innerHTML = `<div class="file-overview">
    <div class="graph-summary">
      <div><small>${t('gFileSymbols')} · ${list.length}</small><b class="file-title">${escapeHtml(filePath)}</b></div>
      <button type="button" class="btn-sm" data-overview="1">← ${t('gOverview')}</button>
    </div>
    ${list.length ? `<div class="overview-hubs">${list.map(s => {
      const km = kindMeta(s.kind);
      return `<button type="button" class="hub-card" data-symbol="${escapeHtml(s.name)}" data-sym-file="${escapeHtml(filePath)}">
        <div class="hub-top">
          <span class="kind-badge ${km.cls}">${km.short}</span>
          <b>${escapeHtml(s.label)}</b>
        </div>
        <small>${escapeHtml(s.kind)} · :${s.line}</small>
        <div class="hub-stats">
          <span class="in-pill">← ${s.incoming} ${t('gInShort')}</span>
          <span class="out-pill">→ ${s.outgoing} ${t('gOutShort')}</span>
        </div>
      </button>`;
    }).join('')}</div>` : `<p>${t('gNoSymbolsInFile')}</p>`}
  </div>`;
}

async function ensureFileSymbols(filePath) {
  if (graphTreeState.fileCache.has(filePath)) return graphTreeState.fileCache.get(filePath);
  if (graphTreeState.loadingFiles.has(filePath)) return null;
  graphTreeState.loadingFiles.add(filePath);
  const projectId = graphTreeState.project;
  try {
    const syms = await invoke('graph_file', { projectId, path: filePath });
    if (graphTreeState.project !== projectId) return null;
    graphTreeState.fileCache.set(filePath, syms);
    return syms;
  } catch (e) {
    if (typeof toast === 'function') toast(String(e));
    return null;
  } finally {
    graphTreeState.loadingFiles.delete(filePath);
  }
}

async function handleTreeFileClick(filePath) {
  const alreadyOpen = graphTreeState.expandedFiles.has(filePath);
  if (alreadyOpen && graphTreeState.activeFile === filePath) {
    graphTreeState.expandedFiles.delete(filePath);
    renderGlobalTreePane();
    return;
  }
  graphTreeState.activeFile = filePath;
  graphTreeState.activeSymbol = null;
  graphTreeState.expandedFiles.add(filePath);
  renderGlobalTreePane();
  const syms = await ensureFileSymbols(filePath);
  if (graphTreeState.activeFile === filePath && syms) {
    renderGlobalTreePane();
    renderFileOverview(graphEl('graphBody'), filePath, syms);
  }
}

function handleTreeDirClick(dirPath) {
  if (graphTreeState.expandedDirs.has(dirPath)) graphTreeState.expandedDirs.delete(dirPath);
  else graphTreeState.expandedDirs.add(dirPath);
  renderGlobalTreePane();
}

function handleTreeToggleAll() {
  if (!graphTreeState.root) return;
  if (graphTreeState.allExpanded) {
    graphTreeState.expandedDirs.clear();
    graphTreeState.expandedFiles.clear();
    graphTreeState.allExpanded = false;
  } else {
    const allDirs = collectAllDirPaths(graphTreeState.root, []);
    for (const d of allDirs) graphTreeState.expandedDirs.add(d);
    graphTreeState.allExpanded = true;
  }
  renderGlobalTreePane();
}

function focusDirInTree(dirPath) {
  if (!dirPath || dirPath === '(root)') return;
  const parts = dirPath.split('/');
  let acc = '';
  for (const p of parts) {
    acc = acc ? `${acc}/${p}` : p;
    graphTreeState.expandedDirs.add(acc);
  }
  renderGlobalTreePane();
  const btn = document.querySelector(`.tree-dir[data-dir="${CSS.escape(dirPath)}"]`);
  if (btn) btn.scrollIntoView({ block: 'nearest' });
}

function revealSymbolInTree(filePath, symbolName) {
  if (filePath) {
    const parts = filePath.split('/');
    parts.pop();
    let acc = '';
    for (const p of parts) {
      acc = acc ? `${acc}/${p}` : p;
      graphTreeState.expandedDirs.add(acc);
    }
    graphTreeState.activeFile = filePath;
  }
  if (symbolName) graphTreeState.activeSymbol = symbolName;
  renderGlobalTreePane();
  const selector = symbolName
    ? `.tree-sym[data-symbol="${CSS.escape(symbolName)}"]`
    : (filePath ? `.tree-file[data-file="${CSS.escape(filePath)}"]` : null);
  const el = selector ? document.querySelector(selector) : null;
  if (el) el.scrollIntoView({ block: 'nearest' });
}
