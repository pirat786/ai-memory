use super::engine::Parsed;
use std::collections::HashMap;
use std::path::Path;
use tree_sitter::{Node, Parser};

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub(super) enum Lang {
    Rust,
    Python,
    TypeScript,
    Tsx,
    JavaScript,
    Vue,
    Svelte,
    Go,
    C,
    Cpp,
    Java,
    CSharp,
    Ruby,
    Php,
}

fn detect(path: &str) -> Option<Lang> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some(Lang::Rust),
        "py" => Some(Lang::Python),
        "ts" => Some(Lang::TypeScript),
        "tsx" => Some(Lang::Tsx),
        "js" | "jsx" | "mjs" | "cjs" => Some(Lang::JavaScript),
        "vue" => Some(Lang::Vue),
        "svelte" => Some(Lang::Svelte),
        "go" => Some(Lang::Go),
        "c" | "h" => Some(Lang::C),
        "cpp" | "cc" | "hpp" => Some(Lang::Cpp),
        "java" => Some(Lang::Java),
        "cs" => Some(Lang::CSharp),
        "rb" => Some(Lang::Ruby),
        "php" => Some(Lang::Php),
        _ => None,
    }
}

pub(super) fn supports(path: &str) -> bool {
    detect(path).is_some()
}

fn ts_language(lang: Lang) -> Option<tree_sitter::Language> {
    Some(match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
        Lang::C => tree_sitter_c::LANGUAGE.into(),
        Lang::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        Lang::Java => tree_sitter_java::LANGUAGE.into(),
        Lang::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
        Lang::Ruby => tree_sitter_ruby::LANGUAGE.into(),
        Lang::Php => tree_sitter_php::LANGUAGE_PHP.into(),
        Lang::Vue | Lang::Svelte => return None,
    })
}

fn label_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 240
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, '`' | '\'' | '"'))
}

fn callee_ok(s: &str) -> bool {
    label_ok(s)
        && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        && !matches!(
            s,
            "if" | "for"
                | "while"
                | "switch"
                | "catch"
                | "return"
                | "sizeof"
                | "typeof"
                | "super"
                | "this"
                | "self"
                | "Self"
        )
}

fn text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    source.get(node.byte_range()).unwrap_or("")
}

fn line_of(node: Node<'_>, line_offset: u32) -> u32 {
    (node.start_position().row as u32).saturating_add(line_offset).saturating_add(1)
}

fn end_line_of(node: Node<'_>, line_offset: u32) -> u32 {
    let start = line_of(node, line_offset);
    (node.end_position().row as u32)
        .saturating_add(line_offset)
        .saturating_add(1)
        .max(start)
}

fn sep_for(lang: Lang) -> &'static str {
    match lang {
        Lang::Rust | Lang::Cpp | Lang::Php => "::",
        _ => ".",
    }
}

fn qualified_name(containers: &[String], name: &str, lang: Lang) -> String {
    if containers.is_empty() {
        return name.to_string();
    }
    let sep = sep_for(lang);
    let q = format!("{}{sep}{name}", containers.join(sep));
    if label_ok(&q) {
        q
    } else {
        name.to_string()
    }
}

fn last_ident_segment(raw: &str) -> &str {
    raw.rsplit("::")
        .next()
        .unwrap_or(raw)
        .rsplit('.')
        .next()
        .unwrap_or(raw)
        .rsplit("->")
        .next()
        .unwrap_or(raw)
        .trim()
}

fn extract_script_blocks(source: &str) -> Vec<(Lang, &str, u32)> {
    let lower = source.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut blocks = Vec::new();
    let mut cursor = 0;

    while let Some(rel_start) = lower[cursor..].find("<script") {
        let tag_start = cursor + rel_start;
        let after_kw = tag_start + "<script".len();
        if let Some(&next) = bytes.get(after_kw) {
            if !next.is_ascii_whitespace() && next != b'>' {
                cursor = after_kw;
                continue;
            }
        }
        let Some(rel_gt) = lower[after_kw..].find('>') else {
            break;
        };
        let gt_pos = after_kw + rel_gt;
        // Skip self-closing <script ... />
        if gt_pos > after_kw && bytes[gt_pos - 1] == b'/' {
            cursor = gt_pos + 1;
            continue;
        }
        let open_tag = &lower[tag_start..=gt_pos];
        let body_start = gt_pos + 1;
        let Some(rel_end) = lower[body_start..].find("</script") else {
            break;
        };
        let body_end = body_start + rel_end;
        let lang = if open_tag.contains("lang=\"tsx\"") || open_tag.contains("lang='tsx'") {
            Lang::Tsx
        } else if open_tag.contains("lang=\"ts\"") || open_tag.contains("lang='ts'") {
            Lang::TypeScript
        } else {
            Lang::JavaScript
        };
        let line_offset = source[..body_start].bytes().filter(|&b| b == b'\n').count() as u32;
        blocks.push((lang, &source[body_start..body_end], line_offset));
        let Some(rel_close_gt) = lower[body_end..].find('>') else {
            break;
        };
        cursor = body_end + rel_close_gt + 1;
    }

    blocks
}

#[derive(Debug, Clone)]
pub(super) struct NodeContract {
    pub label: String,
    pub name: String,
    pub kind: String,
    pub line: u32,
    pub end_line: u32,
    pub signature: String,
    pub doc_lead: String,
    pub shape: String,
    pub arity_min: Option<u32>,
    pub arity_max: Option<u32>,
    pub sig_hash: [u8; 32],
}

#[derive(Debug, Clone)]
pub(super) struct TypeRef {
    pub src: String,
    pub dst_type: String,
    pub line: u32,
}

