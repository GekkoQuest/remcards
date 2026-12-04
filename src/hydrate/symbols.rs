use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    TypeScript,
    Python,
    Go,
    CFamily,
    Json,
    Toml,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    Fn,
    Method,
    Struct,
    Enum,
    Trait,
    Class,
    Interface,
    Type,
    Const,
    Section,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolSpan {
    pub name: String,
    pub kind: SymbolKind,
    pub signature: String,
    pub start_line: usize,
    pub end_line: usize,
    pub is_public: bool,
}

pub fn detect_lang(path: &Path) -> Lang {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Lang::Rust,
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => Lang::TypeScript,
        "py" | "pyi" => Lang::Python,
        "go" => Lang::Go,
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "cs" | "java" | "kt" => Lang::CFamily,
        "json" | "jsonc" => Lang::Json,
        "toml" => Lang::Toml,
        _ => Lang::Unknown,
    }
}

pub fn extract_symbols(path: &Path, content: &str) -> Vec<SymbolSpan> {
    match detect_lang(path) {
        Lang::Rust => extract_rust(content),
        Lang::TypeScript => extract_ts_js(content),
        Lang::Python => extract_python(content),
        Lang::Go => extract_go(content),
        Lang::CFamily => extract_c_family_hardened(path, content),
        Lang::Json => extract_json(content),
        Lang::Toml => extract_toml(content),
        Lang::Unknown => Vec::new(),
    }
}

/// Extracts the exact source slice for a named symbol (1-indexed start, end, text).
pub fn extract_symbol_source(
    path: &Path,
    content: &str,
    symbol: &str,
) -> Option<(usize, usize, String)> {
    let syms = extract_symbols(path, content);
    let wanted = symbol.trim();
    let matched = syms.iter().find(|s| {
        s.name == wanted
            || s.name.eq_ignore_ascii_case(wanted)
            || s.name
                .rsplit('.')
                .next()
                .is_some_and(|leaf| leaf.eq_ignore_ascii_case(wanted))
    })?;
    let lines: Vec<&str> = content.lines().collect();
    if matched.start_line == 0 || matched.start_line > lines.len() {
        return None;
    }
    let start_idx = matched.start_line - 1;
    let end_idx = matched.end_line.min(lines.len());
    let slice = lines[start_idx..end_idx].join("\n");
    Some((matched.start_line, end_idx, slice))
}

/// Pre-computes brace-depth state per line (ignoring strings, char literals, line & block comments).
struct LineBraceInfo {
    depth_before: i32,
    depth_after: i32,
    opens_brace: bool,
    stripped: String,
}

fn analyze_braces(
    lines: &[&str],
    support_backticks: bool,
    support_hash_raw: bool,
) -> Vec<LineBraceInfo> {
    let mut info = Vec::with_capacity(lines.len());
    let mut depth: i32 = 0;
    let mut in_block_comment = false;
    let mut in_backtick = false;

    for line in lines {
        let depth_before = depth;
        let mut opens_brace = false;
        let mut stripped = String::with_capacity(line.len());
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut in_str: Option<u8> = None;

        while i < bytes.len() {
            let b = bytes[i];
            if in_block_comment {
                if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    in_block_comment = false;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if in_backtick {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == b'`' {
                    in_backtick = false;
                }
                i += 1;
                continue;
            }
            if let Some(q) = in_str {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == q {
                    in_str = None;
                }
                i += 1;
                continue;
            }

            // Line comment
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                break;
            }
            // Block comment
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                in_block_comment = true;
                i += 2;
                continue;
            }
            // Rust raw string r#"..."# (single-line fast skip)
            if support_hash_raw
                && b == b'r'
                && i + 1 < bytes.len()
                && (bytes[i + 1] == b'"' || bytes[i + 1] == b'#')
            {
                let mut hashes = 0usize;
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'"' {
                    j += 1;
                    // Look for closing "### on same line
                    let mut closed = false;
                    while j < bytes.len() {
                        if bytes[j] == b'"' {
                            let mut ok = true;
                            for h in 1..=hashes {
                                if j + h >= bytes.len() || bytes[j + h] != b'#' {
                                    ok = false;
                                    break;
                                }
                            }
                            if ok {
                                i = j + hashes + 1;
                                closed = true;
                                break;
                            }
                        }
                        j += 1;
                    }
                    if closed {
                        continue;
                    } else {
                        break;
                    }
                }
            }
            if b == b'"' {
                in_str = Some(b'"');
                stripped.push('"');
                i += 1;
                continue;
            }
            if b == b'\'' {
                // Distinguish Rust lifetimes `'a` / `'static` from char literals `'x'` or JS single-quoted strings
                if support_hash_raw {
                    if i + 2 < bytes.len() && bytes[i + 2] == b'\'' {
                        i += 3;
                        continue;
                    }
                    if i + 3 < bytes.len() && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
                        i += 4;
                        continue;
                    }
                    stripped.push('\'');
                    i += 1;
                    continue;
                } else {
                    in_str = Some(b'\'');
                    i += 1;
                    continue;
                }
            }
            if support_backticks && b == b'`' {
                in_backtick = true;
                i += 1;
                continue;
            }

            if b == b'{' {
                depth += 1;
                opens_brace = true;
            } else if b == b'}' {
                depth = (depth - 1).max(0);
            }
            stripped.push(b as char);
            i += 1;
        }

        info.push(LineBraceInfo {
            depth_before,
            depth_after: depth,
            opens_brace,
            stripped,
        });
    }
    info
}

