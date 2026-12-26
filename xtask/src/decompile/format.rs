//! Formats Ghidra decompilation output with RVA identifiers, line-level RVA
//! annotations, interior-RVA highlighting, slicing, and `addresses.toml` names.
use super::bridge::{DecompileItemResult, DecompileLine};
use crate::addresses::Index;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

/// 1-based inclusive line range for slicing decompiled output (`--lines`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange {
    pub start: usize,
    pub end: Option<usize>,
}

/// Output formatting and slicing options for [`format_item`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FormatOptions {
    pub show_addrs: bool,
    pub context: Option<usize>,
    pub line_range: Option<LineRange>,
}

/// Formats one decompiled function item for terminal output.
///
/// For `eu4.exe`, `index` supplies known names and `docs/game/` links from
/// `docs/game/addresses.toml`. For other modules, pass an empty `Index`.
pub fn format_item(
    module: &str,
    item: &DecompileItemResult,
    image_base: u64,
    image_size: u64,
    index: &Index,
    symbol_rvas: &HashMap<String, u64>,
    options: FormatOptions,
) -> String {
    let mut out = String::new();
    if !item.ok {
        let _ = writeln!(out, "=== {module} {:#x} ERROR ===", item.requested_rva);
        let _ = writeln!(out, "{}", item.error.as_deref().unwrap_or("unknown decompilation error"));
        return out;
    }

    let entry_rva = item.entry_rva.unwrap_or(item.requested_rva);
    let offset = item.offset_in_function.unwrap_or(0);
    let offset_str = format_offset(offset);
    let entry_meta = index.get(&entry_rva);
    let entry_name = entry_meta.map(|e| e.name.as_str()).filter(|n| !n.is_empty());

    let mut header = format!("=== {module} {entry_rva:#x}");
    if offset != 0 {
        let _ = write!(header, " ({offset_str} from {:#x})", item.requested_rva);
    }
    if let Some(name) = entry_name {
        let _ = write!(header, " ({name})");
    }
    header.push_str(" ===");
    let _ = writeln!(out, "{header}");

    if let Some(meta) = entry_meta {
        if !meta.notes.is_empty() {
            let notes: Vec<&str> = meta.notes.iter().map(String::as_str).collect();
            let _ = writeln!(out, "notes: {}", notes.join(", "));
        }
    }

    let raw_sig = item.signature.as_deref().unwrap_or("");
    if !raw_sig.is_empty() {
        let (rewritten_sig, _) = rewrite_code(raw_sig, image_base, image_size);
        let sig_line: String = rewritten_sig.split_whitespace().collect::<Vec<_>>().join(" ");
        let _ = writeln!(out, "signature: {sig_line}");
    } else if let Some(ghidra_name) = item.ghidra_name.as_deref() {
        let (rewritten_name, _) = rewrite_code(ghidra_name, image_base, image_size);
        let _ = writeln!(out, "ghidra: {rewritten_name}");
    }
    for warning in &item.warnings {
        let _ = writeln!(out, "note: {warning}");
    }

    let synthesized: Vec<DecompileLine>;
    let lines: &[DecompileLine] = if !item.lines.is_empty() {
        &item.lines
    } else {
        synthesized = item.c_code.as_deref().unwrap_or("").lines().map(|text| DecompileLine { text: text.to_string(), min_rva: None, hit: false }).collect();
        &synthesized
    };

    let total = lines.len();
    let has_any_hit = lines.iter().any(|l| l.hit);
    let nearest_marker = if offset != 0 && !has_any_hit { item.nearest_line.filter(|&n| (1..=total).contains(&n)) } else { None };
    if offset != 0 && !has_any_hit && !item.lines.is_empty() {
        if let Some(nearest) = nearest_marker {
            let relation = match item.nearest_kind.as_deref() {
                Some("following") => "following",
                _ => "preceding",
            };
            let _ = writeln!(
                out,
                "note: {:#x} ({offset_str}) has no direct C token (e.g. prologue or folded instruction); nearest {relation} line is L{nearest}",
                item.requested_rva
            );
        } else {
            let _ = writeln!(out, "note: {:#x} ({offset_str}) has no direct C token in the decompiled output", item.requested_rva);
        }
    }

    let windows = compute_windows(lines, offset, nearest_marker, options, &mut out);
    let is_sliced = total > 0 && !(windows.len() == 1 && windows[0] == (1, total));
    let show_line_numbers = is_sliced || nearest_marker.is_some();
    let has_marker_col = has_any_hit || nearest_marker.is_some();
    let body_start_line = lines.iter().position(|l| l.text.trim_start().starts_with('{')).map_or(usize::MAX, |i| i + 1);

    let line_no_width = if show_line_numbers { total.to_string().len() } else { 0 };
    let rva_width = if options.show_addrs {
        windows.iter().flat_map(|&(s, e)| s..=e).filter_map(|ln| lines.get(ln - 1)?.min_rva).map(|rva| format!("{rva:#x}").len()).max().unwrap_or(6).max(6)
    } else {
        0
    };

    let rva_to_overlay_name: HashMap<u64, &str> = symbol_rvas.iter().map(|(name, &rva)| (rva, name.as_str())).collect();
    let empty_symbols = HashMap::new();
    let mut all_refs: BTreeSet<u64> = BTreeSet::new();
    for (win_idx, &(start, end)) in windows.iter().enumerate() {
        if is_sliced {
            if win_idx > 0 {
                let _ = writeln!(out);
            }
            let _ = writeln!(out, "--- lines {start}..={end} of {total}");
        }
        for line_no in start..=end {
            let line = &lines[line_no - 1];
            let is_nearest = nearest_marker == Some(line_no);
            let in_header = line_no < body_start_line;
            let active_syms = if in_header { &empty_symbols } else { symbol_rvas };
            let (rewritten, line_rvas) = rewrite_code_with_symbols(&line.text, image_base, image_size, active_syms);

            let mut annotations = Vec::new();
            let mut seen_on_line = HashSet::new();
            if line.hit && offset != 0 {
                annotations.push(format!("<== {:#x} ({offset_str})", item.requested_rva));
            } else if is_nearest && offset != 0 {
                annotations.push(format!("nearest to {:#x} ({offset_str})", item.requested_rva));
            }
            for rva in line_rvas {
                if rva != entry_rva && (index.contains_key(&rva) || rva_to_overlay_name.contains_key(&rva)) {
                    all_refs.insert(rva);
                }
                if in_header && rva == entry_rva {
                    continue;
                }
                if let Some(meta) = index.get(&rva) {
                    if !meta.name.is_empty() && seen_on_line.insert(rva) {
                        annotations.push(format!("{rva:#x}: {}", meta.name));
                    } else if rva_to_overlay_name.contains_key(&rva) && seen_on_line.insert(rva) {
                        annotations.push(format!("{rva:#x}"));
                    }
                } else if rva_to_overlay_name.contains_key(&rva) && seen_on_line.insert(rva) {
                    annotations.push(format!("{rva:#x}"));
                }
            }

            let mut prefix = String::new();
            if has_marker_col {
                if line.hit {
                    prefix.push_str(">>> ");
                } else if is_nearest {
                    prefix.push_str("~>  ");
                } else {
                    prefix.push_str("    ");
                }
            }
            if show_line_numbers {
                let _ = write!(prefix, "{line_no:>line_no_width$}: ");
            }
            if options.show_addrs {
                if let Some(rva) = line.min_rva {
                    let rva_text = format!("{rva:#x}");
                    let _ = write!(prefix, "{rva_text:>rva_width$} | ");
                } else {
                    let _ = write!(prefix, "{:>rva_width$} | ", "");
                }
            }

            if annotations.is_empty() {
                let _ = writeln!(out, "{prefix}{rewritten}");
            } else {
                let _ = writeln!(out, "{prefix}{rewritten}  // {}", annotations.join("; "));
            }
        }
    }

    if !all_refs.is_empty() {
        let _ = writeln!(out, "--- referenced addresses");
        for rva in all_refs {
            if let Some(meta) = index.get(&rva) {
                let notes: Vec<&str> = meta.notes.iter().map(String::as_str).collect();
                match (meta.name.is_empty(), notes.is_empty()) {
                    (false, false) => {
                        let _ = writeln!(out, "  {rva:#x}: {} [{}]", meta.name, notes.join(", "));
                    }
                    (false, true) => {
                        let _ = writeln!(out, "  {rva:#x}: {}", meta.name);
                    }
                    (true, false) => {
                        if let Some(sym) = rva_to_overlay_name.get(&rva) {
                            let _ = writeln!(out, "  {rva:#x}: {sym} [{}]", notes.join(", "));
                        } else {
                            let _ = writeln!(out, "  {rva:#x}: [{}]", notes.join(", "));
                        }
                    }
                    (true, true) => {
                        if let Some(sym) = rva_to_overlay_name.get(&rva) {
                            let _ = writeln!(out, "  {rva:#x}: {sym}");
                        } else {
                            let _ = writeln!(out, "  {rva:#x}");
                        }
                    }
                }
            } else if let Some(sym) = rva_to_overlay_name.get(&rva) {
                let _ = writeln!(out, "  {rva:#x}: {sym}");
            }
        }
    }

    out
}