struct Walker<'a> {
    file: &'a str,
    source: &'a str,
    lang: Lang,
    line_offset: u32,
    containers: Vec<String>,
    callables: Vec<(String, String)>,
    nodes: &'a mut Vec<(String, String, String, u32)>,
    node_ends: &'a mut Vec<u32>,
    edges: &'a mut Vec<(String, String, String, u32)>,
    edge_args: &'a mut Vec<Option<u32>>,
    contracts: &'a mut Vec<NodeContract>,
    type_refs: &'a mut Vec<TypeRef>,
    seen_type_refs: std::collections::HashSet<(String, String)>,
}

fn collapse_ws_clip(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut s: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn strip_comment_markers(raw: &str) -> String {
    let mut best = "";
    for line in raw.lines() {
        let t = line
            .trim()
            .trim_start_matches("///")
            .trim_start_matches("//!")
            .trim_start_matches("//")
            .trim_start_matches("/**")
            .trim_start_matches("/*")
            .trim_end_matches("*/")
            .trim_start_matches('*')
            .trim_start_matches('#')
            .trim();
        if !t.is_empty() && !t.starts_with("@param") && !t.starts_with("@return") {
            best = t;
            break;
        }
    }
    collapse_ws_clip(best, 160)
}

fn extract_doc_lead(node: Node<'_>, source: &str) -> String {
    let mut prev = node.prev_sibling();
    let mut comment_lines: Vec<String> = Vec::new();
    let mut skipped_attrs = 0usize;
    while let Some(sib) = prev {
        let k = sib.kind();
        if k.contains("comment") {
            let cleaned = strip_comment_markers(text(sib, source));
            if !cleaned.is_empty() {
                comment_lines.push(cleaned);
            }
            if comment_lines.len() >= 2 {
                break;
            }
            prev = sib.prev_sibling();
        } else if (k == "attribute_item" || k == "decorator" || k == "modifiers") && skipped_attrs < 4 {
            skipped_attrs += 1;
            prev = sib.prev_sibling();
        } else {
            break;
        }
    }
    if let Some(first) = comment_lines.last() {
        return first.clone();
    }
    if let Some(body) = node.child_by_field_name("body") {
        if let Some(first) = body.named_child(0) {
            if first.kind() == "expression_statement" {
                if let Some(snode) = first.named_child(0) {
                    if snode.kind() == "string" {
                        let raw = text(snode, source).trim_matches(|c| c == '"' || c == '\'');
                        return strip_comment_markers(raw);
                    }
                }
            }
        }
    }
    String::new()
}

fn extract_signature(node: Node<'_>, source: &str, kind: &str) -> String {
    let body_start = node
        .child_by_field_name("body")
        .map(|b| b.start_byte())
        .unwrap_or_else(|| node.end_byte());
    let start = node.start_byte();
    let slice = source.get(start..body_start.max(start)).unwrap_or("");
    let header = if matches!(kind, "function" | "method") {
        slice.trim().trim_end_matches('{').trim_end_matches(':').trim()
    } else {
        slice
            .split(['{', ';'])
            .next()
            .unwrap_or(slice)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
    };
    collapse_ws_clip(header, 240)
}

fn extract_shape(node: Node<'_>, source: &str, kind: &str) -> String {
    if !matches!(kind, "struct" | "enum" | "interface" | "class" | "type") {
        return String::new();
    }
    if kind == "type" {
        return collapse_ws_clip(text(node, source), 260);
    }
    let Some(body) = node.child_by_field_name("body") else {
        return String::new();
    };
    let mut items = Vec::new();
    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        let ck = child.kind();
        if ck.contains("comment") || ck.contains("function") || ck.contains("method") {
            continue;
        }
        if matches!(
            ck,
            "field_declaration"
                | "enum_variant"
                | "property_signature"
                | "public_field_definition"
                | "field_definition"
                | "property_declaration"
                | "method_signature"
                | "function_signature_item"
                | "expression_statement"
                | "type_alias_declaration"
        ) || kind == "enum"
        {
            let cleaned = collapse_ws_clip(text(child, source).trim_end_matches([',', ';']), 60);
            if !cleaned.is_empty() {
                items.push(cleaned);
            }
            if items.len() >= 12 {
                break;
            }
        }
    }
    collapse_ws_clip(&items.join("; "), 420)
}

fn extract_arity(node: Node<'_>, source: &str, kind: &str) -> (Option<u32>, Option<u32>) {
    if !matches!(kind, "function" | "method") {
        return (None, None);
    }
    let params_node = node
        .child_by_field_name("parameters")
        .or_else(|| {
            let mut c = node.walk();
            let found = node
                .named_children(&mut c)
                .find(|ch| matches!(ch.kind(), "parameters" | "formal_parameters" | "parameter_list"));
            found
        });
    let Some(pnode) = params_node else {
        return (None, None);
    };
    let mut min = 0u32;
    let mut max = 0u32;
    let mut variadic = false;
    let mut idx = 0usize;
    let mut cursor = pnode.walk();
    for child in pnode.named_children(&mut cursor) {
        let ck = child.kind();
        if ck.contains("comment") || ck == "self_parameter" {
            continue;
        }
        let raw = text(child, source).trim();
        if idx == 0
            && (raw == "self"
                || raw == "cls"
                || raw == "this"
                || raw.starts_with("self:")
                || raw.starts_with("cls:")
                || raw.starts_with("this:"))
        {
            idx += 1;
            continue;
        }
        idx += 1;
        if ck.contains("splat")
            || ck.contains("rest")
            || ck.contains("variadic")
            || ck.contains("spread")
            || raw.starts_with("...")
            || raw.starts_with('*')
        {
            variadic = true;
        } else if ck.contains("default")
            || ck.contains("optional")
            || ck == "assignment_pattern"
        {
            max = max.saturating_add(1);
        } else {
            min = min.saturating_add(1);
            max = max.saturating_add(1);
        }
    }
    (Some(min), if variadic { None } else { Some(max) })
}

