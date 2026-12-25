async function openHealth() {
  try {
    const report = await invoke('memory_health');
    const metrics = ['active', 'untagged', 'long', 'inactive', 'empty', 'missing_summary'];
    const cards = metrics.map(key =>
      `<div><strong>${report[key]}</strong>${escapeHtml(t('health_' + key))}</div>`
    ).join('');
    const pairs = rows => rows.map(([a, b]) => escapeHtml(a + ' → ' + b)).join('\n') || '—';
    document.getElementById('toolModalTitle').textContent = t('health');
    document.getElementById('toolModalCopyBtn').style.display = 'none';
    document.getElementById('toolModalBody').innerHTML = `
      <div class="health-grid">${cards}</div>
      <h3>${escapeHtml(t('healthPairs'))}</h3>
      <pre class="health-links">${pairs(report.candidates)}</pre>
      <h3>${escapeHtml(t('healthLinks'))}</h3>
      <pre class="health-links">${pairs(Object.entries(report.links))}</pre>
      <p>${escapeHtml(t('policyHelp'))}</p>`;
    document.getElementById('toolModal').classList.add('open');
  } catch (e) { toast(String(e)); }
}

async function openContextPreview() {
  try {
    const res = await invoke('preview_context', {
      query: document.getElementById('searchInput').value.trim(),
      projectId: currentProjectId === 'all' ? null : currentProjectId,
    });
    toolModalCopyPayload = res.rendered;
    document.getElementById('toolModalTitle').textContent = t('previewContextBtn');
    document.getElementById('toolModalCopyBtn').style.display = 'inline-flex';
    const pct = ((res.used_chars / Math.max(1, res.limit_chars)) * 100).toFixed(1);
    const itemsHtml = res.entries
      .filter((e) => e.truncated || e.omitted)
      .map((e) => `
        <div class="preview-item-row ${e.omitted ? 'omitted' : 'truncated'}">
          <strong>[${escapeHtml(e.kind)}] ${escapeHtml(e.project_id)}</strong> · ${e.omitted ? escapeHtml(t(e.reason) || t('previewOmitted')) : escapeHtml(t('previewTruncated'))} (${e.chars} ${escapeHtml(t('charsShort'))})
          <div style="color:var(--muted);margin-top:3px;">${escapeHtml(e.snippet.slice(0, 180))}</div>
        </div>
      `).join('');
    document.getElementById('toolModalBody').innerHTML = `
      <div class="status-line" style="font-size:12px;">
        <span>${escapeHtml(t('previewSummary'))}: <strong>${res.used_chars.toLocaleString()} / ${res.limit_chars.toLocaleString()}</strong> ${escapeHtml(t('charsShort'))} (${pct}%) · Global: ${res.global_used_chars} · Project: ${res.project_used_chars} · ${escapeHtml(t('previewTruncated'))}: ${res.truncated_count} · ${escapeHtml(t('previewOmitted'))}: ${res.omitted_count}</span>
      </div>
      <pre class="context-pre">${escapeHtml(res.rendered)}</pre>
      ${itemsHtml}
    `;
    document.getElementById('toolModal').classList.add('open');
  } catch (e) {
    toast(String(e));
  }
}

function policyFields(raw) {
  const tags = raw.split(/[, ]+/);
  const option = (value, label, selected) =>
    `<option value="${value}"${selected ? ' selected' : ''}>${escapeHtml(label)}</option>`;
  const options = ['active', 'resolved', 'archived', 'obsolete'].map(v =>
    option(v, t('policy_' + v), tags.includes('status:' + v))).join('');
  const priorities = [1, 2, 3, 4, 5].map(v =>
    option(v, String(v), tags.includes('importance:' + v) ||
      (v === 3 && !tags.some(tag => /^importance:[1-5]$/.test(tag))))).join('');
  return `<div class="composer-row">
    <label><input type="checkbox" class="edit-pin" ${tags.includes('pinned') ? 'checked' : ''}> ${escapeHtml(t('policy_pin'))}</label>
    <select class="edit-status" aria-label="${escapeHtml(t('policy_status'))}">${options}</select>
    <label>${escapeHtml(t('policy_priority'))} <select class="edit-priority">${priorities}</select></label>
  </div>`;
}

function regularTags(raw) {
  return raw.split(',').map(part => part.trim().split(/ +/).filter(tag =>
    !/^(pinned|status:(active|resolved|archived|obsolete)|importance:[1-5])$/.test(tag)
  ).join(' ')).filter(Boolean).join(', ');
}