fn find_brace_end(info: &[LineBraceInfo], start_idx: usize) -> usize {
    find_brace_end_strict(info, start_idx).unwrap_or(info.len())
}

/// Strict fail-closed variant: returns `None` if an opened brace block never balances before EOF
/// (e.g. asymmetrical `#ifdef` braces in C/C++), so callers can omit suspect line ranges.
fn find_brace_end_strict(info: &[LineBraceInfo], start_idx: usize) -> Option<usize> {
    let base_depth = info[start_idx].depth_before;
    let mut saw_open = info[start_idx].opens_brace;

    // Single-line definition (e.g. `type Foo = Bar;` or `fn x() {}`)
    if saw_open && info[start_idx].depth_after <= base_depth {
        return Some(start_idx + 1);
    }
    if !saw_open && info[start_idx].stripped.trim_end().ends_with(';') {
        return Some(start_idx + 1);
    }

    for (idx, item) in info.iter().enumerate().skip(start_idx + 1) {
        if !saw_open {
            if item.opens_brace || item.depth_after > base_depth {
                saw_open = true;
                if item.depth_after <= base_depth {
                    return Some(idx + 1);
                }
            } else if item.stripped.trim_end().ends_with(';') {
                return Some(idx + 1);
            }
        } else if item.depth_after <= base_depth {
            return Some(idx + 1);
        }
    }
    None
}

fn collect_signature(lines: &[&str], start_idx: usize, stop_at_brace: bool) -> String {
    let mut acc = String::new();
    for line in lines.iter().skip(start_idx).take(5) {
        let t = strip_line_comment(line).trim();
        if !acc.is_empty() && !t.is_empty() {
            acc.push(' ');
        }
        acc.push_str(t);
        if stop_at_brace && acc.contains('{') {
            if let Some((before, _)) = acc.split_once('{') {
                acc = before.trim().to_string();
            }
            break;
        }
        if acc.ends_with(';') || acc.ends_with(':') {
            break;
        }
    }
    normalize_sig(&acc)
}

fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_str: Option<u8> = None;
    let mut esc = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if esc {
            esc = false;
            i += 1;
            continue;
        }
        if let Some(q) = in_str {
            if b == b'\\' {
                esc = true;
            } else if b == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_str = Some(b);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn normalize_sig(raw: &str) -> String {
    let collapsed: String = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("( ", "(")
        .replace(" )", ")");
    let trimmed = collapsed.trim_end_matches('{').trim();
    if trimmed.len() > 110 {
        format!("{}...", &trimmed[..107])
    } else {
        trimmed.to_string()
    }
}

fn first_ident(s: &str) -> Option<String> {
    let s = s.trim_start();
    let mut out = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' {
            out.push(ch);
        } else {
            break;
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn extract_rust(content: &str) -> Vec<SymbolSpan> {
    let lines: Vec<&str> = content.lines().collect();
    let info = analyze_braces(&lines, false, true);
    let mut out = Vec::new();
    let mut current_impl: Option<(String, usize)> = None;

    for (idx, item) in info.iter().enumerate() {
        if let Some((_, end_line)) = &current_impl
            && idx + 1 > *end_line
        {
            current_impl = None;
        }
        let trimmed = item.stripped.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Only inspect top-level (depth 0) or direct impl/trait members (depth 1)
        if item.depth_before > 1 {
            continue;
        }

        let is_pub = trimmed.starts_with("pub ") || trimmed.starts_with("pub(");
        let rest = strip_rust_vis(trimmed);
        let rest = rest
            .strip_prefix("async ")
            .or_else(|| rest.strip_prefix("unsafe "))
            .or_else(|| rest.strip_prefix("const "))
            .unwrap_or(rest);

        // Track impl Type blocks so methods get `Type.method` names
        if item.depth_before == 0 && rest.starts_with("impl") && is_keyword_boundary(rest, 4) {
            let end_line = find_brace_end(&info, idx);
            if let Some(ty_name) = parse_rust_impl_target(rest) {
                current_impl = Some((ty_name, end_line));
            }
            continue;
        }

        let parsed = if let Some(after) = rest.strip_prefix("fn ") {
            first_ident(after).map(|n| {
                let kind = if item.depth_before == 1 {
                    SymbolKind::Method
                } else {
                    SymbolKind::Fn
                };
                let full_name = if let Some((ty, _)) = &current_impl
                    && item.depth_before == 1
                {
                    format!("{ty}.{n}")
                } else {
                    n
                };
                (full_name, kind)
            })
        } else if item.depth_before == 0 {
            if let Some(after) = rest.strip_prefix("struct ") {
                first_ident(after).map(|n| (n, SymbolKind::Struct))
            } else if let Some(after) = rest.strip_prefix("enum ") {
                first_ident(after).map(|n| (n, SymbolKind::Enum))
            } else if let Some(after) = rest.strip_prefix("trait ") {
                first_ident(after).map(|n| (n, SymbolKind::Trait))
            } else if let Some(after) = rest.strip_prefix("type ") {
                first_ident(after).map(|n| (n, SymbolKind::Type))
            } else if let Some(after) = strip_rust_vis(trimmed).strip_prefix("const ") {
                first_ident(after).map(|n| (n, SymbolKind::Const))
            } else if let Some(after) = rest.strip_prefix("mod ") {
                first_ident(after).map(|n| (n, SymbolKind::Section))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((name, kind)) = parsed {
            let end_line = find_brace_end(&info, idx);
            let signature = collect_signature(&lines, idx, true);
            out.push(SymbolSpan {
                name,
                kind,
                signature,
                start_line: idx + 1,
                end_line,
                is_public: is_pub,
            });
        }
    }

    out
}

fn strip_rust_vis(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("pub(")
        && let Some((_, after)) = rest.split_once(')')
    {
        return after.trim_start();
    }
    s.strip_prefix("pub ").map(str::trim_start).unwrap_or(s)
}

fn is_keyword_boundary(s: &str, kw_len: usize) -> bool {
    s.as_bytes()
        .get(kw_len)
        .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
}

fn parse_rust_impl_target(rest: &str) -> Option<String> {
    let header = rest.split('{').next().unwrap_or(rest);
    let header = header.split(" where ").next().unwrap_or(header);
    // For `impl<T> Trait for Type<T>` grab after ` for `, else last type token
    let target = if let Some((_, after_for)) = header.rsplit_once(" for ") {
        after_for.trim()
    } else {
        header.strip_prefix("impl").unwrap_or(header).trim()
    };
    // Strip leading generic `<...>` if present
    let target = if target.starts_with('<') {
        target
            .find('>')
            .map(|p| target[p + 1..].trim())
            .unwrap_or(target)
    } else {
        target
    };
    let clean = target.split('<').next().unwrap_or(target).trim();
    let leaf = clean.rsplit("::").next().unwrap_or(clean);
    first_ident(leaf)
}

fn extract_ts_js(content: &str) -> Vec<SymbolSpan> {
    let lines: Vec<&str> = content.lines().collect();
    let info = analyze_braces(&lines, true, false);
    let mut out = Vec::new();
    let mut current_class: Option<(String, usize)> = None;

    for (idx, item) in info.iter().enumerate() {
        if let Some((_, end_line)) = &current_class
            && idx + 1 > *end_line
        {
            current_class = None;
        }
        let trimmed = item.stripped.trim();
        if trimmed.is_empty() || item.depth_before > 1 {
            continue;
        }

        let is_export = trimmed.starts_with("export ");
        let mut rest = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        rest = rest.strip_prefix("default ").unwrap_or(rest);
        rest = rest.strip_prefix("declare ").unwrap_or(rest);
        rest = rest.strip_prefix("abstract ").unwrap_or(rest);
        rest = rest.strip_prefix("async ").unwrap_or(rest);

        if item.depth_before == 0 {
            let parsed = if let Some(after) = rest.strip_prefix("function ") {
                let after = after.trim_start_matches('*').trim_start();
                first_ident(after).map(|n| (n, SymbolKind::Fn))
            } else if let Some(after) = rest.strip_prefix("class ") {
                first_ident(after).map(|n| (n, SymbolKind::Class))
            } else if let Some(after) = rest.strip_prefix("interface ") {
                first_ident(after).map(|n| (n, SymbolKind::Interface))
            } else if let Some(after) = rest.strip_prefix("type ") {
                first_ident(after).map(|n| (n, SymbolKind::Type))
            } else if let Some(after) = rest.strip_prefix("enum ") {
                first_ident(after).map(|n| (n, SymbolKind::Enum))
            } else if let Some(after) = rest.strip_prefix("const ") {
                if rest.contains("=>") || rest.contains("function") {
                    first_ident(after).map(|n| (n, SymbolKind::Fn))
                } else if is_export {
                    first_ident(after).map(|n| (n, SymbolKind::Const))
                } else {
                    None
                }
            } else {
                None
            };

            if let Some((name, kind)) = parsed {
                let end_line = find_brace_end(&info, idx);
                if kind == SymbolKind::Class {
                    current_class = Some((name.clone(), end_line));
                }
                let signature = collect_signature(&lines, idx, true);
                out.push(SymbolSpan {
                    name,
                    kind,
                    signature,
                    start_line: idx + 1,
                    end_line,
                    is_public: is_export,
                });
            }
        } else if let Some((class_name, _)) = &current_class {
            // Class method detection inside depth 1
            let m = trimmed
                .strip_prefix("public ")
                .or_else(|| trimmed.strip_prefix("private "))
                .or_else(|| trimmed.strip_prefix("protected "))
                .unwrap_or(trimmed);
            let m = m.strip_prefix("static ").unwrap_or(m);
            let m = m.strip_prefix("async ").unwrap_or(m);
            if let Some(name) = first_ident(m)
                && !matches!(
                    name.as_str(),
                    "if" | "for"
                        | "while"
                        | "switch"
                        | "catch"
                        | "return"
                        | "const"
                        | "let"
                        | "var"
                )
                && m[name.len()..].trim_start().starts_with('(')
                && (item.opens_brace || m.contains("):"))
            {
                let end_line = find_brace_end(&info, idx);
                let signature = collect_signature(&lines, idx, true);
                out.push(SymbolSpan {
                    name: format!("{class_name}.{name}"),
                    kind: SymbolKind::Method,
                    signature,
                    start_line: idx + 1,
                    end_line,
                    is_public: !trimmed.starts_with("private "),
                });
            }
        }
    }

    out
}

fn extract_python(content: &str) -> Vec<SymbolSpan> {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = Vec::new();
    let mut current_class: Option<(String, usize)> = None; // (name, indent)

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        if let Some((_, class_indent)) = &current_class
            && indent <= *class_indent
        {
            current_class = None;
        }

        let (kind, name) = if let Some(after) = trimmed.strip_prefix("class ") {
            let Some(n) = first_ident(after) else {
                continue;
            };
            current_class = Some((n.clone(), indent));
            (SymbolKind::Class, n)
        } else if let Some(after) = trimmed
            .strip_prefix("async def ")
            .or_else(|| trimmed.strip_prefix("def "))
        {
            let Some(n) = first_ident(after) else {
                continue;
            };
            if indent > 0 {
                if let Some((cls, class_indent)) = &current_class
                    && indent > *class_indent
                {
                    (SymbolKind::Method, format!("{cls}.{n}"))
                } else {
                    continue;
                }
            } else {
                (SymbolKind::Fn, n)
            }
        } else {
            continue;
        };

        let end_line = find_python_block_end(&lines, idx, indent);
        let signature = collect_signature(&lines, idx, false);
        let leaf = name.rsplit('.').next().unwrap_or(&name);
        out.push(SymbolSpan {
            is_public: !leaf.starts_with('_'),
            name,
            kind,
            signature,
            start_line: idx + 1,
            end_line,
        });
    }

    out
}

fn find_python_block_end(lines: &[&str], start_idx: usize, base_indent: usize) -> usize {
    let mut last_non_empty = start_idx + 1;
    let mut in_triple: Option<&str> = None;

    for (idx, line) in lines.iter().enumerate().skip(start_idx + 1) {
        let trimmed = line.trim();
        if let Some(delim) = in_triple {
            last_non_empty = idx + 1;
            if trimmed.contains(delim) {
                in_triple = None;
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        if indent <= base_indent {
            break;
        }
        last_non_empty = idx + 1;
        // Track multi-line triple-quoted docstrings
        for delim in ["\"\"\"", "'''"] {
            let count = trimmed.matches(delim).count();
            if count % 2 == 1 {
                in_triple = Some(delim);
                break;
            }
        }
    }
    last_non_empty
}

fn extract_go(content: &str) -> Vec<SymbolSpan> {
    let lines: Vec<&str> = content.lines().collect();
    let info = analyze_braces(&lines, true, false);
    let mut out = Vec::new();

    for (idx, item) in info.iter().enumerate() {
        if item.depth_before != 0 {
            continue;
        }
        let trimmed = item.stripped.trim();
        if let Some(after) = trimmed.strip_prefix("func ") {
            let after = after.trim_start();
            let (name, kind) = if let Some(after_paren) = after.strip_prefix('(') {
                // Method receiver: `func (s *Server) Handle(...)`
                let Some((recv, rest)) = after_paren.split_once(')') else {
                    continue;
                };
                let recv_ty = recv
                    .split_whitespace()
                    .last()
                    .unwrap_or("")
                    .trim_start_matches('*');
                let Some(method) = first_ident(rest) else {
                    continue;
                };
                let full = if recv_ty.is_empty() {
                    method
                } else {
                    format!("{recv_ty}.{method}")
                };
                (full, SymbolKind::Method)
            } else {
                let Some(n) = first_ident(after) else {
                    continue;
                };
                (n, SymbolKind::Fn)
            };
            let end_line = find_brace_end(&info, idx);
            let leaf = name.rsplit('.').next().unwrap_or(&name);
            let is_public = leaf.chars().next().is_some_and(|c| c.is_ascii_uppercase());
            out.push(SymbolSpan {
                name,
                kind,
                signature: collect_signature(&lines, idx, true),
                start_line: idx + 1,
                end_line,
                is_public,
            });
        } else if let Some(after) = trimmed.strip_prefix("type ") {
            let Some(name) = first_ident(after) else {
                continue;
            };
            let kind = if after.contains("struct") {
                SymbolKind::Struct
            } else if after.contains("interface") {
                SymbolKind::Interface
            } else {
                SymbolKind::Type
            };
            let end_line = find_brace_end(&info, idx);
            let is_public = name.chars().next().is_some_and(|c| c.is_ascii_uppercase());
            out.push(SymbolSpan {
                name,
                kind,
                signature: collect_signature(&lines, idx, true),
                start_line: idx + 1,
                end_line,
                is_public,
            });
        }
    }
    out
}

fn extract_c_family_hardened(path: &Path, content: &str) -> Vec<SymbolSpan> {
    let force_ctags = std::env::var("REMCARDS_CTAGS").ok().as_deref() == Some("1");
    if force_ctags
        && path.is_file()
        && let Some(syms) = try_extract_with_ctags(path, content)
    {
        return syms;
    }
    let (syms, had_unbalanced) = extract_c_family(content);
    if had_unbalanced
        && path.is_file()
        && let Some(ctags_syms) = try_extract_with_ctags(path, content)
    {
        return ctags_syms;
    }
    syms
}

/// Masks C/C++ preprocessor directives (including multi-line `#define ... \` continuations),
/// dead `#if 0 ... #endif` blocks, and C++11 raw string literals `R"delim(...)delim"` so macros
/// and raw strings never corrupt brace depth or generate false symbols.
fn mask_c_preprocessor_and_raw_strings(lines: &[&str]) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut in_directive_cont = false;
    let mut dead_if_depth: usize = 0; // >0 when inside `#if 0`
    let mut active_if_depth: usize = 0; // nested `#if` inside dead `#if 0`
    let mut in_raw_str: Option<String> = None; // closing sequence `)delim"`

    for &line in lines {
        let mut cur = line.to_string();

        // Handle active multi-line C++11 raw string literal
        if let Some(closing) = in_raw_str.clone() {
            if let Some(pos) = cur.find(&closing) {
                in_raw_str = None;
                let after = &cur[pos + closing.len()..];
                cur = format!("\"\"{after}");
            } else {
                out.push(String::new());
                continue;
            }
        }

        let trimmed = cur.trim_start();
        if in_directive_cont {
            in_directive_cont = trimmed.trim_end().ends_with('\\');
            out.push(String::new());
            continue;
        }

        if let Some(after_hash) = trimmed.strip_prefix('#') {
            let dir = after_hash.trim_start();
            if dead_if_depth > 0 {
                if dir.starts_with("if") {
                    active_if_depth += 1;
                } else if dir.starts_with("endif") {
                    if active_if_depth > 0 {
                        active_if_depth -= 1;
                    } else {
                        dead_if_depth = 0;
                    }
                } else if active_if_depth == 0
                    && (dir.starts_with("else") || dir.starts_with("elif"))
                {
                    dead_if_depth = 0;
                }
            } else if let Some(rest) = dir.strip_prefix("if")
                && rest.starts_with(char::is_whitespace)
                && rest.trim() == "0"
            {
                dead_if_depth = 1;
                active_if_depth = 0;
            }
            in_directive_cont = trimmed.trim_end().ends_with('\\');
            out.push(String::new());
            continue;
        }

        if dead_if_depth > 0 {
            out.push(String::new());
            continue;
        }

        // Mask inline or multi-line C++11 raw string literals `R"delim(...)delim"`
        let masked = mask_cpp_raw_strings_in_line(&cur, &mut in_raw_str);
        out.push(masked);
    }

    out
}

fn mask_cpp_raw_strings_in_line(line: &str, in_raw_str: &mut Option<String>) -> String {
    if !line.contains("R\"") {
        return line.to_string();
    }
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'R'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'"'
            && (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_'))
            && let Some(rel_paren) = line[i + 2..].find('(')
        {
            let delim = &line[i + 2..i + 2 + rel_paren];
            if delim.len() <= 16 && !delim.chars().any(char::is_whitespace) {
                let closing = format!("){delim}\"");
                let body_start = i + 2 + rel_paren + 1;
                if let Some(rel_close) = line[body_start..].find(&closing) {
                    out.push_str("\"\"");
                    i = body_start + rel_close + closing.len();
                    continue;
                } else {
                    out.push_str("\"\"");
                    *in_raw_str = Some(closing);
                    break;
                }
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn strip_inline_cpp_template(s: &str) -> &str {
    let trimmed = s.trim_start();
    let Some(after_kw) = trimmed.strip_prefix("template") else {
        return trimmed;
    };
    let rest = after_kw.trim_start();
    if !rest.starts_with('<') {
        return trimmed;
    }
    let mut depth = 0i32;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return rest[idx + 1..].trim_start();
                }
            }
            _ => {}
        }
    }
    ""
}

fn extract_c_family(content: &str) -> (Vec<SymbolSpan>, bool) {
    let raw_lines: Vec<&str> = content.lines().collect();
    let masked_owned = mask_c_preprocessor_and_raw_strings(&raw_lines);
    let masked_refs: Vec<&str> = masked_owned.iter().map(String::as_str).collect();
    let info = analyze_braces(&masked_refs, false, false);
    let mut out = Vec::new();
    let mut had_unbalanced = info.last().is_some_and(|l| l.depth_after != 0);
    let mut active_scopes: Vec<(String, i32, usize, bool)> = Vec::new(); // (name, body_depth, end_line, is_namespace)
    let mut pending_template_start: Option<usize> = None;
    let mut template_angle_depth: i32 = 0;

    for (idx, item) in info.iter().enumerate() {
        let line_no = idx + 1;
        active_scopes.retain(|(_, _, end_l, _)| line_no <= *end_l);

        let raw_trimmed = item.stripped.trim();
        if raw_trimmed.is_empty() {
            continue;
        }

        // Track multi-line `template<...>` headers cleanly without misparsing them as functions
        if template_angle_depth > 0 {
            for ch in raw_trimmed.chars() {
                if ch == '<' {
                    template_angle_depth += 1;
                } else if ch == '>' {
                    template_angle_depth -= 1;
                }
            }
            continue;
        }
        if raw_trimmed.starts_with("template")
            && raw_trimmed
                .as_bytes()
                .get(8)
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'<')
        {
            let after_tpl = strip_inline_cpp_template(raw_trimmed);
            if after_tpl.is_empty() {
                // Multi-line or standalone `template<...>` header before declaration
                pending_template_start = Some(line_no);
                let mut angle = 0i32;
                for ch in raw_trimmed.chars() {
                    if ch == '<' {
                        angle += 1;
                    } else if ch == '>' {
                        angle -= 1;
                    }
                }
                template_angle_depth = angle.max(0);
                continue;
            }
            pending_template_start = Some(line_no);
        }

        let trimmed = strip_inline_cpp_template(raw_trimmed);
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with("using ")
            || trimmed.starts_with("return ")
            || trimmed.starts_with("typedef ")
            || trimmed.starts_with("friend ")
            || matches!(trimmed, "public:" | "private:" | "protected:")
        {
            pending_template_start = None;
            continue;
        }

        // Compute effective class/namespace nesting: anonymous/named `namespace` shouldn't hide top-level defs
        let ns_depth = active_scopes.iter().filter(|s| s.3).count() as i32;
        let in_anon_ns = active_scopes.iter().any(|s| s.3 && s.0.is_empty());
        let enclosing_type = active_scopes
            .iter()
            .rev()
            .find(|s| !s.3)
            .map(|s| s.0.clone());
        let rel_depth = item.depth_before - ns_depth;
        if rel_depth > 1 {
            pending_template_start = None;
            continue;
        }

        // Track `namespace` blocks (fail-closed if unclosed at EOF)
        if rel_depth == 0
            && (trimmed == "namespace" || trimmed.starts_with("namespace "))
            && !trimmed.ends_with(';')
        {
            pending_template_start = None;
            let Some(end_line) = find_brace_end_strict(&info, idx) else {
                had_unbalanced = true;
                continue;
            };
            let ns_name = trimmed
                .strip_prefix("namespace")
                .and_then(first_ident)
                .unwrap_or_default();
            active_scopes.push((ns_name, item.depth_before + 1, end_line, true));
            continue;
        }

        let decl_start_line = pending_template_start.take().unwrap_or(line_no);

        // 1. Type declarations: class / struct / interface / enum (skip forward declarations ending with `;`)
        let mut matched_type = false;
        for (kw, kind) in [
            ("class ", SymbolKind::Class),
            ("struct ", SymbolKind::Struct),
            ("interface ", SymbolKind::Interface),
            ("enum ", SymbolKind::Enum),
        ] {
            if let Some(pos) = trimmed.find(kw) {
                let boundary_ok = pos == 0
                    || !trimmed.as_bytes()[pos - 1].is_ascii_alphanumeric()
                        && trimmed.as_bytes()[pos - 1] != b'_';
                if !boundary_ok {
                    continue;
                }
                let after = trimmed[pos + kw.len()..].trim_start();
                let after = after.strip_prefix("class ").unwrap_or(after); // `enum class`
                let next_opens_brace = masked_refs
                    .get(idx + 1)
                    .is_some_and(|l| l.trim_start().starts_with('{'));
                let has_body = item.opens_brace || next_opens_brace || trimmed.contains(':');
                if !has_body || trimmed.ends_with(';') {
                    continue;
                }
                if let Some(name) = first_ident(after) {
                    let Some(end_line) = find_brace_end_strict(&info, idx) else {
                        had_unbalanced = true;
                        matched_type = true;
                        break;
                    };
                    let full_name = if let Some(parent) = &enclosing_type {
                        format!("{parent}.{name}")
                    } else {
                        name.clone()
                    };
                    out.push(SymbolSpan {
                        name: full_name.clone(),
                        kind,
                        signature: collect_signature(&raw_lines, idx, true),
                        start_line: decl_start_line,
                        end_line,
                        is_public: !in_anon_ns,
                    });
                    active_scopes.push((full_name, item.depth_before + 1, end_line, false));
                    matched_type = true;
                    break;
                }
            }
        }
        if matched_type {
            continue;
        }

        // 2. Top-level / namespace-level `const` / `constexpr` arrays or globals
        if rel_depth == 0
            && (trimmed.starts_with("const ")
                || trimmed.starts_with("constexpr ")
                || trimmed.starts_with("static const "))
            && !trimmed.contains('(')
            && let Some((lhs, _)) = trimmed.split_once('=')
        {
            let lhs_clean = lhs.trim().trim_end_matches("[]").trim();
            let ident = lhs_clean
                .split(|c: char| c.is_whitespace() || c == '*' || c == '&' || c == '[')
                .rfind(|s| !s.is_empty())
                .and_then(first_ident);
            if let Some(name) = ident {
                let Some(end_line) = find_brace_end_strict(&info, idx) else {
                    had_unbalanced = true;
                    continue;
                };
                out.push(SymbolSpan {
                    name,
                    kind: SymbolKind::Const,
                    signature: collect_signature(&raw_lines, idx, true),
                    start_line: decl_start_line,
                    end_line,
                    is_public: !in_anon_ns && !trimmed.starts_with("static "),
                });
                continue;
            }
        }

        // 3. Functions, out-of-line C++ methods (`Class::Method(...)`), and in-class methods
        if let Some((fn_name, is_method)) = parse_c_family_callable(trimmed, &enclosing_type) {
            let has_def_brace = item.opens_brace
                || (1..=3).any(|off| {
                    info.get(idx + off).is_some_and(|ni| {
                        ni.depth_before == item.depth_before
                            && (ni.opens_brace || ni.stripped.trim_start().starts_with('{'))
                    })
                });
            let is_header_decl = enclosing_type.is_some() && trimmed.ends_with(';');
            let is_top_decl = rel_depth == 0 && trimmed.ends_with(';');
            if has_def_brace || is_header_decl || is_top_decl {
                let end_line = if has_def_brace {
                    let Some(end) = find_brace_end_strict(&info, idx) else {
                        had_unbalanced = true;
                        continue;
                    };
                    end
                } else {
                    line_no
                };
                out.push(SymbolSpan {
                    name: fn_name,
                    kind: if is_method {
                        SymbolKind::Method
                    } else {
                        SymbolKind::Fn
                    },
                    signature: collect_signature(&raw_lines, idx, true),
                    start_line: decl_start_line,
                    end_line,
                    is_public: !in_anon_ns
                        && !trimmed.starts_with("static ")
                        && !trimmed.starts_with("private "),
                });
            }
        }
    }
    (out, had_unbalanced)
}

fn universal_ctags_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        Command::new("ctags")
            .arg("--version")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .is_some_and(|o| {
                let s = String::from_utf8_lossy(&o.stdout);
                s.contains("Universal Ctags")
            })
    })
}