fn call_arg_count(node: Node<'_>, source: &str) -> Option<u32> {
    if node.kind() == "identifier" || node.parent().is_some_and(|p| p.kind() == "token_tree") {
        return None;
    }
    let args_node = node.child_by_field_name("arguments").or_else(|| {
        let mut c = node.walk();
        let found = node
            .named_children(&mut c)
            .find(|ch| matches!(ch.kind(), "arguments" | "argument_list"));
        found
    })?;
    let mut count = 0u32;
    let mut cursor = args_node.walk();
    for child in args_node.named_children(&mut cursor) {
        let ck = child.kind();
        if ck.contains("comment") {
            continue;
        }
        let raw = text(child, source).trim();
        if ck.contains("spread")
            || ck.contains("splat")
            || ck.contains("variadic")
            || raw.starts_with("...")
            || raw.starts_with('*')
        {
            return None;
        }
        count = count.saturating_add(1);
    }
    Some(count)
}

impl<'a> Walker<'a> {
    fn collect_type_refs_in(&mut self, root: Node<'_>, max_byte: usize, src_label: &str, line: u32) {
        let mut stack = vec![root];
        let mut added = 0usize;
        while let Some(n) = stack.pop() {
            if n.start_byte() >= max_byte || added >= 24 {
                continue;
            }
            let k = n.kind();
            if matches!(k, "type_identifier" | "scoped_type_identifier") {
                let raw = if k == "scoped_type_identifier" {
                    n.child_by_field_name("name")
                        .map(|c| text(c, self.source))
                        .unwrap_or_else(|| text(n, self.source))
                } else {
                    text(n, self.source)
                }
                .trim();
                if raw.len() >= 2
                    && raw.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && self
                        .seen_type_refs
                        .insert((src_label.to_string(), raw.to_string()))
                {
                    self.type_refs.push(TypeRef {
                        src: src_label.to_string(),
                        dst_type: raw.to_string(),
                        line,
                    });
                    added += 1;
                }
                continue;
            }
            if k == "body" || (k == "block" && n.start_byte() >= max_byte) {
                continue;
            }
            let mut cursor = n.walk();
            for child in n.named_children(&mut cursor) {
                stack.push(child);
            }
        }
    }

    fn record_contract(&mut self, name: &str, label: &str, kind: &str, node: Node<'_>) {
        use sha2::{Digest, Sha256};
        if !matches!(
            kind,
            "function" | "method" | "struct" | "enum" | "interface" | "class" | "type"
        ) {
            return;
        }
        let line = line_of(node, self.line_offset);
        let end_line = end_line_of(node, self.line_offset);
        let signature = extract_signature(node, self.source, kind);
        let doc_lead = extract_doc_lead(node, self.source);
        let shape = extract_shape(node, self.source, kind);
        let (arity_min, arity_max) = extract_arity(node, self.source, kind);
        let mut h = Sha256::new();
        h.update(signature.as_bytes());
        h.update([0]);
        h.update(shape.as_bytes());
        let sig_hash: [u8; 32] = h.finalize().into();

        if matches!(kind, "function" | "method") {
            let max_byte = node
                .child_by_field_name("body")
                .map(|b| b.start_byte())
                .unwrap_or_else(|| node.end_byte());
            self.collect_type_refs_in(node, max_byte, label, line);
        } else if matches!(kind, "struct" | "enum" | "interface" | "class" | "type") {
            self.collect_type_refs_in(node, node.end_byte(), label, line);
        }

        self.contracts.push(NodeContract {
            label: label.to_string(),
            name: name.to_string(),
            kind: kind.to_string(),
            line,
            end_line,
            signature,
            doc_lead,
            shape,
            arity_min,
            arity_max,
            sig_hash,
        });
    }

    fn emit_node(&mut self, name: &str, kind: &str, node: Node<'_>) -> Option<String> {
        let name = name.trim();
        if !label_ok(name) {
            return None;
        }
        let q = qualified_name(&self.containers, name, self.lang);
        self.nodes
            .push((name.to_string(), q.clone(), kind.to_string(), line_of(node, self.line_offset)));
        self.node_ends.push(end_line_of(node, self.line_offset));
        self.record_contract(name, &q, kind, node);
        Some(q)
    }

    fn emit_node_with_label(&mut self, name: &str, label: &str, kind: &str, node: Node<'_>) -> Option<String> {
        let name = name.trim();
        if !label_ok(name) {
            return None;
        }
        let lbl = if label_ok(label) { label } else { name };
        self.nodes.push((
            name.to_string(),
            lbl.to_string(),
            kind.to_string(),
            line_of(node, self.line_offset),
        ));
        self.node_ends.push(end_line_of(node, self.line_offset));
        self.record_contract(name, lbl, kind, node);
        Some(lbl.to_string())
    }

    fn emit_call(&mut self, target: &str, node: Node<'_>) {
        let target = last_ident_segment(target);
        if !callee_ok(target) {
            return;
        }
        let (src, label) = self
            .callables
            .last()
            .cloned()
            .unwrap_or_else(|| ("<module>".to_string(), self.file.to_string()));
        self.edges
            .push((src, label, target.to_string(), line_of(node, self.line_offset)));
        self.edge_args.push(call_arg_count(node, self.source));
    }

