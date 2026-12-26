//! Persistent Ghidra headless decompilation (`cargo xtask decompile`).
mod bridge;
mod config;
mod format;
mod types;

use crate::{addresses, disasm, Result};
use bridge::DecompileTarget;
use eu4_harmony_analysis as analysis;
use format::{FormatOptions, LineRange};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

const DEFAULT_TIMEOUT_SECONDS: u32 = 60;

#[derive(Debug)]
enum Mode {
    Init {
        rebuild: bool,
    },
    Status,
    Stop {
        module: Option<String>,
    },
    Query {
        rvas: Vec<u64>,
        oneshot: bool,
        timeout_seconds: u32,
        format_options: FormatOptions,
        no_types: bool,
        sig_spec: Option<String>,
        type_specs: Vec<String>,
    },
}

#[derive(Debug)]
struct ParsedDecompile {
    mode: Mode,
    module: String,
    game_dir: Option<PathBuf>,
}

pub fn run(raw: &[String]) -> Result<()> {
    let parsed = parse_args(raw)?;
    let dev_dir = crate::dev_dir_path()?;

    match parsed.mode {
        Mode::Status => return bridge::print_status(&dev_dir),
        Mode::Stop { module } => return bridge::stop_daemons(&dev_dir, module.as_deref()),
        Mode::Init { .. } | Mode::Query { .. } => {}
    }

    let toolchain = config::resolve_toolchain(&dev_dir)?;
    let dir = eu4_harmony_folders::game_dir(parsed.game_dir.as_deref())?;
    let module_path = dir.join(&parsed.module);
    if !module_path.is_file() {
        return Err(format!("cannot find {}", module_path.display()));
    }
    let bridge_hash = bridge::bridge_hash();

    match parsed.mode {
        Mode::Init { rebuild } => {
            let sha256 = crate::saves::hash_file(&module_path)?;
            config::record_sha256(&dev_dir, &module_path, &sha256);
            let layout = config::project_layout(&dev_dir, &parsed.module, &sha256, &bridge_hash);
            if !rebuild {
                if let Some(ready) = layout.read_ready() {
                    println!("already initialized: {} ({}) at {}", ready.module, &ready.sha256[..16.min(ready.sha256.len())], layout.root.display());
                    return Ok(());
                }
            }
            let (image_base, image_size) = read_pe_image_bounds(&module_path)?;
            println!("initializing persistent Ghidra project for {} ({})...", parsed.module, &sha256[..16.min(sha256.len())]);
            println!("cache: {}", layout.root.display());
            println!("heap: {}", toolchain.max_mem);
            let marker = bridge::init_project(&toolchain, &layout, &module_path, image_base, image_size, rebuild)?;
            println!("ready: {} ({}) at {}", marker.module, &marker.sha256[..16.min(marker.sha256.len())], layout.root.display());
            Ok(())
        }
        Mode::Query { rvas, oneshot, timeout_seconds, format_options, no_types, sig_spec, type_specs } => {
            let sha256 = config::resolve_cached_sha256(&dev_dir, &module_path)?;
            let layout = config::project_layout(&dev_dir, &parsed.module, &sha256, &bridge_hash);
            let ready = layout.read_ready().ok_or_else(|| {
                let module_flag = if parsed.module.eq_ignore_ascii_case("eu4.exe") { String::new() } else { format!(" --module {}", parsed.module) };
                format!(
                    "no analyzed Ghidra project for {} ({}); run `cargo xtask decompile --init{module_flag}` first",
                    parsed.module,
                    &sha256[..16.min(sha256.len())]
                )
            })?;

            let is_eu4 = parsed.module.eq_ignore_ascii_case("eu4.exe");
            let overlay = if is_eu4 && !no_types { types::load(&crate::repo())? } else { None };
            let query_override = if let Some(ref sig) = sig_spec {
                Some(types::parse_cli_signature(sig, overlay.as_ref())?)
            } else if !type_specs.is_empty() {
                let parsed_ov = types::parse_cli_type_overrides(&type_specs, overlay.as_ref())?;
                (!parsed_ov.is_empty()).then_some(parsed_ov)
            } else {
                None
            };

            let (image_base, mut results) = if oneshot {
                // Oneshot pays JVM startup per invocation, so resolve `.pdata` upfront.
                let exceptions = load_exception_table(&module_path);
                let targets: Vec<DecompileTarget> = rvas
                    .iter()
                    .map(|&rva| DecompileTarget {
                        rva,
                        pdata_start: exceptions.as_ref().and_then(|ex| u32::try_from(rva).ok().and_then(|r| ex.primary(r)).map(u64::from)),
                        allow_transient_recovery: true,
                        r#override: query_override.clone(),
                    })
                    .collect();
                bridge::decompile_oneshot(&toolchain, &layout, &targets, timeout_seconds, ready.image_base, overlay.as_ref())?
            } else {
                // Warm fast path: do not read `eu4.exe` from disk and forbid transient
                // recovery on pass 1 so interior/chained RVAs never get recovered at a
                // mid-function address before `.pdata` is consulted.
                let initial_targets: Vec<DecompileTarget> = rvas
                    .iter()
                    .map(|&rva| DecompileTarget { rva, pdata_start: None, allow_transient_recovery: false, r#override: query_override.clone() })
                    .collect();
                bridge::decompile_warm(&toolchain, &layout, &initial_targets, timeout_seconds, overlay.as_ref())?
            };

            if results.len() != rvas.len() {
                return Err(format!("Ghidra bridge returned {} result(s) for {} requested RVA(s)", results.len(), rvas.len()));
            }

            if !oneshot {
                let missed_indices: Vec<usize> = results.iter().enumerate().filter_map(|(idx, item)| (!item.ok && item.needs_pdata).then_some(idx)).collect();
                if !missed_indices.is_empty() {
                    let exceptions = load_exception_table(&module_path);
                    let retry_targets: Vec<DecompileTarget> = missed_indices
                        .iter()
                        .map(|&idx| {
                            let rva = rvas[idx];
                            DecompileTarget {
                                rva,
                                pdata_start: exceptions.as_ref().and_then(|ex| u32::try_from(rva).ok().and_then(|r| ex.primary(r)).map(u64::from)),
                                allow_transient_recovery: true,
                                r#override: query_override.clone(),
                            }
                        })
                        .collect();
                    let (_, retried) = bridge::decompile_warm(&toolchain, &layout, &retry_targets, timeout_seconds, overlay.as_ref())?;
                    if retried.len() != missed_indices.len() {
                        return Err(format!("Ghidra bridge returned {} retry result(s) for {} missed RVA(s)", retried.len(), missed_indices.len()));
                    }
                    for (slot, item) in missed_indices.into_iter().zip(retried) {
                        results[slot] = item;
                    }
                }
            }

            let index = if is_eu4 { addresses::load(&crate::repo()).unwrap_or_default() } else { BTreeMap::new() };
            let symbol_rvas = overlay.as_ref().map_or_else(HashMap::new, types::WireOverlay::symbol_rvas);

            let mut any_failed = false;
            for (i, item) in results.iter().enumerate() {
                if !item.ok {
                    any_failed = true;
                }
                if i > 0 {
                    println!();
                }
                print!("{}", format::format_item(&parsed.module, item, image_base, ready.image_size, &index, &symbol_rvas, format_options));
            }
            if any_failed {
                Err("one or more functions failed to decompile".into())
            } else {
                Ok(())
            }
        }
        Mode::Status | Mode::Stop { .. } => unreachable!(),
    }
}

/// Reads PE32+ `(ImageBase, SizeOfImage)` from the file header without reading
/// or mapping the whole binary.
fn read_pe_image_bounds(path: &Path) -> Result<(u64, u64)> {
    const PE_OPTIONAL_NEEDED: usize = 60;
    let mut file = File::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut head = [0u8; 4096];
    let mut read_total = 0usize;
    while read_total < head.len() {
        let n = file.read(&mut head[read_total..]).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        read_total += n;
    }
    let buf = &head[..read_total];
    if buf.len() < 0x40 || &buf[..2] != b"MZ" {
        return Err(format!("{} is not a PE image", path.display()));
    }
    let pe = u32::from_le_bytes(buf[0x3c..0x40].try_into().unwrap()) as usize;
    let need = pe.checked_add(24 + PE_OPTIONAL_NEEDED).ok_or_else(|| format!("{} has an invalid PE header", path.display()))?;
    let mut pe_buf = [0u8; 24 + PE_OPTIONAL_NEEDED];
    let pe_hdr: &[u8] = if need <= buf.len() {
        &buf[pe..need]
    } else {
        file.seek(SeekFrom::Start(pe as u64)).map_err(|e| format!("cannot seek {}: {e}", path.display()))?;
        file.read_exact(&mut pe_buf).map_err(|_| format!("{} is truncated", path.display()))?;
        &pe_buf
    };
    if &pe_hdr[..4] != b"PE\0\0" {
        return Err(format!("{} is not a PE image", path.display()));
    }
    let opt_size = usize::from(u16::from_le_bytes(pe_hdr[20..22].try_into().unwrap()));
    if opt_size < PE_OPTIONAL_NEEDED {
        return Err(format!("{} has a truncated optional header ({opt_size} bytes)", path.display()));
    }
    let opt = &pe_hdr[24..];
    if u16::from_le_bytes(opt[0..2].try_into().unwrap()) != 0x20b {
        return Err(format!("{} is not a PE32+ image", path.display()));
    }
    let image_base = u64::from_le_bytes(opt[24..32].try_into().unwrap());
    let image_size = u64::from(u32::from_le_bytes(opt[56..60].try_into().unwrap()));
    Ok((image_base, image_size))
}

fn load_exception_table(path: &Path) -> Option<analysis::ExceptionTable> {
    let bytes = std::fs::read(path).ok()?;
    let pe = analysis::PeImage::from_file(bytes)?;
    analysis::ExceptionTable::from_image(&pe)
}

fn module_prefix_matches(prefix: &str, active_module: &str) -> bool {
    if prefix.eq_ignore_ascii_case(active_module) {
        return true;
    }
    if let Some(stem) = active_module.rsplit_once('.').map(|(s, _)| s) {
        if !stem.is_empty() && prefix.eq_ignore_ascii_case(stem) {
            return true;
        }
    }
    false
}

fn parse_rva(raw: &str, active_module: &str) -> Result<u64> {
    let trimmed = raw.trim();
    let hex_part = if let Some((prefix, rest)) = trimmed.split_once('+') {
        let prefix = prefix.trim();
        if prefix.is_empty() {
            return Err(format!("invalid RVA {raw:?} (expected hex such as 0x8fa80 or {active_module}+0x8fa80)"));
        }
        if !module_prefix_matches(prefix, active_module) {
            let hint = if prefix.contains('.') && disasm::validate_module_name(prefix).is_ok() {
                format!("pass --module {prefix}")
            } else {
                String::from("pass --module <file> to target another module")
            };
            return Err(format!("RVA prefix {prefix:?} does not match active module {active_module:?} ({hint})"));
        }
        rest.trim()
    } else {
        trimmed
    };
    let hex = hex_part.strip_prefix("0x").or_else(|| hex_part.strip_prefix("0X")).unwrap_or(hex_part);
    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid RVA {raw:?} (expected hex such as 0x8fa80 or {active_module}+0x8fa80)"));
    }
    let rva = u64::from_str_radix(hex, 16).map_err(|_| format!("invalid RVA {raw:?}"))?;
    if rva > i64::MAX as u64 {
        return Err(format!("RVA {raw:?} exceeds maximum supported offset"));
    }
    Ok(rva)
}

fn parse_line_range(raw: &str) -> Result<LineRange> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("--lines needs a range such as 20..80, 20.., ..80, or 42".into());
    }
    let parse_pos = |s: &str| -> Result<usize> {
        let n: usize = s.parse().map_err(|_| format!("invalid line number {s:?} in --lines {raw:?}"))?;
        if n == 0 {
            return Err(format!("line numbers in --lines are 1-based (got {raw:?})"));
        }
        Ok(n)
    };
    let (inclusive, split) = match trimmed.split_once("..=") {
        Some(pair) => (true, Some(pair)),
        None => (false, trimmed.split_once("..")),
    };
    match split {
        Some((start_s, end_s)) => {
            let start_s = start_s.trim();
            let end_s = end_s.trim();
            if inclusive && end_s.is_empty() {
                return Err(format!("--lines {raw:?} requires an end line after '..='"));
            }
            let start = if start_s.is_empty() { 1 } else { parse_pos(start_s)? };
            let end = if end_s.is_empty() { None } else { Some(parse_pos(end_s)?) };
            if let Some(end_val) = end {
                if end_val < start {
                    return Err(format!("--lines end ({end_val}) must be >= start ({start})"));
                }
            }
            Ok(LineRange { start, end })
        }
        None => {
            let single = parse_pos(trimmed)?;
            Ok(LineRange { start: single, end: Some(single) })
        }
    }
}