/// Optional zero-dependency runtime fallback to Universal Ctags JSON output for complex C/C++
/// files with asymmetrical `#ifdef` macro braces (or whenever `REMCARDS_CTAGS=1` is set).
fn try_extract_with_ctags(path: &Path, content: &str) -> Option<Vec<SymbolSpan>> {
    if !universal_ctags_available() {
        return None;
    }
    let output = Command::new("ctags")
        .args([
            "--output-format=json",
            "--fields=+neSKs",
            "--c++-kinds=+cdefgmnpstv",
            "--sort=no",
            "-f",
            "-",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let lines: Vec<&str> = content.lines().collect();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
            continue;
        };
        let Some(name) = v.get("name").and_then(|s| s.as_str()) else {
            continue;
        };
        let Some(start_line) = v.get("line").and_then(|n| n.as_u64()).map(|n| n as usize) else {
            continue;
        };
        if start_line == 0 || start_line > lines.len() {
            continue;
        }
        let end_line = v
            .get("end")
            .and_then(|n| n.as_u64())
            .map(|n| (n as usize).min(lines.len()))
            .unwrap_or(start_line);
        if end_line < start_line {
            continue;
        }
        let kind_str = v.get("kind").and_then(|s| s.as_str()).unwrap_or("");
        let kind = match kind_str {
            "function" | "prototype" => SymbolKind::Fn,
            "method" => SymbolKind::Method,
            "class" => SymbolKind::Class,
            "struct" | "union" => SymbolKind::Struct,
            "enum" => SymbolKind::Enum,
            "typedef" => SymbolKind::Type,
            "macro" | "variable" | "enumerator" => SymbolKind::Const,
            _ => continue,
        };
        let scope = v.get("scope").and_then(|s| s.as_str());
        let full_name = match scope {
            Some(sc) if !sc.is_empty() && !sc.starts_with("__anon") => {
                format!("{}.{name}", sc.replace("::", "."))
            }
            _ => name.to_string(),
        };
        let sig = collect_signature(&lines, start_line - 1, true);
        let is_public = !scope.is_some_and(|sc| sc.starts_with("__anon"))
            && !sig.starts_with("static ")
            && !sig.starts_with("private ");
        out.push(SymbolSpan {
            name: full_name,
            kind,
            signature: sig,
            start_line,
            end_line,
            is_public,
        });
    }
    if out.is_empty() { None } else { Some(out) }
}