fn format_offset(offset: i64) -> String {
    if offset >= 0 {
        format!("+{offset:#x}")
    } else {
        format!("-{:#x}", offset.unsigned_abs())
    }
}

fn compute_windows(lines: &[DecompileLine], offset: i64, nearest_line: Option<usize>, options: FormatOptions, out: &mut String) -> Vec<(usize, usize)> {
    let total = lines.len();
    if total == 0 {
        return Vec::new();
    }
    if let Some(range) = options.line_range {
        if range.start > total {
            let end_text = range.end.map_or_else(String::new, |e| e.to_string());
            let _ = writeln!(out, "note: requested lines {}..{end_text} is past end of function ({total} lines)", range.start);
            return Vec::new();
        }
        let start = range.start.max(1);
        let end = range.end.unwrap_or(total).min(total);
        return vec![(start, end)];
    }
    if let Some(ctx) = options.context {
        if offset == 0 {
            let _ = writeln!(out, "note: --context applies to interior RVAs; showing full function ({total} lines)");
            return vec![(1, total)];
        }
        let mut anchors: Vec<usize> = lines.iter().enumerate().filter_map(|(i, l)| l.hit.then_some(i + 1)).collect();
        if anchors.is_empty() {
            if let Some(nearest) = nearest_line.filter(|&n| (1..=total).contains(&n)) {
                anchors.push(nearest);
            }
        }
        if anchors.is_empty() {
            return vec![(1, total)];
        }
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for anchor in anchors {
            let start = anchor.saturating_sub(ctx).max(1);
            let end = anchor.saturating_add(ctx).min(total);
            if let Some(last) = merged.last_mut() {
                if start <= last.1.saturating_add(1) {
                    last.1 = last.1.max(end);
                    continue;
                }
            }
            merged.push((start, end));
        }
        return merged;
    }
    vec![(1, total)]
}

