// Embedded in aimem. Only load the parser, never the graph backend or project modules.
const fs = require('node:fs');
const path = require('node:path');
const base = process.argv[1];
const grammars = require(path.join(base, 'grammars.js'));
const { extractFromSource } = require(path.join(base, 'tree-sitter.js'));

function candidates(files) {
  const root = fs.realpathSync('.');
  const selected = [];
  let remaining = 8 * 1024 * 1024;
  for (const file of files) {
    try {
      const absolute = fs.realpathSync(file);
      const relative = path.relative(root, absolute);
      if (relative.startsWith('..') || path.isAbsolute(relative)) continue;
      const stat = fs.statSync(absolute);
      if (!stat.isFile() || stat.size > Math.min(remaining, 1024 * 1024)) continue;
      const lang = grammars.detectLanguage(file);
      if (!grammars.isLanguageSupported(lang)) continue;
      selected.push({file, absolute, lang});
      remaining -= stat.size;
    } catch { /* A file may disappear between Git and parsing. */ }
  }
  return selected;
}

// The Python extractor omits module initializers such as HOST = detect_host_env().
function pythonInitializers(source, edges) {
  const tree = grammars.getParser('python')?.parse(source);
  if (!tree) return;
  try {
    const stack = [tree.rootNode];
    while (stack.length) {
      const node = stack.pop();
      if (['function_definition', 'class_definition', 'lambda'].includes(node.type)) continue;
      if (node.type === 'call') {
        const name = node.childForFieldName('function');
        const target = name?.type === 'attribute' ? name.childForFieldName('attribute') : name;
        if (target?.type === 'identifier') {
          edges.push(['<module>', '<module>', target.text, node.startPosition.row + 1]);
        }
      }
      stack.push(...node.namedChildren);
    }
  } finally { tree.delete(); }
}

// Index identifiers and line numbers only. Do not retain source, literals or docstrings.
function label(value) {
  return typeof value === 'string' && value.length <= 240 && !/[\x00-\x1f\x60'"]/.test(value);
}

async function analyze(files) {
  const selected = candidates(files);
  await grammars.loadGrammarsForLanguages([...new Set(selected.map(f => f.lang))]);
  const results = [];
  for (const {file, absolute, lang} of selected) {
    try {
      const source = fs.readFileSync(absolute, 'utf8');
      const parsed = extractFromSource(file, source, lang);
      const byId = new Map(parsed.nodes.map(n => [n.id, n]));
      const nodes = [], edges = [];
      for (const n of parsed.nodes) {
        if (['file', 'import'].includes(n.kind) || !n.name || !label(n.name)) continue;
        nodes.push([n.name, label(n.qualifiedName) ? n.qualifiedName : n.name, n.kind, n.startLine]);
      }
      for (const ref of parsed.unresolvedReferences || []) {
        if (ref.referenceKind !== 'calls') continue;
        const from = byId.get(ref.fromNodeId);
        if (!from || !label(from.name)) continue;
        const target = ref.referenceName.split(/::|\.|->/).pop();
        if (!target || !/^[\p{L}\p{N}_$]+$/u.test(target)) continue;
        edges.push([from.name, label(from.qualifiedName) ? from.qualifiedName : from.name, target, ref.line]);
      }
      if (lang === 'python') pythonInitializers(source, edges);
      results.push({file, nodes, edges});
    } catch { /* Missing files are reported as skipped and retried on refresh. */ }
  }
  return results;
}

analyze(JSON.parse(fs.readFileSync(0, 'utf8')))
  .then(rows => process.stdout.write(JSON.stringify(rows)))
  .catch(() => { process.exitCode = 1; });