fn parse_c_family_callable(
    trimmed: &str,
    enclosing_type: &Option<String>,
) -> Option<(String, bool)> {
    let paren_pos = trimmed.find('(')?;
    let before_paren = trimmed[..paren_pos].trim();
    if before_paren.is_empty() || before_paren.contains('=') || before_paren.contains("->") {
        return None;
    }
    // Extract final identifier token (possibly `Class::Method` or `~Destructor`)
    let raw_tok = before_paren
        .split(|c: char| c.is_whitespace() || c == '*' || c == '&')
        .rfind(|s| !s.is_empty())?;
    let clean_tok = raw_tok.trim_start_matches('~');
    if clean_tok.is_empty() {
        return None;
    }
    let leaf = clean_tok.rsplit("::").next().unwrap_or(clean_tok);
    if matches!(
        leaf,
        "if" | "for"
            | "while"
            | "switch"
            | "catch"
            | "sizeof"
            | "return"
            | "delete"
            | "new"
            | "else"
            | "case"
            | "throw"
            | "alignof"
            | "decltype"
            | "static_assert"
    ) {
        return None;
    }
    if !leaf
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
    {
        return None;
    }
    if !leaf.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    // Constructors / destructors match enclosing type; other functions need a return type or `::`
    let has_return_or_qual = before_paren.len() > raw_tok.len() || clean_tok.contains("::");
    let is_ctor = enclosing_type
        .as_deref()
        .is_some_and(|et| et.rsplit('.').next() == Some(leaf));
    if !has_return_or_qual && !is_ctor {
        return None;
    }
    if clean_tok.contains("::") {
        let dotted = clean_tok.replace("::", ".");
        Some((dotted, true))
    } else if let Some(parent) = enclosing_type {
        Some((format!("{parent}.{leaf}"), true))
    } else {
        Some((leaf.to_string(), false))
    }
}