fn parse_args(raw: &[String]) -> Result<ParsedDecompile> {
    let mut init = false;
    let mut rebuild = false;
    let mut status = false;
    let mut stop = false;
    let mut oneshot = false;
    let mut show_addrs = false;
    let mut no_types = false;
    let mut context: Option<usize> = None;
    let mut line_range: Option<LineRange> = None;
    let mut sig_spec: Option<String> = None;
    let mut type_specs: Vec<String> = Vec::new();
    let mut module: Option<String> = None;
    let mut game_dir: Option<PathBuf> = None;
    let mut timeout_seconds = DEFAULT_TIMEOUT_SECONDS;
    let mut raw_rvas = Vec::new();

    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--init" => {
                init = true;
                i += 1;
            }
            "--rebuild" => {
                rebuild = true;
                i += 1;
            }
            "--status" => {
                status = true;
                i += 1;
            }
            "--stop" => {
                stop = true;
                i += 1;
            }
            "--oneshot" => {
                oneshot = true;
                i += 1;
            }
            "--addrs" => {
                show_addrs = true;
                i += 1;
            }
            "--no-types" => {
                no_types = true;
                i += 1;
            }
            "--sig" => {
                let value = raw.get(i + 1).ok_or("--sig needs a function signature such as \"bool(Unit* u, Province* p)\"")?;
                if sig_spec.is_some() {
                    return Err("--sig may only be given once".into());
                }
                sig_spec = Some(value.clone());
                i += 2;
            }
            "--type" => {
                let value = raw.get(i + 1).ok_or("--type needs `<target>=<type>` such as `param_1=Unit*`")?;
                type_specs.push(value.clone());
                i += 2;
            }
            "--context" => {
                let value = raw.get(i + 1).ok_or("--context needs a line count")?;
                let n: usize = value.parse().map_err(|_| format!("--context takes a non-negative integer; {value:?} is not one"))?;
                context = Some(n);
                i += 2;
            }
            "--lines" => {
                let value = raw.get(i + 1).ok_or("--lines needs a range such as 20..80")?;
                line_range = Some(parse_line_range(value)?);
                i += 2;
            }
            "--module" => {
                let value = raw.get(i + 1).ok_or("--module needs a file name")?;
                module = Some(disasm::validate_module_name(value)?.to_string());
                i += 2;
            }
            "--game-dir" => {
                let value = raw.get(i + 1).ok_or("--game-dir needs a folder path")?;
                game_dir = Some(PathBuf::from(value));
                i += 2;
            }
            "--timeout" => {
                let value = raw.get(i + 1).ok_or("--timeout needs seconds")?;
                let secs: u32 = value.parse().map_err(|_| format!("--timeout takes positive whole seconds; {value:?} is not one"))?;
                if secs == 0 {
                    return Err("--timeout must be at least 1 second".into());
                }
                timeout_seconds = secs;
                i += 2;
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown option {other}; cargo xtask --help lists them"));
            }
            positional => {
                raw_rvas.push(positional);
                i += 1;
            }
        }
    }

    let action_flags = u8::from(init || rebuild) + u8::from(status) + u8::from(stop);
    if action_flags > 1 {
        return Err("--init/--rebuild, --status, and --stop cannot be combined".into());
    }
    let has_query_formatting = show_addrs || no_types || context.is_some() || line_range.is_some() || sig_spec.is_some() || !type_specs.is_empty();
    if status {
        if !raw_rvas.is_empty() || module.is_some() || oneshot || has_query_formatting {
            return Err("--status takes no RVA, --module, --oneshot, or query flags".into());
        }
        return Ok(ParsedDecompile { mode: Mode::Status, module: String::from("eu4.exe"), game_dir });
    }
    if stop {
        if !raw_rvas.is_empty() || oneshot || has_query_formatting {
            return Err("--stop takes no RVA, --oneshot, or query flags".into());
        }
        return Ok(ParsedDecompile { mode: Mode::Stop { module }, module: String::from("eu4.exe"), game_dir });
    }
    if init || rebuild {
        if !raw_rvas.is_empty() || oneshot || has_query_formatting {
            return Err("--init/--rebuild takes no RVA, --oneshot, or query flags".into());
        }
        return Ok(ParsedDecompile { mode: Mode::Init { rebuild }, module: module.unwrap_or_else(|| String::from("eu4.exe")), game_dir });
    }
    if context.is_some() && line_range.is_some() {
        return Err("--context and --lines cannot be combined".into());
    }
    if sig_spec.is_some() && !type_specs.is_empty() {
        return Err("--sig and --type cannot be combined".into());
    }
    if raw_rvas.is_empty() {
        return Err("decompile needs one or more RVAs, or --init / --status / --stop".into());
    }
    if (sig_spec.is_some() || !type_specs.is_empty()) && raw_rvas.len() > 1 {
        return Err("--sig and --type apply to a single target RVA at a time".into());
    }
    let active_module = module.unwrap_or_else(|| String::from("eu4.exe"));
    let rvas = raw_rvas.iter().map(|raw| parse_rva(raw, &active_module)).collect::<Result<Vec<_>>>()?;
    Ok(ParsedDecompile {
        mode: Mode::Query { rvas, oneshot, timeout_seconds, format_options: FormatOptions { show_addrs, context, line_range }, no_types, sig_spec, type_specs },
        module: active_module,
        game_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modes_formatting_and_module_prefixed_rvas() {
        let s = |vals: &[&str]| vals.iter().map(|v| (*v).to_string()).collect::<Vec<_>>();
        assert!(matches!(parse_args(&s(&["--init"])).unwrap().mode, Mode::Init { rebuild: false }));
        assert!(matches!(parse_args(&s(&["--rebuild", "--module", "pops_api.dll"])).unwrap().mode, Mode::Init { rebuild: true }));
        assert!(matches!(parse_args(&s(&["--status"])).unwrap().mode, Mode::Status));
        assert!(matches!(parse_args(&s(&["--stop"])).unwrap().mode, Mode::Stop { module: None }));
        assert!(matches!(parse_args(&s(&["--stop", "--module", "pops_api.dll"])).unwrap().mode, Mode::Stop { module: Some(_) }));
        match parse_args(&s(&["eu4.exe+0x8fa80", "eu4+8f450", "--oneshot", "--timeout", "90", "--addrs", "--context", "20", "--no-types"])).unwrap().mode {
            Mode::Query { rvas, oneshot, timeout_seconds, format_options, no_types, sig_spec, type_specs } => {
                assert_eq!(rvas, [0x8fa80, 0x8f450]);
                assert!(oneshot);
                assert!(no_types);
                assert_eq!(timeout_seconds, 90);
                assert_eq!(format_options, FormatOptions { show_addrs: true, context: Some(20), line_range: None });
                assert_eq!(sig_spec, None);
                assert!(type_specs.is_empty());
            }
            _ => panic!("expected query mode"),
        }
        match parse_args(&s(&["0x1a2280", "--type", "param_1=Unit*", "--type", "param_2=Province*"])).unwrap().mode {
            Mode::Query { rvas, type_specs, .. } => {
                assert_eq!(rvas, [0x1a2280]);
                assert_eq!(type_specs, ["param_1=Unit*", "param_2=Province*"]);
            }
            _ => panic!("expected query mode"),
        }
        assert!(parse_args(&s(&["--sig", "bool(Unit* u)", "--type", "param_1=Unit*", "0x1a2280"])).is_err());
        assert!(parse_args(&s(&["--type", "param_1=Unit*", "0x1a2280", "0x8fa80"])).is_err());
        match parse_args(&s(&["pops_api+0x6bd70", "--module", "pops_api.dll", "--lines", "10 ..= 40"])).unwrap().mode {
            Mode::Query { rvas, format_options, .. } => {
                assert_eq!(rvas, [0x6bd70]);
                assert_eq!(format_options.line_range, Some(LineRange { start: 10, end: Some(40) }));
            }
            _ => panic!("expected query mode"),
        }
        assert!(parse_args(&s(&[])).is_err());
        assert!(parse_args(&s(&["--init", "--status"])).is_err());
        assert!(parse_args(&s(&["--init", "0x8fa80"])).is_err());
        assert!(parse_args(&s(&["--timeout", "0", "0x8fa80"])).is_err());
        assert!(parse_args(&s(&["--context", "10", "--lines", "1..5", "0x8fa80"])).is_err());
        assert!(parse_args(&s(&["pops_api.dll+0x6bd70"])).unwrap_err().contains("--module pops_api.dll"));
        assert!(parse_args(&s(&["pops_api+0x6bd70"])).unwrap_err().contains("pass --module <file>"));
        assert!(parse_args(&s(&["0xffffffffffffffff"])).unwrap_err().contains("exceeds maximum"));
        assert!(parse_line_range("0..5").is_err());
        assert!(parse_line_range("10..5").is_err());
        assert!(parse_line_range("10..=").is_err());
        assert!(parse_line_range("..=").is_err());
        assert_eq!(parse_line_range("..25").unwrap(), LineRange { start: 1, end: Some(25) });
        assert_eq!(parse_line_range("15..").unwrap(), LineRange { start: 15, end: None });
        assert_eq!(parse_line_range("42").unwrap(), LineRange { start: 42, end: Some(42) });
    }

    #[test]
    fn reads_pe32_plus_bounds_and_rejects_malformed_headers() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("eu4h-pe-bounds-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();

        let make_pe = |pe_off: usize, opt_size: u16, magic: u16, base: u64, size: u32| -> Vec<u8> {
            let mut buf = vec![0u8; pe_off + 24 + 64];
            buf[0..2].copy_from_slice(b"MZ");
            buf[0x3c..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());
            buf[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
            buf[pe_off + 20..pe_off + 22].copy_from_slice(&opt_size.to_le_bytes());
            let opt = pe_off + 24;
            buf[opt..opt + 2].copy_from_slice(&magic.to_le_bytes());
            buf[opt + 24..opt + 32].copy_from_slice(&base.to_le_bytes());
            buf[opt + 56..opt + 60].copy_from_slice(&size.to_le_bytes());
            buf
        };

        let valid = dir.join("valid.exe");
        std::fs::write(&valid, make_pe(0x80, 0xf0, 0x20b, 0x1_4000_0000, 0x25e_0000)).unwrap();
        assert_eq!(read_pe_image_bounds(&valid).unwrap(), (0x1_4000_0000, 0x25e_0000));

        // PE header past 4096 bytes exercises the Seek + read_exact path.
        let far_pe = dir.join("far.exe");
        std::fs::write(&far_pe, make_pe(5000, 0xf0, 0x20b, 0x1_8000_0000, 0x40_0000)).unwrap();
        assert_eq!(read_pe_image_bounds(&far_pe).unwrap(), (0x1_8000_0000, 0x40_0000));

        let pe32 = dir.join("pe32.exe");
        std::fs::write(&pe32, make_pe(0x80, 0xe0, 0x10b, 0x40_0000, 0x10_0000)).unwrap();
        assert!(read_pe_image_bounds(&pe32).unwrap_err().contains("PE32+"));

        let short_opt = dir.join("short-opt.exe");
        std::fs::write(&short_opt, make_pe(0x80, 40, 0x20b, 0x1_4000_0000, 0x10_0000)).unwrap();
        assert!(read_pe_image_bounds(&short_opt).unwrap_err().contains("truncated optional header"));

        let truncated = dir.join("truncated.exe");
        std::fs::write(&truncated, b"MZshort").unwrap();
        assert!(read_pe_image_bounds(&truncated).unwrap_err().contains("not a PE image"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