/// Rewrites Ghidra module-VA default identifiers and bare module-VA hex
/// literals inside `code` to RVA form, leaving string/character literals
/// untouched (while allowing apostrophes inside `//` and `/* ... */` comments
/// without disrupting scanning), and returns every rewritten RVA in order.
pub fn rewrite_code(code: &str, image_base: u64, image_size: u64) -> (String, Vec<u64>) {
    rewrite_code_with_symbols(code, image_base, image_size, &HashMap::new())
}

fn rewrite_code_with_symbols(code: &str, image_base: u64, image_size: u64, symbol_rvas: &HashMap<String, u64>) -> (String, Vec<u64>) {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut refs = Vec::new();
    let mut i = 0usize;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut after_member_op = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_line_comment && b == b'\n' {
            in_line_comment = false;
            after_member_op = false;
            out.push('\n');
            i += 1;
            continue;
        }
        if in_block_comment && b == b'*' && bytes.get(i + 1) == Some(&b'/') {
            in_block_comment = false;
            out.push_str("*/");
            i += 2;
            continue;
        }
        if !in_line_comment && !in_block_comment {
            if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                in_line_comment = true;
                after_member_op = false;
                out.push_str("//");
                i += 2;
                continue;
            }
            if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
                in_block_comment = true;
                out.push_str("/*");
                i += 2;
                continue;
            }
            if b == b'-' && bytes.get(i + 1) == Some(&b'>') {
                after_member_op = true;
                out.push_str("->");
                i += 2;
                continue;
            }
            if b == b'.' {
                after_member_op = true;
                out.push('.');
                i += 1;
                continue;
            }
            if b == b'"' || b == b'\'' {
                after_member_op = false;
                let start = i;
                let quote = b;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    let cur = bytes[i];
                    i += 1;
                    if cur == quote {
                        break;
                    }
                }
                out.push_str(&code[start..i]);
                continue;
            }
        }

        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_cont(bytes[i]) {
                i += 1;
            }
            let ident = &code[start..i];
            let was_member = after_member_op;
            after_member_op = false;
            if let Some((rewritten, ident_rvas)) = rewrite_ident(ident, image_base, image_size) {
                out.push_str(&rewritten);
                refs.extend(ident_rvas);
            } else {
                if !in_line_comment && !in_block_comment && !was_member {
                    if let Some(&rva) = symbol_rvas.get(ident) {
                        refs.push(rva);
                    }
                }
                out.push_str(ident);
            }
            continue;
        }

        if b == b'0' && i + 2 < bytes.len() && matches!(bytes[i + 1], b'x' | b'X') && bytes[i + 2].is_ascii_hexdigit() {
            after_member_op = false;
            let start = i;
            i += 2;
            let hex_start = i;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            let hex_end = i;
            while i < bytes.len() && matches!(bytes[i], b'u' | b'U' | b'l' | b'L') {
                i += 1;
            }
            // Skip C99 hex floats (e.g. `0x14008fa80p-4`) or extended tokens.
            let trailing_ident = bytes.get(i).is_some_and(|&c| is_ident_cont(c));
            if trailing_ident {
                while i < bytes.len() && is_ident_cont(bytes[i]) {
                    i += 1;
                }
                out.push_str(&code[start..i]);
                continue;
            }
            let suffix = &code[hex_end..i];
            if image_base > 0 {
                if let Ok(va) = u64::from_str_radix(&code[hex_start..hex_end], 16) {
                    if va >= image_base.saturating_add(0x1000) && va < image_base.saturating_add(image_size) {
                        let rva = va - image_base;
                        let _ = write!(out, "{rva:#x}{suffix}");
                        refs.push(rva);
                        continue;
                    }
                }
            }
            out.push_str(&code[start..i]);
            continue;
        }

        if b.is_ascii_digit() {
            after_member_op = false;
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_cont(bytes[i]) {
                i += 1;
            }
            out.push_str(&code[start..i]);
            continue;
        }

        if !b.is_ascii_whitespace() {
            after_member_op = false;
        }
        let ch_len = code[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&code[i..i + ch_len]);
        i += ch_len;
    }

    (out, refs)
}