fn extract_json(content: &str) -> Vec<SymbolSpan> {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = Vec::new();
    let mut depth: i32 = 0;

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if depth == 1
            && let Some(after_quote) = trimmed.strip_prefix('"')
            && let Some((key, rest)) = after_quote.split_once('"')
            && rest.trim_start().starts_with(':')
        {
            let end_line = find_json_value_end(&lines, idx);
            out.push(SymbolSpan {
                name: key.to_string(),
                kind: SymbolKind::Section,
                signature: format!("\"{key}\": ..."),
                start_line: idx + 1,
                end_line,
                is_public: true,
            });
        }
        depth += json_brace_delta(line);
    }
    out
}

fn json_brace_delta(line: &str) -> i32 {
    let mut delta = 0;
    let mut in_str = false;
    let mut esc = false;
    for b in line.bytes() {
        if esc {
            esc = false;
            continue;
        }
        if in_str {
            if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' | b'[' => delta += 1,
            b'}' | b']' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn find_json_value_end(lines: &[&str], start_idx: usize) -> usize {
    let mut delta = json_brace_delta(lines[start_idx]);
    if delta <= 0 {
        return start_idx + 1;
    }
    for (idx, line) in lines.iter().enumerate().skip(start_idx + 1) {
        delta += json_brace_delta(line);
        if delta <= 0 {
            return idx + 1;
        }
    }
    lines.len()
}

fn extract_toml(content: &str) -> Vec<SymbolSpan> {
    let lines: Vec<&str> = content.lines().collect();
    let mut sections: Vec<(String, usize)> = Vec::new();

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && !trimmed.starts_with("#") {
            let name = trimmed
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or("")
                .trim();
            if !name.is_empty() {
                sections.push((name.to_string(), idx + 1));
            }
        }
    }

    let mut out = Vec::new();
    for (i, (name, start_line)) in sections.iter().enumerate() {
        let end_line = if let Some((_, next_start)) = sections.get(i + 1) {
            next_start.saturating_sub(1)
        } else {
            lines.len()
        };
        out.push(SymbolSpan {
            name: name.clone(),
            kind: SymbolKind::Section,
            signature: format!("[{name}]"),
            start_line: *start_line,
            end_line: end_line.max(*start_line),
            is_public: true,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rust_structs_fns_and_impl_methods() {
        let src = r#"
pub struct Claims {
    pub sub: String,
    pub exp: u64,
}

impl Claims {
    pub fn is_expired(&self, now: u64) -> bool {
        self.exp <= now
    }
}

pub async fn rotate_refresh_token(tok: &str) -> Result<String, ()> {
    let _ = tok;
    Ok(String::new())
}
"#;
        let syms = extract_symbols(Path::new("src/auth/jwt.rs"), src);
        let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Claims", "Claims.is_expired", "rotate_refresh_token"]
        );
        assert_eq!(syms[0].start_line, 2);
        assert_eq!(syms[0].end_line, 5);
        assert_eq!(syms[2].start_line, 13);
        assert_eq!(syms[2].end_line, 16);
    }

    #[test]
    fn extracts_ts_and_python_and_json_sections() {
        let ts = r#"
export interface RetryPolicy {
  maxAttempts: number;
}

export async function handleWebhook(payload: string): Promise<void> {
  console.log(payload);
}
"#;
        let ts_syms = extract_symbols(Path::new("webhook.ts"), ts);
        assert_eq!(ts_syms.len(), 2);
        assert_eq!(ts_syms[1].name, "handleWebhook");
        assert_eq!(ts_syms[1].start_line, 6);
        assert_eq!(ts_syms[1].end_line, 8);

        let py = r#"
class AuthService:
    def verify(self, token: str) -> bool:
        return bool(token)

def standalone():
    return 42
"#;
        let py_syms = extract_symbols(Path::new("auth.py"), py);
        assert_eq!(py_syms.len(), 3);
        assert_eq!(py_syms[1].name, "AuthService.verify");
        assert_eq!(py_syms[2].name, "standalone");

        let pkg = r#"{
  "name": "demo",
  "scripts": {
    "test": "vitest",
    "build": "tsc"
  }
}"#;
        let pkg_syms = extract_symbols(Path::new("package.json"), pkg);
        let scripts = pkg_syms.iter().find(|s| s.name == "scripts").unwrap();
        assert_eq!(scripts.start_line, 3);
        assert_eq!(scripts.end_line, 6);
    }

    #[test]
    fn extracts_cpp_classes_methods_namespaces_and_const_arrays() {
        let cpp = r#"
struct ForwardDecl;
namespace {
    const int kUiFiles[] = { 1, 2 };
    bool IsArgon2id(const char* s)
    {
        return s != nullptr;
    }
}
struct CQueryServerGuard
{
    CQueryServerGuard() { }
};
std::string NtlPasswordHash(const char* raw)
{
    return raw ? raw : "";
}
void CQueryServer::CollectGarbage()
{
}
"#;
        let syms = extract_symbols(Path::new("NtlPasswordHash.cpp"), cpp);
        let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
        assert!(
            !names.contains(&"ForwardDecl"),
            "forward decl should be skipped"
        );
        assert!(names.contains(&"kUiFiles"), "got: {names:?}");
        assert!(names.contains(&"IsArgon2id"), "got: {names:?}");
        assert!(names.contains(&"CQueryServerGuard"), "got: {names:?}");
        assert!(names.contains(&"NtlPasswordHash"), "got: {names:?}");
        assert!(
            names.contains(&"CQueryServer.CollectGarbage"),
            "got: {names:?}"
        );
    }

    #[test]
    fn cpp_parser_handles_macros_if0_templates_raw_strings_and_fails_closed() {
        let cpp = r#"#define BEGIN_BLOCK(x) \
    do { \
        int bogus = (x);

#if 0
void DeadBrokenFn() {
    if (true) {
#endif

const char* kShader = R"glsl(
void FakeShaderFn() { { {
)glsl";

template <
    typename T,
    typename U
>
class CacheTable {
public:
    T get(U key);
};

template <typename T>
T clamp_val(T v)
{
    return v;
}

void UnclosedMacroHazard() {
    int a = 1;
"#;
        let syms = extract_symbols(Path::new("cache.hpp"), cpp);
        let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
        assert!(!names.contains(&"DeadBrokenFn"), "#if 0 must be skipped");
        assert!(
            !names.contains(&"FakeShaderFn"),
            "raw string literal must be skipped"
        );
        assert!(
            !names.contains(&"UnclosedMacroHazard"),
            "unclosed brace must fail closed instead of emitting bogus EOF span"
        );
        let cache = syms.iter().find(|s| s.name == "CacheTable").unwrap();
        assert_eq!(cache.start_line, 14);
        assert_eq!(cache.end_line, 21);
        let clamp = syms.iter().find(|s| s.name == "clamp_val").unwrap();
        assert_eq!(clamp.start_line, 23);
        assert_eq!(clamp.end_line, 27);
    }
}
