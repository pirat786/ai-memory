// Rust source retrieval benchmark. Run via aimem benchmark --ab <suite.json>.
const fs = require('node:fs');
const { spawnSync } = require('node:child_process');
const [exe, suitePath, runs, output, variant] = process.argv.slice(1);
const { roots, tasks, calls } = JSON.parse(fs.readFileSync(suitePath, 'utf8'));
const rows = [];
const counts = new Map();

function run(bin, args, input, standalone = false) {
  const env = { ...process.env };
  if (standalone) env.AIMEM_NO_DAEMON = '1';
  const r = spawnSync(bin, args, { input, encoding: 'utf8', windowsHide: true, env, maxBuffer: 32 << 20 });
  if (r.error) throw r.error;
  if (r.status !== 0 && !(bin === 'rg' && r.status === 1)) throw Error(r.stderr || args.join(' '));
  return r.stdout.replace(/\r/g, '');
}

function rg(pattern) {
  return run('rg', ['--no-config', '--path-separator', '/', '-n', '-g', '*.rs', '-e', pattern, '--', ...roots])
    .trimEnd().split('\n').filter(Boolean);
}

function location(line) {
  return line.match(/^(.+?\.rs:\d+)(?:[:\s]|$)/)?.[1];
}

function rankedSearch(query) {
  const words = (query.toLowerCase().match(/[\p{L}\p{N}_]+/gu) || [])
    .filter(x => x.length > 2 && !['the','for','into','between','since','from','with'].includes(x))
    .map(x => x.replace(/ies$/, 'y').replace(/s$/, ''));
  if (!words.length) return [];
  return rg('(?i)\\bfn \\w*(?:' + words.join('|') + ')\\w*').map(line => {
    const name = line.match(/\bfn (\w+)/)?.[1] || '';
    const path = line.split(':')[0];
    const score = words.reduce((v,w) => v + (name.includes(w) ? 3 : 0) + (path.includes(w) ? 1 : 0), 0);
    return { line, score };
  }).sort((a,b) => b.score - a.score || a.line.localeCompare(b.line)).slice(0,6).map(x => x.line);
}

// Resolve reviewed source anchors before the timed runs, independently of both search engines.
function callSites(files) {
  return Object.entries(files).flatMap(([file, anchors]) => {
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
    const sites = [];
    lines.forEach((s,i) => {
      if (anchors.includes(s.trim())) sites.push(file + ':' + (i+1));
    });
    for (const a of new Set(anchors)) {
      if (lines.filter(s => s.trim() === a).length !== anchors.filter(s => s === a).length)
        throw Error('Stale or ambiguous source anchor: ' + file + ' ' + a);
    }
    return sites;
  });
}

function measure(type, q, mode, round, truth) {
  const start = performance.now();
  let text, actual;
  if (mode === 'rg') {
    const lines = type === 'find' ? rankedSearch(q) :
      rg('\\b' + q + '\\s*\\(').filter(s => !s.includes('fn ' + q));
    text = lines.length ? lines.join('\n') + '\n' : '';
    actual = lines.map(location);
  } else if (type === 'find') {
    const args = ['task', q, '--budget', '1200'];
    if (variant === 'code') args.push('--code-only');
    text = run(exe, args, undefined, mode === 'standalone');
    if (text.includes('Index unavailable:')) throw Error('Index unavailable for ' + q);
    actual = (text.match(/## Code\n([\s\S]*?)(?=## |$)/)?.[1] || '')
      .split('\n').map(location).filter(Boolean).slice(0,6);
  } else {
    text = run(exe, ['code', 'callers', q]);
    actual = text.split('\n').filter(s => s.startsWith('caller ')).map(s => s.split(/  +/).at(-1));
  }
  const ms = +(performance.now() - start).toFixed(2);
  const hit = new Set(actual.filter(x => truth.includes(x))).size;
  rows.push({ type, q, mode, round, ms, hit, returned: actual.length, expected: truth.length,
    rank: actual.findIndex(x => truth.includes(x)) + 1, actual, truth, text });
}

const defs = rg('\\bfn \\w+');
const cases = tasks.map(([query, symbol]) => {
  const truth = defs.filter(s => s.match(/\bfn (\w+)/)?.[1] === symbol).map(location);
  if (truth.length !== 1) throw Error('Expected one definition for ' + symbol);
  return ['find', query, truth];
});
for (const [symbol, files] of Object.entries(calls)) {
  if (!/^\w+$/.test(symbol)) throw Error('Invalid symbol');
  cases.push(['calls', symbol, callSites(files)]);
}
if (!cases.length || !(Number(runs) >= 1)) throw Error('Expected cases and at least one run');
const status = () => run(exe, ['daemon', 'status']);
const before = status();
const daemon = before.includes('Daemon running') && !process.env.AIMEM_NO_DAEMON;
for (let round = 0; round < Number(runs); round++) {
  cases.forEach(([type,q,truth], i) => {
    const modes = ['rg', type === 'find' && daemon ? 'daemon' : 'aimem'];
    if (type === 'find' && daemon && !round) modes.push('standalone');
    if ((round + (type === 'find' ? i : 0)) % 2) modes.reverse();
    for (const mode of modes) measure(type, q, mode, round, truth);
  });
}
const after = status();
// Tokenization must not affect retrieval timing. Never persist raw memory text.
for (const row of rows) {
  if (!counts.has(row.text)) counts.set(row.text, Number(run(exe, ['tokens'], row.text)));
  row.tokens = counts.get(row.text);
  delete row.text;
}
const summary = [];
for (const key of new Set(rows.map(r => [r.type, r.mode, r.round ? 'repeat' : 'first'].join('/')))) {
  const group = rows.filter(r => [r.type, r.mode, r.round ? 'repeat' : 'first'].join('/') === key);
  const times = group.map(r => r.ms).sort((a,b) => a-b);
  const n = times.length;
  const sum = k => group.reduce((v,r) => v+r[k], 0);
  summary.push({ key, n, medianMs: (times[(n-1)>>1] + times[n>>1])/2, totalMs: +sum('ms').toFixed(2),
    tokens: sum('tokens'), first: group.filter(r => r.rank === 1).length,
    hit: sum('hit'), expected: sum('expected'), returned: sum('returned') });
}
const report = { variant, before, after, summary, rows };
if (output) fs.writeFileSync(output, JSON.stringify(report, null, 2) + '\n');
console.log(JSON.stringify(process.argv.includes('--json') ? report : summary, null, 2));