    fn walk_children(&mut self, node: Node<'_>) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.visit(child);
        }
    }

    fn visit_with_container(&mut self, node: Node<'_>, container: Option<String>) {
        let pushed = if let Some(c) = container.filter(|s| label_ok(s)) {
            self.containers.push(c);
            true
        } else {
            false
        };
        self.walk_children(node);
        if pushed {
            self.containers.pop();
        }
    }

    fn visit_with_callable(&mut self, node: Node<'_>, name: &str, qname: String) {
        if label_ok(name) {
            self.callables.push((name.to_string(), qname));
            self.walk_children(node);
            self.callables.pop();
        } else {
            self.walk_children(node);
        }
    }

    fn visit(&mut self, node: Node<'_>) {
        match self.lang {
            Lang::Rust => self.visit_rust(node),
            Lang::Python => self.visit_python(node),
            Lang::TypeScript | Lang::Tsx | Lang::JavaScript => self.visit_js_ts(node),
            Lang::Go => self.visit_go(node),
            Lang::C | Lang::Cpp => self.visit_c_cpp(node),
            Lang::Java => self.visit_java(node),
            Lang::CSharp => self.visit_csharp(node),
            Lang::Ruby => self.visit_ruby(node),
            Lang::Php => self.visit_php(node),
            Lang::Vue | Lang::Svelte => {}
        }
    }

    fn rust_type_name(&self, mut node: Node<'_>) -> Option<String> {
        loop {
            match node.kind() {
                "type_identifier" | "identifier" => {
                    return Some(text(node, self.source).to_string());
                }
                "generic_type" | "reference_type" | "pointer_type" => {
                    node = node.child_by_field_name("type")?;
                }
                "scoped_type_identifier" => {
                    node = node.child_by_field_name("name")?;
                }
                _ => return None,
            }
        }
    }

    fn rust_callee_name(&self, mut node: Node<'_>) -> Option<String> {
        loop {
            match node.kind() {
                "identifier" | "field_identifier" => {
                    return Some(text(node, self.source).to_string());
                }
                "generic_function" => {
                    node = node.child_by_field_name("function")?;
                }
                "field_expression" => {
                    node = node.child_by_field_name("field")?;
                }
                "scoped_identifier" => {
                    node = node.child_by_field_name("name")?;
                }
                "parenthesized_expression" => {
                    node = node.named_child(0)?;
                }
                _ => return None,
            }
        }
    }

    fn visit_rust(&mut self, node: Node<'_>) {
        match node.kind() {
            "impl_item" => {
                let container = node
                    .child_by_field_name("type")
                    .and_then(|t| self.rust_type_name(t));
                self.visit_with_container(node, container);
                return;
            }
            "trait_item" => {
                let name = node
                    .child_by_field_name("name")
                    .map(|n| text(n, self.source).to_string());
                if let Some(ref n) = name {
                    self.emit_node(n, "interface", node);
                }
                self.visit_with_container(node, name);
                return;
            }
            "mod_item" => {
                let name = node
                    .child_by_field_name("name")
                    .map(|n| text(n, self.source).to_string());
                if let Some(ref n) = name {
                    self.emit_node(n, "module", node);
                }
                self.visit_with_container(node, name);
                return;
            }
            "struct_item" | "enum_item" | "type_item" => {
                let kind = match node.kind() {
                    "struct_item" => "struct",
                    "enum_item" => "enum",
                    _ => "type",
                };
                if let Some(n) = node.child_by_field_name("name") {
                    self.emit_node(text(n, self.source), kind, node);
                }
            }
            "function_item" | "function_signature_item" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let kind = if self.containers.is_empty() {
                        "function"
                    } else {
                        "method"
                    };
                    let q = self.emit_node(&name, kind, node).unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            // Rust macro arguments are token trees, not call_expression nodes.
            "token_tree" if node.child(0).is_some_and(|n| n.kind() == "(")
                && node.parent().is_some_and(|p| p.kind() == "token_tree") =>
            {
                let mut prev = node.prev_sibling();
                while prev.is_some_and(|n| n.is_extra()) {
                    prev = prev.and_then(|n| n.prev_sibling());
                }
                if let Some(name) = prev.filter(|n| n.kind() == "identifier") {
                    self.emit_call(text(name, self.source), name);
                }
            }
            "call_expression" => {
                if let Some(f) = node.child_by_field_name("function") {
                    if let Some(callee) = self.rust_callee_name(f) {
                        self.emit_call(&callee, node);
                    }
                }
            }
            _ => {}
        }
        self.walk_children(node);
    }

    fn visit_python(&mut self, node: Node<'_>) {
        match node.kind() {
            "class_definition" => {
                let name = node
                    .child_by_field_name("name")
                    .map(|n| text(n, self.source).to_string());
                if let Some(ref n) = name {
                    self.emit_node(n, "class", node);
                }
                self.visit_with_container(node, name);
                return;
            }
            "function_definition" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let kind = if self.containers.is_empty() {
                        "function"
                    } else {
                        "method"
                    };
                    let q = self.emit_node(&name, kind, node).unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            "call" => {
                if let Some(f) = node.child_by_field_name("function") {
                    let callee = match f.kind() {
                        "identifier" => Some(text(f, self.source)),
                        "attribute" => f
                            .child_by_field_name("attribute")
                            .map(|a| text(a, self.source)),
                        _ => None,
                    };
                    if let Some(c) = callee {
                        self.emit_call(c, node);
                    }
                }
            }
            "assignment" if self.callables.is_empty() && self.containers.is_empty() => {
                if let (Some(left), Some(right)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("right"),
                ) {
                    if left.kind() == "identifier" && right.kind() == "call" {
                        let name = text(left, self.source);
                        let is_const_caps = name.chars().any(|c| c.is_ascii_alphabetic())
                            && name.chars().all(|c| !c.is_ascii_lowercase());
                        if !is_const_caps {
                            let callee = right.child_by_field_name("function").and_then(|f| {
                                match f.kind() {
                                    "identifier" => Some(text(f, self.source)),
                                    "attribute" => f
                                        .child_by_field_name("attribute")
                                        .map(|a| text(a, self.source)),
                                    _ => None,
                                }
                            });
                            if callee.is_some_and(|c| c.starts_with(|ch: char| ch.is_ascii_uppercase())) {
                                self.emit_node(name, "const", node);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        self.walk_children(node);
    }

    fn js_callee_name(&self, mut node: Node<'_>) -> Option<String> {
        loop {
            match node.kind() {
                "identifier" | "property_identifier" | "private_property_identifier" | "type_identifier" => {
                    return Some(text(node, self.source).to_string());
                }
                "member_expression" => {
                    node = node.child_by_field_name("property")?;
                }
                "optional_chain" | "parenthesized_expression" | "non_null_expression" | "as_expression" => {
                    node = node.named_child(0)?;
                }
                _ => return None,
            }
        }
    }

    fn jsx_component_name(&self, node: Node<'_>) -> Option<String> {
        match node.kind() {
            "identifier" => {
                let s = text(node, self.source);
                s.starts_with(|c: char| c.is_ascii_uppercase())
                    .then(|| s.to_string())
            }
            "member_expression" => {
                let prop = node.child_by_field_name("property")?;
                let pname = text(prop, self.source);
                let obj_name = node
                    .child_by_field_name("object")
                    .map(|o| text(o, self.source))
                    .unwrap_or("");
                if pname.starts_with(|c: char| c.is_ascii_uppercase())
                    || obj_name.starts_with(|c: char| c.is_ascii_uppercase())
                {
                    Some(pname.to_string())
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn is_js_callable(node: Node<'_>) -> bool {
        matches!(
            node.kind(),
            "arrow_function" | "function_expression" | "function" | "generator_function"
        )
    }

    fn visit_js_ts(&mut self, node: Node<'_>) {
        match node.kind() {
            "class_declaration" | "abstract_class_declaration" | "class" => {
                let name = node
                    .child_by_field_name("name")
                    .map(|n| text(n, self.source).to_string());
                if let Some(ref n) = name {
                    self.emit_node(n, "class", node);
                }
                self.visit_with_container(node, name);
                return;
            }
            "interface_declaration" | "type_alias_declaration" | "enum_declaration" => {
                let kind = match node.kind() {
                    "interface_declaration" => "interface",
                    "type_alias_declaration" => "type",
                    _ => "enum",
                };
                if let Some(n) = node.child_by_field_name("name") {
                    self.emit_node(text(n, self.source), kind, node);
                }
            }
            "function_declaration" | "generator_function_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let q = self
                        .emit_node(&name, "function", node)
                        .unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let q = self
                        .emit_node(&name, "method", node)
                        .unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            "variable_declarator" => {
                if let (Some(n), Some(val)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("value"),
                ) {
                    if n.kind() == "identifier" {
                        let name = text(n, self.source).to_string();
                        if Self::is_js_callable(val) {
                            let q = self
                                .emit_node(&name, "function", node)
                                .unwrap_or_else(|| name.clone());
                            self.visit_with_callable(val, &name, q);
                            return;
                        }
                        if self.callables.is_empty() && self.containers.is_empty() {
                            if val.kind() == "object" {
                                self.emit_node(&name, "object", node);
                                self.visit_with_container(val, Some(name));
                                return;
                            }
                            let is_exported = node
                                .parent()
                                .and_then(|p| p.parent())
                                .is_some_and(|gp| gp.kind() == "export_statement");
                            if val.kind() == "call_expression" {
                                let callee = val
                                    .child_by_field_name("function")
                                    .and_then(|f| self.js_callee_name(f));
                                let is_hoc = callee.as_deref().is_some_and(|c| {
                                    matches!(c, "memo" | "forwardRef" | "lazy" | "createContext")
                                });
                                if is_hoc {
                                    let kind = if callee.as_deref() == Some("createContext") {
                                        "const"
                                    } else {
                                        "function"
                                    };
                                    let q = self
                                        .emit_node(&name, kind, node)
                                        .unwrap_or_else(|| name.clone());
                                    self.visit_with_callable(val, &name, q);
                                    return;
                                }
                            }
                            if is_exported {
                                self.emit_node(&name, "const", node);
                            }
                        }
                    }
                }
            }
            "pair" if !self.containers.is_empty() && self.callables.is_empty() => {
                if let (Some(key), Some(val)) = (
                    node.child_by_field_name("key"),
                    node.child_by_field_name("value"),
                ) {
                    if matches!(key.kind(), "property_identifier" | "identifier")
                        && Self::is_js_callable(val)
                    {
                        let name = text(key, self.source).to_string();
                        let q = self
                            .emit_node(&name, "method", node)
                            .unwrap_or_else(|| name.clone());
                        self.visit_with_callable(val, &name, q);
                        return;
                    }
                }
            }
            "public_field_definition" | "field_definition" => {
                if let (Some(n), Some(val)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("value"),
                ) {
                    if Self::is_js_callable(val) {
                        let name = text(n, self.source).to_string();
                        let q = self
                            .emit_node(&name, "method", node)
                            .unwrap_or_else(|| name.clone());
                        self.visit_with_callable(val, &name, q);
                        return;
                    }
                }
            }
            "call_expression" => {
                if let Some(f) = node.child_by_field_name("function") {
                    if let Some(callee) = self.js_callee_name(f) {
                        self.emit_call(&callee, node);
                    }
                }
            }
            "new_expression" => {
                if let Some(ctor) = node.child_by_field_name("constructor") {
                    if let Some(callee) = self.js_callee_name(ctor) {
                        self.emit_call(&callee, node);
                    }
                }
            }
            "jsx_opening_element" | "jsx_self_closing_element" => {
                if let Some(n) = node.child_by_field_name("name") {
                    if let Some(comp) = self.jsx_component_name(n) {
                        self.emit_call(&comp, node);
                    }
                }
            }
            _ => {}
        }
        self.walk_children(node);
    }

    fn go_receiver_type(&self, node: Node<'_>) -> Option<String> {
        let params = node.child_by_field_name("receiver")?;
        let mut cursor = params.walk();
        for param in params.named_children(&mut cursor) {
            if let Some(mut ty) = param.child_by_field_name("type") {
                loop {
                    match ty.kind() {
                        "type_identifier" => return Some(text(ty, self.source).to_string()),
                        "pointer_type" | "generic_type" => {
                            let next = ty.child_by_field_name("type").or_else(|| ty.named_child(0));
                            if let Some(n) = next {
                                ty = n;
                            } else {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
            }
        }
        None
    }

    fn visit_go(&mut self, node: Node<'_>) {
        match node.kind() {
            "function_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let q = self
                        .emit_node(&name, "function", node)
                        .unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            "method_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let qlabel = match self.go_receiver_type(node) {
                        Some(recv) => format!("{recv}.{name}"),
                        None => name.clone(),
                    };
                    let q = self
                        .emit_node_with_label(&name, &qlabel, "method", node)
                        .unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            "type_spec" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let kind = match node.child_by_field_name("type").map(|t| t.kind()) {
                        Some("interface_type") => "interface",
                        Some("struct_type") => "struct",
                        _ => "type",
                    };
                    self.emit_node(text(n, self.source), kind, node);
                }
            }
            "call_expression" => {
                if let Some(f) = node.child_by_field_name("function") {
                    let callee = match f.kind() {
                        "identifier" => Some(text(f, self.source)),
                        "selector_expression" => f
                            .child_by_field_name("field")
                            .map(|fld| text(fld, self.source)),
                        _ => None,
                    };
                    if let Some(c) = callee {
                        self.emit_call(c, node);
                    }
                }
            }
            _ => {}
        }
        self.walk_children(node);
    }

    fn c_declarator_name(&self, node: Node<'_>) -> Option<(String, Option<String>)> {
        c_declarator_name(node, self.source)
    }

    fn visit_c_cpp(&mut self, node: Node<'_>) {
        match node.kind() {
            "class_specifier" | "struct_specifier" | "enum_specifier" => {
                let has_body = node.child_by_field_name("body").is_some();
                if has_body {
                    let name = node
                        .child_by_field_name("name")
                        .map(|n| text(n, self.source).to_string());
                    let kind = match node.kind() {
                        "class_specifier" => "class",
                        "struct_specifier" => "struct",
                        _ => "enum",
                    };
                    if let Some(ref n) = name {
                        self.emit_node(n, kind, node);
                    }
                    self.visit_with_container(node, name);
                    return;
                }
            }
            "namespace_definition" => {
                let name = node
                    .child_by_field_name("name")
                    .map(|n| text(n, self.source).to_string());
                self.visit_with_container(node, name);
                return;
            }
            "function_definition" => {
                if let Some(decl) = node.child_by_field_name("declarator") {
                    if let Some((name, qualified)) = self.c_declarator_name(decl) {
                        let is_method = qualified.is_some() || !self.containers.is_empty();
                        let kind = if is_method { "method" } else { "function" };
                        let q = match qualified {
                            Some(full) => self.emit_node_with_label(&name, &full, kind, node),
                            None => self.emit_node(&name, kind, node),
                        }
                        .unwrap_or_else(|| name.clone());
                        self.visit_with_callable(node, &name, q);
                        return;
                    }
                }
            }
            "call_expression" => {
                if let Some(f) = node.child_by_field_name("function") {
                    let callee = match f.kind() {
                        "identifier" => Some(text(f, self.source)),
                        "field_expression" => f
                            .child_by_field_name("field")
                            .map(|fld| text(fld, self.source)),
                        "qualified_identifier" => f
                            .child_by_field_name("name")
                            .map(|nm| text(nm, self.source)),
                        _ => None,
                    };
                    if let Some(c) = callee {
                        self.emit_call(c, node);
                    }
                }
            }
            _ => {}
        }
        self.walk_children(node);
    }

    fn visit_java(&mut self, node: Node<'_>) {
        match node.kind() {
            "class_declaration" | "interface_declaration" | "enum_declaration" | "record_declaration" => {
                let kind = match node.kind() {
                    "interface_declaration" => "interface",
                    "enum_declaration" => "enum",
                    _ => "class",
                };
                let name = node
                    .child_by_field_name("name")
                    .map(|n| text(n, self.source).to_string());
                if let Some(ref n) = name {
                    self.emit_node(n, kind, node);
                }
                self.visit_with_container(node, name);
                return;
            }
            "method_declaration" | "constructor_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let q = self
                        .emit_node(&name, "method", node)
                        .unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            "method_invocation" => {
                if let Some(n) = node.child_by_field_name("name") {
                    self.emit_call(text(n, self.source), node);
                }
            }
            "object_creation_expression" => {
                if let Some(t) = node.child_by_field_name("type") {
                    let raw = text(t, self.source);
                    let base = raw.split('<').next().unwrap_or(raw);
                    self.emit_call(base, node);
                }
            }
            _ => {}
        }
        self.walk_children(node);
    }

    fn visit_csharp(&mut self, node: Node<'_>) {
        match node.kind() {
            "namespace_declaration" | "file_scoped_namespace_declaration" => {
                let name = node
                    .child_by_field_name("name")
                    .map(|n| text(n, self.source).to_string());
                self.visit_with_container(node, name);
                return;
            }
            "class_declaration"
            | "struct_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration" => {
                let kind = match node.kind() {
                    "struct_declaration" => "struct",
                    "interface_declaration" => "interface",
                    "enum_declaration" => "enum",
                    _ => "class",
                };
                let name = node
                    .child_by_field_name("name")
                    .map(|n| text(n, self.source).to_string());
                if let Some(ref n) = name {
                    self.emit_node(n, kind, node);
                }
                self.visit_with_container(node, name);
                return;
            }
            "method_declaration" | "constructor_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let q = self
                        .emit_node(&name, "method", node)
                        .unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            "local_function_statement" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let q = self
                        .emit_node(&name, "function", node)
                        .unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            "invocation_expression" => {
                if let Some(f) = node.child_by_field_name("function") {
                    let callee = match f.kind() {
                        "identifier" => Some(text(f, self.source)),
                        "generic_name" => f.named_child(0).map(|c| text(c, self.source)),
                        "member_access_expression" => f
                            .child_by_field_name("name")
                            .map(|nm| text(nm, self.source)),
                        _ => None,
                    };
                    if let Some(c) = callee {
                        self.emit_call(c, node);
                    }
                }
            }
            "object_creation_expression" => {
                if let Some(t) = node.child_by_field_name("type") {
                    let raw = text(t, self.source);
                    let base = raw.split('<').next().unwrap_or(raw);
                    self.emit_call(base, node);
                }
            }
            _ => {}
        }
        self.walk_children(node);
    }

    fn visit_ruby(&mut self, node: Node<'_>) {
        match node.kind() {
            "class" | "module" => {
                let kind = if node.kind() == "class" {
                    "class"
                } else {
                    "module"
                };
                let name = node
                    .child_by_field_name("name")
                    .map(|n| text(n, self.source).to_string());
                if let Some(ref n) = name {
                    self.emit_node(n, kind, node);
                }
                self.visit_with_container(node, name);
                return;
            }
            "method" | "singleton_method" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let kind = if self.containers.is_empty() {
                        "function"
                    } else {
                        "method"
                    };
                    let q = self.emit_node(&name, kind, node).unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            "call" => {
                if let Some(m) = node.child_by_field_name("method") {
                    self.emit_call(text(m, self.source), node);
                }
            }
            _ => {}
        }
        self.walk_children(node);
    }

    fn visit_php(&mut self, node: Node<'_>) {
        match node.kind() {
            "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration" => {
                let kind = match node.kind() {
                    "interface_declaration" | "trait_declaration" => "interface",
                    "enum_declaration" => "enum",
                    _ => "class",
                };
                let name = node
                    .child_by_field_name("name")
                    .map(|n| text(n, self.source).to_string());
                if let Some(ref n) = name {
                    self.emit_node(n, kind, node);
                }
                self.visit_with_container(node, name);
                return;
            }
            "function_definition" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let q = self
                        .emit_node(&name, "function", node)
                        .unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            "method_declaration" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = text(n, self.source).to_string();
                    let q = self
                        .emit_node(&name, "method", node)
                        .unwrap_or_else(|| name.clone());
                    self.visit_with_callable(node, &name, q);
                    return;
                }
            }
            "function_call_expression" => {
                if let Some(f) = node.child_by_field_name("function") {
                    self.emit_call(text(f, self.source), node);
                }
            }
            "member_call_expression" | "scoped_call_expression" | "nullsafe_member_call_expression" => {
                if let Some(n) = node.child_by_field_name("name") {
                    self.emit_call(text(n, self.source), node);
                }
            }
            "object_creation_expression" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if matches!(child.kind(), "name" | "qualified_name") {
                        self.emit_call(text(child, self.source), node);
                        break;
                    }
                }
            }
            _ => {}
        }
        self.walk_children(node);
    }
}

fn parse_unit(
    parsers: &mut HashMap<Lang, Parser>,
    file: &str,
    source: &str,
    lang: Lang,
    line_offset: u32,
    out: &mut Parsed,
) {
    let parser = match parsers.get_mut(&lang) {
        Some(p) => p,
        None => {
            let Some(ts_lang) = ts_language(lang) else {
                return;
            };
            let mut p = Parser::new();
            if p.set_language(&ts_lang).is_err() {
                return;
            }
            parsers.insert(lang, p);
            parsers.get_mut(&lang).unwrap()
        }
    };
    let Some(tree) = parser.parse(source, None) else {
        return;
    };
    let mut walker = Walker {
        file,
        source,
        lang,
        line_offset,
        containers: Vec::new(),
        callables: Vec::new(),
        nodes: &mut out.nodes,
        node_ends: &mut out.node_ends,
        edges: &mut out.edges,
        edge_args: &mut out.edge_args,
        contracts: &mut out.contracts,
        type_refs: &mut out.type_refs,
        seen_type_refs: std::collections::HashSet::new(),
    };
    walker.visit(tree.root_node());
    extract_bodies_from_tree(tree.root_node(), source, line_offset, &mut out.fn_bodies);
}

pub(super) fn parse_with_cache(
    parsers: &mut HashMap<Lang, Parser>,
    file: &str,
    source: &str,
) -> Option<Parsed> {
    let lang = detect(file)?;
    let mut out = Parsed {
        file: file.to_string(),
        nodes: Vec::new(),
        node_ends: Vec::new(),
        edges: Vec::new(),
        edge_args: Vec::new(),
        contracts: Vec::new(),
        type_refs: Vec::new(),
        source: None,
        fn_bodies: Vec::new(),
    };
    match lang {
        Lang::Vue | Lang::Svelte => {
            for (script_lang, body, offset) in extract_script_blocks(source) {
                parse_unit(parsers, file, body, script_lang, offset, &mut out);
            }
        }
        other => parse_unit(parsers, file, source, other, 0, &mut out),
    }
    Some(out)
}

#[derive(Debug, Clone)]
pub(super) struct ExtractedBody {
    pub name: String,
    pub line: usize,
    pub end_line: usize,
    pub exact_hash: [u8; 32],
    pub norm_hash: [u8; 32],
    pub token_count: usize,
    pub shingles: Vec<u64>,
}

fn normalized_ast_tokens<'a>(body: Node<'_>, source: &'a str, out: &mut Vec<&'a str>) {
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if kind.contains("comment") {
            continue;
        }
        if node.child_count() == 0 {
            let tok = if node.is_named() {
                if kind.contains("identifier") || kind == "field_identifier" || kind == "property_identifier" {
                    "$ID"
                } else if kind.contains("string") || kind.contains("char_literal") || kind.contains("template") {
                    "$STR"
                } else if kind.contains("integer") || kind.contains("float") || kind.contains("number") {
                    "$NUM"
                } else {
                    kind
                }
            } else {
                let raw = text(node, source).trim();
                if raw.is_empty() {
                    continue;
                }
                raw
            };
            out.push(tok);
            continue;
        }
        let mut cursor = node.walk();
        let children: Vec<_> = node.children(&mut cursor).collect();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
}

fn fnv1a_shingle(window: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for tok in window {
        for &b in tok.as_bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn c_declarator_name(mut node: Node<'_>, source: &str) -> Option<(String, Option<String>)> {
    loop {
        match node.kind() {
            "identifier" | "field_identifier" | "destructor_name" => {
                return Some((text(node, source).to_string(), None));
            }
            "qualified_identifier" => {
                let full = text(node, source).trim().to_string();
                let short = node
                    .child_by_field_name("name")
                    .map(|n| text(n, source).to_string())
                    .unwrap_or_else(|| last_ident_segment(&full).to_string());
                return Some((short, Some(full)));
            }
            "function_declarator"
            | "pointer_declarator"
            | "reference_declarator"
            | "parenthesized_declarator"
            | "init_declarator" => {
                node = node.child_by_field_name("declarator").or_else(|| node.named_child(0))?;
            }
            _ => return None,
        }
    }
}

fn body_fn_name(node: Node<'_>, source: &str) -> String {
    if let Some(n) = node.child_by_field_name("name") {
        let s = text(n, source).trim();
        if !s.is_empty() {
            return s.to_string();
        }
    }
    if let Some(decl) = node.child_by_field_name("declarator") {
        if let Some((s, _)) = c_declarator_name(decl, source) {
            return s;
        }
    }
    "<anon>".to_string()
}

fn extract_bodies_from_tree(
    root: Node<'_>,
    source: &str,
    line_offset: u32,
    out: &mut Vec<ExtractedBody>,
) {
    use sha2::{Digest, Sha256};
    let mut stack = vec![root];
    let mut tokens = Vec::new();
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind(),
            "function_item"
                | "function_definition"
                | "function_declaration"
                | "method_definition"
                | "method_declaration"
                | "arrow_function"
                | "function_expression"
        ) {
            if let Some(body) = node.child_by_field_name("body") {
                let code = text(body, source);
                if code.len() >= 40 && !body.has_error() {
                    let line = node.start_position().row + 1 + line_offset as usize;
                    let end_line = (node.end_position().row + 1 + line_offset as usize).max(line);
                    let exact_hash: [u8; 32] = Sha256::digest(code.as_bytes()).into();
                    tokens.clear();
                    normalized_ast_tokens(body, source, &mut tokens);
                    let mut nh = Sha256::new();
                    for tok in &tokens {
                        nh.update(tok.as_bytes());
                        nh.update([0]);
                    }
                    let norm_hash: [u8; 32] = nh.finalize().into();
                    let shingles = if tokens.len() >= 18 && (end_line - line + 1) >= 6 {
                        let mut sh: Vec<u64> = tokens.windows(5).map(fnv1a_shingle).collect();
                        sh.sort_unstable();
                        sh.dedup();
                        sh
                    } else {
                        Vec::new()
                    };
                    out.push(ExtractedBody {
                        name: body_fn_name(node, source),
                        line,
                        end_line,
                        exact_hash,
                        norm_hash,
                        token_count: tokens.len(),
                        shingles,
                    });
                }
            }
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
}

pub(super) fn extract_function_bodies_with_cache(
    parsers: &mut HashMap<Lang, Parser>,
    file: &str,
    source: &str,
) -> Vec<ExtractedBody> {
    let mut result = Vec::new();
    let Some(lang) = detect(file) else {
        return result;
    };
    let parser = parsers.entry(lang).or_insert_with(|| {
        let mut p = Parser::new();
        if let Some(ts_lang) = ts_language(lang) {
            let _ = p.set_language(&ts_lang);
        }
        p
    });
    if parser.language().is_none() {
        return result;
    }
    let Some(tree) = parser.parse(source, None) else {
        return result;
    };
    extract_bodies_from_tree(tree.root_node(), source, 0, &mut result);
    result
}

#[cfg(test)]
pub(super) fn parse_source(file: &str, source: &str) -> Option<Parsed> {
    let mut parsers = HashMap::new();
    parse_with_cache(&mut parsers, file, source)
}

pub(super) fn parse_files(root: &Path, files: &[String]) -> Vec<Parsed> {
    let Ok(canon_root) = root.canonicalize() else {
        return Vec::new();
    };
    let mut parsers = HashMap::new();
    let mut out = Vec::new();
    let mut remaining: usize = 8 * 1024 * 1024;
    for file in files {
        if !supports(file) {
            continue;
        }
        let Ok(abs) = canon_root.join(file).canonicalize() else {
            continue;
        };
        if !abs.starts_with(&canon_root) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&abs) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len() as usize;
        if len > 1024 * 1024 || len > remaining {
            continue;
        }
        let Ok(bytes) = std::fs::read(&abs) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(source) = String::from_utf8(bytes) else {
            continue;
        };
        if let Some(mut parsed) = parse_with_cache(&mut parsers, file, &source) {
            parsed.source = Some(source);
            remaining = remaining.saturating_sub(len);
            out.push(parsed);
        }
    }
    out
}
