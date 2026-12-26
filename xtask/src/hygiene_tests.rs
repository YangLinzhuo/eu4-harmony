//! Repository-wide static hygiene checks enforced on every `cargo test`.
//!
//! Guards the workspace conventions documented in `AGENTS.md`:
//! - workspace manifest inheritance, centralized external dependency pins
//!   (including `[target.<cfg>.*dependencies]`), and synchronized internal
//!   `Cargo.lock` versions;
//! - relative Markdown file links (inline and reference-style) across all
//!   tracked `*.md` documents;
//! - `docs/adr/YYYY-MM-DD-<decision>.md` naming and `ADR <decision>` citations
//!   (including line-wrapped and backticked citations);
//! - Chinese corner brackets (`「」`/`『』`) in every `*_l_*chinese.yml` file;
//! - LF line endings, absence of unexpected UTF-8 BOMs in source files, and
//!   required UTF-8 BOMs in game-loaded test-mod localisation files.

use crate::repo;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const FALLBACK_SKIP_DIRS: &[&str] = &[".git", ".cargo", ".claude", "target", "node_modules"];

/// Lists repository files while honoring `.gitignore` (so gitignored developer
/// scratch files like `.claude/worktrees/` or local `dev.toml` never cause
/// false failures, while real workspace crates are always checked).
fn repo_files(root: &Path) -> Vec<PathBuf> {
    if let Ok(out) = Command::new("git").current_dir(root).args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"]).output() {
        if out.status.success() {
            let mut files = Vec::new();
            for chunk in out.stdout.split(|&b| b == 0) {
                if chunk.is_empty() {
                    continue;
                }
                let rel = String::from_utf8_lossy(chunk);
                let path = root.join(rel.as_ref());
                if path.is_file() {
                    files.push(path);
                }
            }
            return files;
        }
    }
    let mut files = Vec::new();
    walk_files_fallback(root, root, &mut files);
    files
}

fn walk_files_fallback(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("cannot read entry in {}: {e}", dir.display()));
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_dir() {
            if FALLBACK_SKIP_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            walk_files_fallback(root, &path, out);
        } else if path.is_file() {
            if dir == root && name_str == "dev.toml" {
                continue;
            }
            out.push(path);
        }
    }
}

fn rel_posix(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

fn check_dep_sections(rel: &str, prefix: &str, container: &toml::Value, violations: &mut Vec<String>) {
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        let Some(table) = container.get(section).and_then(toml::Value::as_table) else { continue };
        for (dep_name, spec) in table {
            let is_path = spec.get("path").is_some();
            let is_workspace = spec.get("workspace").and_then(toml::Value::as_bool) == Some(true);
            if !is_path && !is_workspace {
                violations.push(format!("{rel}: [{prefix}{section}].{dep_name} must use `workspace = true`"));
            }
        }
    }
}

#[test]
fn workspace_manifests_inherit_settings_and_centralize_external_deps() {
    let root = repo();
    let root_manifest_text = fs::read_to_string(root.join("Cargo.toml")).expect("read root Cargo.toml");
    let root_manifest: toml::Value = toml::from_str(&root_manifest_text).expect("parse root Cargo.toml");

    let workspace = root_manifest.get("workspace").and_then(toml::Value::as_table).expect("[workspace]");
    let members = workspace.get("members").and_then(toml::Value::as_array).expect("[workspace].members");
    let workspace_version = workspace.get("package").and_then(|p| p.get("version")).and_then(toml::Value::as_str).expect("[workspace.package].version");

    let mut member_names = BTreeSet::new();
    let mut violations = Vec::new();

    for member in members {
        let member_dir = member.as_str().expect("member path string");
        let manifest_path = root.join(member_dir).join("Cargo.toml");
        let rel = rel_posix(&root, &manifest_path);
        let text = fs::read_to_string(&manifest_path).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        let value: toml::Value = toml::from_str(&text).unwrap_or_else(|e| panic!("cannot parse {rel}: {e}"));

        let pkg = value.get("package").and_then(toml::Value::as_table).unwrap_or_else(|| panic!("{rel} missing [package]"));
        if let Some(name) = pkg.get("name").and_then(toml::Value::as_str) {
            member_names.insert(name.to_string());
        }
        for field in ["version", "edition", "publish", "license"] {
            let inherited = pkg.get(field).and_then(|v| v.get("workspace")).and_then(toml::Value::as_bool) == Some(true);
            if !inherited {
                violations.push(format!("{rel}: [package].{field} must inherit `workspace = true`"));
            }
        }
        let lints_inherited = value.get("lints").and_then(|v| v.get("workspace")).and_then(toml::Value::as_bool) == Some(true);
        if !lints_inherited {
            violations.push(format!("{rel}: [lints] must set `workspace = true`"));
        }

        check_dep_sections(&rel, "", &value, &mut violations);
        if let Some(targets) = value.get("target").and_then(toml::Value::as_table) {
            for (cfg, target_table) in targets {
                check_dep_sections(&rel, &format!("target.{cfg}."), target_table, &mut violations);
            }
        }
    }

    let lock_text = fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
    let lock: toml::Value = toml::from_str(&lock_text).expect("parse Cargo.lock");
    let packages = lock.get("package").and_then(toml::Value::as_array).expect("Cargo.lock [[package]]");
    for pkg in packages {
        if pkg.get("source").is_some() {
            continue;
        }
        let Some(name) = pkg.get("name").and_then(toml::Value::as_str) else { continue };
        if !member_names.contains(name) {
            continue;
        }
        let version = pkg.get("version").and_then(toml::Value::as_str).unwrap_or("<missing>");
        if version != workspace_version {
            violations.push(format!("Cargo.lock: internal package `{name}` has version {version}, expected {workspace_version}"));
        }
    }

    assert!(violations.is_empty(), "workspace manifest hygiene violations:\n  {}", violations.join("\n  "));
}