const VA_PREFIXES: [&str; 7] = ["thunk_FUN_", "FUN_", "DAT_", "LAB_", "switchD_", "switchdataD_", "joined_r0x"];

fn parse_va_hex(hex: &str, image_base: u64, image_size: u64) -> Option<u64> {
    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let va = u64::from_str_radix(hex, 16).ok()?;
    (va >= image_base && va < image_base.saturating_add(image_size)).then_some(va - image_base)
}

fn rewrite_ident(ident: &str, image_base: u64, image_size: u64) -> Option<(String, Vec<u64>)> {
    for prefix in VA_PREFIXES {
        if let Some(rest) = ident.strip_prefix(prefix) {
            if let Some(rva) = parse_va_hex(rest, image_base, image_size) {
                let rewritten = if prefix == "joined_r0x" { format!("{prefix}{rva:x}") } else { format!("{prefix}{rva:#x}") };
                return Some((rewritten, vec![rva]));
            }
        }
    }
    if let Some(rest) = ident.strip_prefix("PTR_") {
        if let Some(rva) = parse_va_hex(rest, image_base, image_size) {
            return Some((format!("PTR_{rva:#x}"), vec![rva]));
        }
        if let Some((inner, tail)) = rest.rsplit_once('_') {
            if let Some(slot_rva) = parse_va_hex(tail, image_base, image_size) {
                if let Some((inner_rewritten, mut inner_rvas)) = rewrite_ident(inner, image_base, image_size) {
                    inner_rvas.push(slot_rva);
                    return Some((format!("PTR_{inner_rewritten}_{slot_rva:#x}"), inner_rvas));
                }
                return Some((format!("PTR_{inner}_{slot_rva:#x}"), vec![slot_rva]));
            }
        }
    }
    if ident.starts_with("s_") || ident.starts_with("u_") {
        if let Some((head, tail)) = ident.rsplit_once('_') {
            if let Some(rva) = parse_va_hex(tail, image_base, image_size) {
                return Some((format!("{head}_{rva:#x}"), vec![rva]));
            }
        }
    }
    None
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addresses::Entry;

    #[test]
    fn rewrites_va_identifiers_comments_and_bare_literals_while_preserving_strings_and_hex_floats() {
        let base = 0x0001_4000_0000_u64;
        let size = 0x25e_0000u64;
        let code = r#"
void FUN_14008fa80(longlong param_1)
{
  char *s = "FUN_14008f450 0x141fd1310 should stay literal";
  /* can't resolve 0x141fd1310 */ thunk_FUN_14008f450(PTR_thunk_FUN_140001000_141fd1318, PTR_141fd1320, PTR_custom_141fd1328);
  double f = 0x14008fa80p-4; // don't break FUN_14008f460
  if (DAT_141fd1310 == 0 && param_1 != 0x1000) {
    FUN_14008f450(PTR_FUN_140001000_141fd1318, s_hello_141abc000, 0x141fd1310ULL);
    goto LAB_14008fa94;
  }
  switchD_14008fab0:
  switchdataD_14008fab8();
  joined_r0x14008fac0();
  return;
}
"#;
        let (rewritten, refs) = rewrite_code(code, base, size);
        assert!(rewritten.contains("void FUN_0x8fa80("), "{rewritten}");
        assert!(rewritten.contains("\"FUN_14008f450 0x141fd1310 should stay literal\""), "{rewritten}");
        assert!(
            rewritten.contains("/* can't resolve 0x1fd1310 */ thunk_FUN_0x8f450(PTR_thunk_FUN_0x1000_0x1fd1318, PTR_0x1fd1320, PTR_custom_0x1fd1328);"),
            "{rewritten}"
        );
        assert!(rewritten.contains("double f = 0x14008fa80p-4; // don't break FUN_0x8f460"), "{rewritten}");
        assert!(rewritten.contains("DAT_0x1fd1310 == 0 && param_1 != 0x1000"), "{rewritten}");
        assert!(rewritten.contains("FUN_0x8f450(PTR_FUN_0x1000_0x1fd1318, s_hello_0x1abc000, 0x1fd1310ULL)"), "{rewritten}");
        assert!(rewritten.contains("goto LAB_0x8fa94;"), "{rewritten}");
        assert!(rewritten.contains("switchD_0x8fab0:"), "{rewritten}");
        assert!(rewritten.contains("switchdataD_0x8fab8();"), "{rewritten}");
        assert!(rewritten.contains("joined_r0x8fac0();"), "{rewritten}");
        assert!(refs.contains(&0x8f450));
        assert!(refs.contains(&0x8f460));
        assert!(refs.contains(&0x1000));
        assert!(refs.contains(&0x1fd1318));
        assert!(refs.contains(&0x1fd1320));
        assert!(refs.contains(&0x1fd1328));
        assert!(refs.contains(&0x1fd1310));
        assert!(refs.contains(&0x8fab8));

        // Zero image_base never rewrites bare constants.
        let (no_base, no_base_refs) = rewrite_code("int x = 0x1000;", 0, size);
        assert_eq!(no_base, "int x = 0x1000;");
        assert!(no_base_refs.is_empty());
    }

    #[test]
    fn formats_header_inline_annotations_and_referenced_table() {
        let base = 0x0001_4000_0000_u64;
        let size = 0x25e_0000u64;
        let mut index = Index::new();
        index.insert(
            0x8fa80,
            Entry { kind: "function".into(), name: "string insertion".into(), notes: BTreeSet::from(["game/interface/stream-formatting.md".into()]) },
        );
        index.insert(0x8f450, Entry { kind: "leaf".into(), name: "answers no".into(), notes: BTreeSet::from(["game/countries/advisors.md".into()]) });
        index.insert(0x1fd1310, Entry { kind: "data".into(), name: String::new(), notes: BTreeSet::from(["game/program/startup.md".into()]) });

        let item = DecompileItemResult {
            ok: true,
            requested_rva: 0x8fa94,
            error: None,
            needs_pdata: false,
            entry_rva: Some(0x8fa80),
            offset_in_function: Some(0x14),
            ghidra_name: Some("FUN_14008fa80".into()),
            signature: Some("void FUN_14008fa80(longlong param_1)".into()),
            c_code: None,
            lines: vec![
                DecompileLine { text: "/* leading { comment */".into(), min_rva: None, hit: false },
                DecompileLine { text: "void FUN_14008fa80(longlong param_1)".into(), min_rva: None, hit: false },
                DecompileLine { text: "{".into(), min_rva: None, hit: false },
                DecompileLine { text: "  FUN_14008f450(param_1, 0x141fd1310);".into(), min_rva: Some(0x8fa94), hit: true },
                DecompileLine { text: "}".into(), min_rva: None, hit: false },
            ],
            nearest_line: None,
            nearest_kind: None,
            warnings: vec![],
        };

        let empty_syms = HashMap::new();
        let formatted = format_item("eu4.exe", &item, base, size, &index, &empty_syms, FormatOptions::default());
        assert!(formatted.contains("=== eu4.exe 0x8fa80 (+0x14 from 0x8fa94) (string insertion) ==="), "{formatted}");
        assert!(formatted.contains("notes: game/interface/stream-formatting.md"), "{formatted}");
        assert!(formatted.contains("signature: void FUN_0x8fa80(longlong param_1)"), "{formatted}");
        assert!(formatted.contains(">>>   FUN_0x8f450(param_1, 0x1fd1310);  // <== 0x8fa94 (+0x14); 0x8f450: answers no"), "{formatted}");
        assert!(!formatted.contains("void FUN_0x8fa80(longlong param_1)  //"), "{formatted}");
        assert!(formatted.contains("--- referenced addresses"), "{formatted}");
        assert!(formatted.contains("  0x8f450: answers no [game/countries/advisors.md]"), "{formatted}");
        assert!(formatted.contains("  0x1fd1310: [game/program/startup.md]"), "{formatted}");

        let with_addrs = format_item("eu4.exe", &item, base, size, &index, &empty_syms, FormatOptions { show_addrs: true, context: None, line_range: None });
        assert!(with_addrs.contains(">>> 0x8fa94 |   FUN_0x8f450(param_1, 0x1fd1310);"), "{with_addrs}");

        let dll_formatted = format_item("pops_api.dll", &item, base, size, &Index::new(), &empty_syms, FormatOptions::default());
        assert!(!dll_formatted.contains("answers no"), "{dll_formatted}");
        assert!(!dll_formatted.contains("referenced addresses"), "{dll_formatted}");

        // Overlay-renamed globals and functions keep RVA provenance on lines and
        // footer, while member accesses (`->`, `.`), comments, and header lines
        // do not trigger false-positive symbol annotations.
        let syms = HashMap::from([("g_world".into(), 0x1fd1310), ("check_no".into(), 0x8f450)]);
        let renamed_item = DecompileItemResult {
            ok: true,
            requested_rva: 0x8fa80,
            error: None,
            needs_pdata: false,
            entry_rva: Some(0x8fa80),
            offset_in_function: Some(0),
            ghidra_name: Some("check_no".into()),
            signature: Some("void check_no(void)".into()),
            c_code: None,
            lines: vec![
                DecompileLine { text: "void check_no(void)".into(), min_rva: None, hit: false },
                DecompileLine { text: "{".into(), min_rva: None, hit: false },
                DecompileLine { text: "  check_no(g_world);".into(), min_rva: Some(0x8fa88), hit: false },
                DecompileLine { text: "  obj->g_world = s.check_no; /* g_world */ // check_no".into(), min_rva: Some(0x8fa90), hit: false },
                DecompileLine { text: "}".into(), min_rva: None, hit: false },
            ],
            nearest_line: None,
            nearest_kind: None,
            warnings: vec![],
        };
        let renamed_out = format_item("eu4.exe", &renamed_item, base, size, &index, &syms, FormatOptions::default());
        assert!(!renamed_out.contains("void check_no(void)  //"), "{renamed_out}");
        assert!(renamed_out.contains("  check_no(g_world);  // 0x8f450: answers no; 0x1fd1310"), "{renamed_out}");
        assert!(renamed_out.contains("  obj->g_world = s.check_no; /* g_world */ // check_no\n"), "{renamed_out}");
        assert!(renamed_out.contains("  0x1fd1310: g_world [game/program/startup.md]"), "{renamed_out}");
    }

    #[test]
    fn context_line_range_nearest_and_c_code_fallback_behave_cleanly() {
        let base = 0x0001_4000_0000_u64;
        let size = 0x25e_0000u64;
        let mut index = Index::new();
        index.insert(0x8f450, Entry { kind: "leaf".into(), name: "early helper".into(), notes: BTreeSet::from(["game/a.md".into()]) });
        index.insert(0x8f460, Entry { kind: "leaf".into(), name: "target helper".into(), notes: BTreeSet::from(["game/b.md".into()]) });

        let multi_hit = DecompileItemResult {
            ok: true,
            requested_rva: 0x8fac0,
            error: None,
            needs_pdata: false,
            entry_rva: Some(0x8fa80),
            offset_in_function: Some(0x40),
            ghidra_name: Some("FUN_14008fa80".into()),
            signature: Some("void FUN_14008fa80(void)".into()),
            c_code: None,
            lines: vec![
                DecompileLine { text: "void FUN_14008fa80(void)".into(), min_rva: None, hit: false },
                DecompileLine { text: "{".into(), min_rva: None, hit: false },
                DecompileLine { text: "  FUN_14008f450();".into(), min_rva: Some(0x8fa88), hit: true },
                DecompileLine { text: "  int a = 1;".into(), min_rva: Some(0x8fa90), hit: false },
                DecompileLine { text: "  int b = 2;".into(), min_rva: Some(0x8fa98), hit: false },
                DecompileLine { text: "  int c = 3;".into(), min_rva: Some(0x8faa0), hit: false },
                DecompileLine { text: "  int d = 4;".into(), min_rva: Some(0x8fab0), hit: false },
                DecompileLine { text: "  FUN_14008f460();".into(), min_rva: Some(0x8fac0), hit: true },
                DecompileLine { text: "  return;".into(), min_rva: Some(0x8fad0), hit: false },
                DecompileLine { text: "}".into(), min_rva: None, hit: false },
            ],
            nearest_line: None,
            nearest_kind: None,
            warnings: vec![],
        };

        let empty_syms = HashMap::new();
        // Disjoint hit windows produce two separate slices.
        let disjoint =
            format_item("eu4.exe", &multi_hit, base, size, &index, &empty_syms, FormatOptions { show_addrs: false, context: Some(1), line_range: None });
        assert!(disjoint.contains("--- lines 2..=4 of 10"), "{disjoint}");
        assert!(disjoint.contains("--- lines 7..=9 of 10"), "{disjoint}");

        // Larger context merges overlapping windows into one slice.
        let merged =
            format_item("eu4.exe", &multi_hit, base, size, &index, &empty_syms, FormatOptions { show_addrs: false, context: Some(3), line_range: None });
        assert!(merged.contains("--- lines 1..=10 of 10") || !merged.contains("--- lines"), "{merged}");

        // Line range past EOF reports note without panicking.
        let past_eof = format_item(
            "eu4.exe",
            &multi_hit,
            base,
            size,
            &index,
            &empty_syms,
            FormatOptions { show_addrs: false, context: None, line_range: Some(LineRange { start: 20, end: Some(30) }) },
        );
        assert!(past_eof.contains("past end of function (10 lines)"), "{past_eof}");

        // Nearest-line fallback (e.g. prologue) shows line numbers and `~>` marker even unsliced.
        let prologue = DecompileItemResult {
            ok: true,
            requested_rva: 0x8fa84,
            error: None,
            needs_pdata: false,
            entry_rva: Some(0x8fa80),
            offset_in_function: Some(4),
            ghidra_name: Some("FUN_14008fa80".into()),
            signature: Some("void FUN_14008fa80(void)".into()),
            c_code: None,
            lines: vec![
                DecompileLine { text: "void FUN_14008fa80(void)".into(), min_rva: None, hit: false },
                DecompileLine { text: "{".into(), min_rva: None, hit: false },
                DecompileLine { text: "  FUN_14008f450();".into(), min_rva: Some(0x8fa88), hit: false },
                DecompileLine { text: "}".into(), min_rva: None, hit: false },
            ],
            nearest_line: Some(3),
            nearest_kind: Some("following".into()),
            warnings: vec![],
        };
        let unsliced = format_item("eu4.exe", &prologue, base, size, &index, &empty_syms, FormatOptions::default());
        assert!(unsliced.contains("nearest following line is L3"), "{unsliced}");
        assert!(unsliced.contains("~>  3:   FUN_0x8f450();  // nearest to 0x8fa84 (+0x4); 0x8f450: early helper"), "{unsliced}");

        let ctx_nearest =
            format_item("eu4.exe", &prologue, base, size, &index, &empty_syms, FormatOptions { show_addrs: false, context: Some(0), line_range: None });
        assert!(ctx_nearest.contains("--- lines 3..=3 of 4"), "{ctx_nearest}");
        assert!(ctx_nearest.contains("~>  3:   FUN_0x8f450();"), "{ctx_nearest}");

        // Entry RVA with `--context` emits note and shows full function, including c_code fallback.
        let legacy_entry = DecompileItemResult {
            ok: true,
            requested_rva: 0x8fa80,
            error: None,
            needs_pdata: false,
            entry_rva: Some(0x8fa80),
            offset_in_function: Some(0),
            ghidra_name: Some("FUN_14008fa80".into()),
            signature: Some("void FUN_14008fa80(void)".into()),
            c_code: Some("void FUN_14008fa80(void)\n{\n  FUN_14008f450();\n}\n".into()),
            lines: vec![],
            nearest_line: None,
            nearest_kind: None,
            warnings: vec![],
        };
        let entry_ctx =
            format_item("eu4.exe", &legacy_entry, base, size, &index, &empty_syms, FormatOptions { show_addrs: false, context: Some(2), line_range: None });
        assert!(entry_ctx.contains("--context applies to interior RVAs"), "{entry_ctx}");
        assert!(entry_ctx.contains("FUN_0x8f450();  // 0x8f450: early helper"), "{entry_ctx}");
    }
}