/// Replaces inline backtick code spans with a single space so code examples
/// like `[x](y)` inside backticks are ignored without gluing adjacent tokens
/// (e.g. ``foo]`code`(bar)`` does not become `foo](bar)`).
fn strip_inline_code(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let ticks = i - start;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'`' {
                    let close_start = i;
                    while i < bytes.len() && bytes[i] == b'`' {
                        i += 1;
                    }
                    if i - close_start == ticks {
                        closed = true;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if closed {
                out.push(' ');
            } else {
                out.push_str(&line[start..]);
                break;
            }
        } else {
            let ch = line[i..].chars().next().expect("valid utf-8 char");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Detects an opening or closing fenced code block delimiter (three or more
/// leading `` ` `` or `~` characters).
fn parse_fence(trimmed: &str) -> Option<(u8, usize, bool)> {
    let first = *trimmed.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == first).count();
    if count < 3 {
        return None;
    }
    let rest = trimmed[count..].trim();
    // Backtick fence info strings cannot contain backticks; closing fences have no trailing text.
    if first == b'`' && rest.contains('`') {
        return None;
    }
    Some((first, count, rest.is_empty()))
}

fn is_escaped(bytes: &[u8], idx: usize) -> bool {
    let mut backslashes = 0usize;
    let mut k = idx;
    while k > 0 && bytes[k - 1] == b'\\' {
        backslashes += 1;
        k -= 1;
    }
    backslashes % 2 == 1
}

/// Extracts targets from Markdown inline links `[...](target)` and reference
/// link definitions `[label]: target` on one line (already stripped of inline
/// code).
fn extract_markdown_links(line: &str) -> Vec<String> {
    let mut links = Vec::new();

    // Reference-style link definition: `[label]: target "optional title"`.
    let trimmed = line.trim_start();
    if let Some((label, after_close)) = trimmed.strip_prefix('[').and_then(|s| s.split_once("]:")) {
        if !label.is_empty() && !label.contains('[') {
            let raw = after_close.trim();
            let target = if let Some(inner) = raw.strip_prefix('<') {
                inner.split_once('>').map_or("", |(p, _)| p)
            } else {
                raw.split_whitespace().next().unwrap_or("")
            };
            if !target.is_empty() {
                links.push(target.to_string());
                return links;
            }
        }
    }

    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b']' && !is_escaped(bytes, i) && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            // Confirm a matching unescaped `[` exists before this `]`.
            let has_open = (0..i).rev().any(|k| bytes[k] == b'[' && !is_escaped(bytes, k));
            if has_open {
                let mut j = i + 2;
                let mut depth = 1usize;
                while j < bytes.len() && depth > 0 {
                    match bytes[j] {
                        b'(' if !is_escaped(bytes, j) => depth += 1,
                        b')' if !is_escaped(bytes, j) => depth -= 1,
                        _ => {}
                    }
                    if depth > 0 {
                        j += 1;
                    }
                }
                if depth == 0 {
                    let raw = line[i + 2..j].trim();
                    let target = if let Some(inner) = raw.strip_prefix('<') {
                        inner.split_once('>').map_or(raw, |(p, _)| p)
                    } else {
                        raw.split_whitespace().next().unwrap_or("")
                    };
                    if !target.is_empty() {
                        links.push(target.to_string());
                    }
                    i = j + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    links
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(val) = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

#[test]
fn markdown_relative_links_resolve_to_existing_files() {
    let root = repo();
    let mut broken = Vec::new();

    for path in repo_files(&root) {
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let rel = rel_posix(&root, &path);
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        let parent = path.parent().expect("markdown parent dir");
        let mut open_fence: Option<(u8, usize)> = None;

        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if let Some((ch, count, is_closing_only)) = parse_fence(trimmed) {
                match open_fence {
                    None => {
                        open_fence = Some((ch, count));
                        continue;
                    }
                    Some((open_ch, open_count)) if ch == open_ch && count >= open_count && is_closing_only => {
                        open_fence = None;
                        continue;
                    }
                    Some(_) => {}
                }
            }
            if open_fence.is_some() {
                continue;
            }
            let cleaned = strip_inline_code(line);
            for target in extract_markdown_links(&cleaned) {
                if target.starts_with('#')
                    || target.starts_with("http://")
                    || target.starts_with("https://")
                    || target.starts_with("mailto:")
                    || target.starts_with("file://")
                {
                    continue;
                }
                let file_part = target.split('#').next().unwrap_or("").split('?').next().unwrap_or("");
                if file_part.is_empty() {
                    continue;
                }
                let decoded = percent_decode(file_part);
                let resolved = parent.join(&decoded);
                if !resolved.exists() {
                    broken.push(format!("{rel}:{}: broken link `{target}`", idx + 1));
                }
            }
        }
    }

    assert!(broken.is_empty(), "broken relative Markdown links:\n  {}", broken.join("\n  "));
}

fn is_valid_adr_filename(name: &str) -> Option<&str> {
    let stem = name.strip_suffix(".md")?;
    let bytes = stem.as_bytes();
    if bytes.len() < 12 {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| bytes[r].iter().all(u8::is_ascii_digit);
    if !digits(0..4) || bytes[4] != b'-' || !digits(5..7) || bytes[7] != b'-' || !digits(8..10) || bytes[10] != b'-' {
        return None;
    }
    let slug = &stem[11..];
    if slug.is_empty() || slug.bytes().next().is_none_or(|b| !b.is_ascii_lowercase()) {
        return None;
    }
    if !slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return None;
    }
    Some(slug)
}

/// Strips leading comment/quote markers from a wrapped continuation line.
fn strip_continuation_prefix(line: &str) -> &str {
    let mut s = line.trim_start();
    for prefix in ["///", "//!", "//", "*", ">"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
            break;
        }
    }
    s
}

/// Parses a candidate ADR slug (possibly wrapped in backticks) starting at
/// `slice`. Returns `Some((slug, consumed_bytes))` when `slice` begins with a
/// kebab-case decision slug or a disallowed dated/numbered slug.
fn parse_adr_citation_token(slice: &str) -> Option<(&str, usize)> {
    let (inner, offset) = match slice.strip_prefix('`') {
        Some(rest) => (rest, 1),
        None => (slice, 0),
    };
    let bytes = inner.as_bytes();
    let first = *bytes.first()?;
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return None;
    }
    let mut end = 0;
    while end < bytes.len() && (bytes[end].is_ascii_lowercase() || bytes[end].is_ascii_digit() || bytes[end] == b'-') {
        end += 1;
    }
    let slug = &inner[..end];
    if !slug.contains('-') {
        return None;
    }
    let consumed = offset + end + usize::from(offset == 1 && bytes.get(end) == Some(&b'`'));
    Some((slug, consumed))
}

#[test]
fn adr_filenames_and_citations_are_valid() {
    let root = repo();
    let adr_dir = root.join("docs").join("adr");
    let mut slugs = BTreeSet::new();
    let mut violations = Vec::new();

    for entry in fs::read_dir(&adr_dir).expect("read docs/adr") {
        let entry = entry.expect("adr entry");
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        match is_valid_adr_filename(&name) {
            Some(slug) => {
                if !slugs.insert(slug.to_string()) {
                    violations.push(format!("docs/adr/{name}: duplicate ADR decision slug `{slug}`"));
                }
            }
            None => violations.push(format!("docs/adr/{name}: must match `YYYY-MM-DD-<decision>.md` with a lowercase slug")),
        }
    }
    assert!(!slugs.is_empty(), "no ADRs found in docs/adr");

    for path in repo_files(&root) {
        let ext = path.extension().and_then(|e| e.to_str());
        if !matches!(ext, Some("md" | "rs")) {
            continue;
        }
        let rel = rel_posix(&root, &path);
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        let lines: Vec<&str> = text.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            let bytes = line.as_bytes();
            let mut pos = 0;
            while let Some(found) = line[pos..].find("ADR") {
                let start = pos + found;
                let after = start + 3;
                pos = after;
                let prev_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
                if !prev_ok {
                    continue;
                }
                if after < bytes.len() {
                    if bytes[after] != b' ' {
                        continue;
                    }
                    if let Some((slug, consumed)) = parse_adr_citation_token(&line[after + 1..]) {
                        if !slugs.contains(slug) {
                            violations.push(format!("{rel}:{}: unknown or invalid ADR citation `ADR {slug}`", idx + 1));
                        }
                        pos = after + 1 + consumed;
                    }
                } else if let Some(next_line) = lines.get(idx + 1) {
                    // `ADR` wrapped at end-of-line with `<slug>` starting the next line.
                    let cont = strip_continuation_prefix(next_line);
                    if let Some((slug, _)) = parse_adr_citation_token(cont) {
                        if !slugs.contains(slug) {
                            violations.push(format!("{rel}:{}: unknown or invalid wrapped ADR citation `ADR {slug}`", idx + 1));
                        }
                    }
                }
            }
        }
    }

    assert!(violations.is_empty(), "ADR naming/citation violations:\n  {}", violations.join("\n  "));
}

#[test]
fn every_chinese_localisation_file_uses_corner_brackets() {
    let root = repo();
    let mut violations = Vec::new();

    for path in repo_files(&root) {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if !name.ends_with("_l_simp_chinese.yml") && !name.ends_with("_l_trad_chinese.yml") {
            continue;
        }
        let rel = rel_posix(&root, &path);
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "l_simp_chinese:" || trimmed == "l_trad_chinese:" {
                continue;
            }
            let Some(first_quote) = trimmed.find('"') else { continue };
            let Some(last_quote) = trimmed.rfind('"') else { continue };
            if last_quote <= first_quote {
                continue;
            }
            let value = &trimmed[first_quote + 1..last_quote];
            if value.chars().any(|c| matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’')) {
                violations.push(format!("{rel}:{}: uses single/double quotes instead of 「」/『』: {value}", idx + 1));
            }
        }
    }

    assert!(violations.is_empty(), "Chinese localisation quote violations:\n  {}", violations.join("\n  "));
}

/// Maps tracked repo-relative POSIX paths to their Git index EOL attribute
/// (`i/lf`, `i/crlf`, `i/mixed`, `i/-text`, `i/none`) when running inside Git.
fn git_index_eols(root: &Path) -> Option<std::collections::HashMap<String, String>> {
    let out = Command::new("git").current_dir(root).args(["ls-files", "--eol", "-z"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let mut map = std::collections::HashMap::new();
    for record in out.stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let line = String::from_utf8_lossy(record);
        let Some((meta, rel)) = line.split_once('\t') else { continue };
        let Some(index_eol) = meta.split_whitespace().next() else { continue };
        map.insert(rel.to_string(), index_eol.to_string());
    }
    Some(map)
}

#[test]
fn source_files_have_lf_endings_and_expected_utf8_bom() {
    let root = repo();
    let index_eols = git_index_eols(&root);
    let mut violations = Vec::new();

    for path in repo_files(&root) {
        let rel = rel_posix(&root, &path);
        // Third-party vendored files keep their upstream bytes.
        if rel.starts_with("core/native-sys/vendor/") {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !matches!(ext, "rs" | "toml" | "md" | "lua" | "bbcode" | "json" | "yml" | "yaml" | "cpp" | "c" | "h" | "asm" | "py" | "mjs" | "java" | "gui" | "mod")
        {
            continue;
        }
        let bytes = fs::read(&path).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        // For tracked files, check the Git index EOL so Windows checkouts with
        // `core.autocrlf=true` do not false-fail on worktree conversion; for
        // untracked files (or non-Git trees), check the on-disk bytes directly.
        match index_eols.as_ref().and_then(|m| m.get(&rel)).map(String::as_str) {
            Some("i/crlf" | "i/mixed") => violations.push(format!("{rel}: Git index contains CR/CRLF line endings (use LF)")),
            Some(_) => {}
            None => {
                if bytes.contains(&b'\r') {
                    violations.push(format!("{rel}: contains CR/CRLF line endings (use LF)"));
                }
            }
        }
        let has_bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        // EU4's own engine requires UTF-8 BOM on mod localisation files; Harmony's
        // embedded localisation (`core/localisation/`, `cli/template/`) and the
        // intentional BOM-less fixture in `qa-cjk-utf8` are plain UTF-8 without BOM.
        let requires_bom = ext == "yml"
            && name.contains("_l_")
            && rel.starts_with("xtask/src/scenario/mods/")
            && rel != "xtask/src/scenario/mods/qa-cjk-utf8/localisation/qa_bomless_l_english.yml";
        if requires_bom && !has_bom {
            violations.push(format!("{rel}: game-loaded localisation file must start with a UTF-8 BOM"));
        } else if !requires_bom && has_bom {
            violations.push(format!("{rel}: unexpected UTF-8 BOM"));
        }
    }

    assert!(violations.is_empty(), "source encoding hygiene violations:\n  {}", violations.join("\n  "));
}
