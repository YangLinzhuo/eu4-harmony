//! Verified game type definitions (`docs/game/types.toml`) and CLI `--type` /
//! `--sig` override parsing for `cargo xtask decompile`.
//!
//! All parsing, topological ordering, size/overlap checking, and identifier
//! validation happen here in Rust so `HarmonyDecompileBridge.java` receives a
//! pre-validated structured JSON overlay.
use crate::Result;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

/// Repository-relative path of the curated game type definitions.
pub const TYPES_PATH: &str = "docs/game/types.toml";
/// Size of the 1.37.5 `eu4.exe` image (matching `addresses.rs`).
const MAX_EU4_IMAGE_SIZE: u64 = 0x25e_0000;
/// Pointer width on Windows x64.
const PTR_SIZE: usize = 8;
/// Upper bound on struct sizes, field offsets, and array byte sizes (well within Java `int`).
const MAX_TYPE_BYTES: usize = 0x1000_0000;
/// Upper bound on 1-based parameter indices in `--type`.
const MAX_PARAM_INDEX: usize = 64;

/// Pre-validated type expression sent to `HarmonyDecompileBridge.java`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireType {
    Primitive { name: String },
    Named { name: String },
    Pointer { inner: Box<WireType> },
    Array { inner: Box<WireType>, count: usize },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WireEnumValue {
    pub name: String,
    pub value: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WireEnum {
    pub name: String,
    pub size: usize,
    pub values: Vec<WireEnumValue>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WireField {
    pub offset: usize,
    pub name: String,
    #[serde(rename = "type")]
    pub ty: WireType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WireStruct {
    pub name: String,
    pub size: usize,
    pub fields: Vec<WireField>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WireTypedef {
    pub name: String,
    pub target: WireType,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WireGlobal {
    pub rva: u64,
    pub name: String,
    #[serde(rename = "type")]
    pub ty: WireType,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WireParam {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: WireType,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WireFunction {
    pub rva: u64,
    pub name: String,
    pub return_type: WireType,
    pub params: Vec<WireParam>,
}

/// Complete, topologically ordered type/symbol overlay derived from `types.toml`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WireOverlay {
    pub hash: String,
    pub enums: Vec<WireEnum>,
    pub structs: Vec<WireStruct>,
    pub typedefs: Vec<WireTypedef>,
    pub globals: Vec<WireGlobal>,
    pub functions: Vec<WireFunction>,
}

impl WireOverlay {
    /// Maps every overlay symbol name (`globals` and `functions`) back to its
    /// RVA so formatted pseudocode preserves RVA provenance in annotations and
    /// the `--- referenced addresses` footer.
    pub fn symbol_rvas(&self) -> HashMap<String, u64> {
        let mut map = HashMap::with_capacity(self.globals.len() + self.functions.len());
        for g in &self.globals {
            map.insert(g.name.clone(), g.rva);
        }
        for f in &self.functions {
            map.insert(f.name.clone(), f.rva);
        }
        map
    }
}

/// One parameter override from `--type param_N=<type>[:<name>]`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ParamOverride {
    /// 1-based parameter ordinal (`param_1` => `1`).
    pub index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub ty: WireType,
}

/// Per-query temporary signature/parameter override (`--sig` / `--type`).
#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
pub struct QueryOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_type: Option<WireType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_params: Option<Vec<WireParam>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub param_overrides: Vec<ParamOverride>,
}

impl QueryOverride {
    pub fn is_empty(&self) -> bool {
        self.name.is_none() && self.return_type.is_none() && self.full_params.is_none() && self.param_overrides.is_empty()
    }
}

/// Loads and validates `docs/game/types.toml` from `repo`, returning `Ok(None)`
/// if the file does not exist.
pub fn load(repo: &Path) -> Result<Option<WireOverlay>> {
    let path = repo.join(TYPES_PATH);
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    parse_types_toml(&text).map(Some)
}

/// Parses and validates a `types.toml` document into a [`WireOverlay`].
pub fn parse_types_toml(text: &str) -> Result<WireOverlay> {
    let root: toml::Table = text.parse().map_err(|e| format!("{TYPES_PATH}: {e}"))?;
    for key in root.keys() {
        if !matches!(key.as_str(), "typedefs" | "enums" | "structs" | "globals" | "functions") {
            return Err(format!("{TYPES_PATH}: unknown top-level section [{key}] (expected typedefs, enums, structs, globals, functions)"));
        }
    }

    let mut raw_typedefs: BTreeMap<String, WireType> = BTreeMap::new();
    let mut raw_enums: BTreeMap<String, WireEnum> = BTreeMap::new();
    let mut raw_structs: BTreeMap<String, RawStruct> = BTreeMap::new();
    let mut all_type_names: BTreeSet<String> = BTreeSet::new();

    if let Some(table) = root.get("typedefs").and_then(toml::Value::as_table) {
        for (name, val) in table {
            validate_type_name(name, "typedef")?;
            if !all_type_names.insert(name.clone()) {
                return Err(format!("{TYPES_PATH}: duplicate type name {name:?}"));
            }
            let target_str = val.as_str().ok_or_else(|| format!("{TYPES_PATH}: typedef {name:?} must be a type string"))?;
            let target = parse_type_expr(target_str)?;
            raw_typedefs.insert(name.clone(), target);
        }
    } else if root.contains_key("typedefs") {
        return Err(format!("{TYPES_PATH}: [typedefs] must be a table"));
    }

    if let Some(table) = root.get("enums").and_then(toml::Value::as_table) {
        for (name, val) in table {
            validate_type_name(name, "enum")?;
            if !all_type_names.insert(name.clone()) {
                return Err(format!("{TYPES_PATH}: duplicate type name {name:?}"));
            }
            let tbl = val.as_table().ok_or_else(|| format!("{TYPES_PATH}: [enums.{name}] must be a table"))?;
            for k in tbl.keys() {
                if !matches!(k.as_str(), "size" | "values") {
                    return Err(format!("{TYPES_PATH}: [enums.{name}]: unknown key {k:?}"));
                }
            }
            let size = tbl.get("size").and_then(toml::Value::as_integer).ok_or_else(|| format!("{TYPES_PATH}: [enums.{name}] needs integer size"))?;
            if !matches!(size, 1 | 2 | 4 | 8) {
                return Err(format!("{TYPES_PATH}: [enums.{name}].size must be 1, 2, 4, or 8 (got {size})"));
            }
            let vals_tbl = tbl.get("values").and_then(toml::Value::as_table).ok_or_else(|| format!("{TYPES_PATH}: [enums.{name}] needs a values table"))?;
            if vals_tbl.is_empty() {
                return Err(format!("{TYPES_PATH}: [enums.{name}].values must not be empty"));
            }
            let mut values = Vec::with_capacity(vals_tbl.len());
            for (vname, vnum) in vals_tbl {
                validate_c_ident(vname, &format!("[enums.{name}].values"))?;
                let v = vnum.as_integer().ok_or_else(|| format!("{TYPES_PATH}: [enums.{name}].values.{vname} must be an integer"))?;
                values.push(WireEnumValue { name: vname.clone(), value: v });
            }
            validate_enum_values(name, size as usize, &values)?;
            values.sort_by(|a, b| a.value.cmp(&b.value).then_with(|| a.name.cmp(&b.name)));
            raw_enums.insert(name.clone(), WireEnum { name: name.clone(), size: size as usize, values });
        }
    } else if root.contains_key("enums") {
        return Err(format!("{TYPES_PATH}: [enums] must be a table"));
    }

    if let Some(table) = root.get("structs").and_then(toml::Value::as_table) {
        for (name, val) in table {
            validate_type_name(name, "struct")?;
            if !all_type_names.insert(name.clone()) {
                return Err(format!("{TYPES_PATH}: duplicate type name {name:?}"));
            }
            let tbl = val.as_table().ok_or_else(|| format!("{TYPES_PATH}: [structs.{name}] must be a table"))?;
            for k in tbl.keys() {
                if !matches!(k.as_str(), "size" | "fields") {
                    return Err(format!("{TYPES_PATH}: [structs.{name}]: unknown key {k:?}"));
                }
            }
            let explicit_size = match tbl.get("size") {
                None => None,
                Some(v) => {
                    let s = v.as_integer().ok_or_else(|| format!("{TYPES_PATH}: [structs.{name}].size must be an integer"))?;
                    if s < 0 || (s as usize) > MAX_TYPE_BYTES {
                        return Err(format!("{TYPES_PATH}: [structs.{name}].size must be in 0..={MAX_TYPE_BYTES:#x}"));
                    }
                    Some(s as usize)
                }
            };
            let mut fields = Vec::new();
            if let Some(arr) = tbl.get("fields") {
                let items = arr.as_array().ok_or_else(|| format!("{TYPES_PATH}: [structs.{name}].fields must be an array"))?;
                let mut seen_fields = BTreeSet::new();
                for (idx, item) in items.iter().enumerate() {
                    let ftbl = item.as_table().ok_or_else(|| format!("{TYPES_PATH}: [structs.{name}].fields[{idx}] must be an inline table"))?;
                    for k in ftbl.keys() {
                        if !matches!(k.as_str(), "offset" | "name" | "type" | "comment") {
                            return Err(format!("{TYPES_PATH}: [structs.{name}].fields[{idx}]: unknown key {k:?}"));
                        }
                    }
                    let offset_i = ftbl
                        .get("offset")
                        .and_then(toml::Value::as_integer)
                        .ok_or_else(|| format!("{TYPES_PATH}: [structs.{name}].fields[{idx}] needs integer offset"))?;
                    if offset_i < 0 || (offset_i as usize) > MAX_TYPE_BYTES {
                        return Err(format!("{TYPES_PATH}: [structs.{name}].fields[{idx}].offset must be in 0..={MAX_TYPE_BYTES:#x}"));
                    }
                    let fname = ftbl
                        .get("name")
                        .and_then(toml::Value::as_str)
                        .ok_or_else(|| format!("{TYPES_PATH}: [structs.{name}].fields[{idx}] needs string name"))?;
                    validate_c_ident(fname, &format!("[structs.{name}].fields[{idx}]"))?;
                    if !seen_fields.insert(fname.to_string()) {
                        return Err(format!("{TYPES_PATH}: [structs.{name}] has duplicate field name {fname:?}"));
                    }
                    let ftype_str = ftbl
                        .get("type")
                        .and_then(toml::Value::as_str)
                        .ok_or_else(|| format!("{TYPES_PATH}: [structs.{name}].fields[{idx}] needs string type"))?;
                    let ty = parse_type_expr(ftype_str)?;
                    let comment = match ftbl.get("comment") {
                        None => None,
                        Some(v) => {
                            Some(v.as_str().ok_or_else(|| format!("{TYPES_PATH}: [structs.{name}].fields[{idx}].comment must be a string"))?.to_string())
                        }
                    };
                    fields.push(WireField { offset: offset_i as usize, name: fname.to_string(), ty, comment });
                }
            }
            raw_structs.insert(name.clone(), RawStruct { explicit_size, fields });
        }
    } else if root.contains_key("structs") {
        return Err(format!("{TYPES_PATH}: [structs] must be a table"));
    }

    // Validate all named type references across typedefs and structs.
    for (name, target) in &raw_typedefs {
        validate_type_refs(target, &all_type_names, &format!("typedef {name}"))?;
    }
    for (name, st) in &raw_structs {
        for field in &st.fields {
            validate_type_refs(&field.ty, &all_type_names, &format!("struct {name}.{}", field.name))?;
        }
    }

    // Step 1: topologically sort typedefs across ALL typedef dependencies
    // (including through pointers and arrays) because Ghidra's TypedefDataType
    // requires its target DataType at construction time.
    let mut typedef_order = Vec::with_capacity(raw_typedefs.len());
    let mut visiting_td = BTreeSet::new();
    let mut visited_td = BTreeSet::new();
    for name in raw_typedefs.keys() {
        sort_typedef(name, &raw_typedefs, &mut visiting_td, &mut visited_td, &mut typedef_order)?;
    }

    // Step 2: compute exact sizes, detect value-embedding cycles, and
    // topologically order all structs (sharing `struct_order` across typedefs
    // and structs so typedef-referenced structs are never dropped).
    let mut size_cache: HashMap<String, usize> = HashMap::new();
    for (name, e) in &raw_enums {
        size_cache.insert(name.clone(), e.size);
    }
    let mut struct_order = Vec::with_capacity(raw_structs.len());
    let mut visited_structs = BTreeSet::new();
    let mut visiting = BTreeSet::new();
    for name in &typedef_order {
        resolve_named_size(name, &raw_typedefs, &raw_structs, &mut size_cache, &mut visiting, &mut struct_order, &mut visited_structs)?;
    }
    for name in raw_structs.keys() {
        resolve_named_size(name, &raw_typedefs, &raw_structs, &mut size_cache, &mut visiting, &mut struct_order, &mut visited_structs)?;
    }

    // Step 3: validate recursive type well-formedness (no unsized array
    // elements anywhere, including behind pointers) for typedefs and structs.
    for name in &typedef_order {
        validate_type_well_formed(&raw_typedefs[name], &size_cache, &format!("{TYPES_PATH}: typedef {name}"))?;
    }

    // Build topologically ordered structs and verify no field overlaps or overflows.
    let mut structs = Vec::with_capacity(raw_structs.len());
    for name in struct_order {
        let raw = &raw_structs[&name];
        let mut fields = raw.fields.clone();
        fields.sort_by_key(|f| f.offset);
        let mut spans: Vec<(usize, usize, &str)> = Vec::with_capacity(fields.len());
        let mut max_end = 0usize;
        for f in &fields {
            validate_type_well_formed(&f.ty, &size_cache, &format!("{TYPES_PATH}: struct {name}.{}", f.name))?;
            let fsize = type_size(&f.ty, &size_cache)?;
            if fsize == 0 {
                return Err(format!("{TYPES_PATH}: struct {name}.{} has unsized type (void or 0-byte struct)", f.name));
            }
            let end = f.offset.checked_add(fsize).ok_or_else(|| format!("{TYPES_PATH}: struct {name}.{} offset overflows", f.name))?;
            if end > MAX_TYPE_BYTES {
                return Err(format!("{TYPES_PATH}: struct {name}.{} end ({end:#x}) exceeds maximum {MAX_TYPE_BYTES:#x}", f.name));
            }
            if let Some(&(prev_start, prev_end, prev_name)) = spans.last() {
                if f.offset < prev_end {
                    return Err(format!(
                        "{TYPES_PATH}: struct {name} fields {prev_name:?} ({prev_start:#x}..{prev_end:#x}) and {:?} ({:#x}..{end:#x}) overlap",
                        f.name, f.offset
                    ));
                }
            }
            spans.push((f.offset, end, &f.name));
            max_end = max_end.max(end);
        }
        let final_size = match raw.explicit_size {
            Some(sz) => {
                if sz < max_end {
                    return Err(format!("{TYPES_PATH}: struct {name}.size ({sz:#x}) is smaller than field end ({max_end:#x})"));
                }
                sz
            }
            None => max_end,
        };
        structs.push(WireStruct { name, size: final_size, fields });
    }

    let typedefs: Vec<WireTypedef> = typedef_order.into_iter().map(|name| WireTypedef { target: raw_typedefs[&name].clone(), name }).collect();
    let enums: Vec<WireEnum> = raw_enums.into_values().collect();
    let typedef_map: HashMap<String, WireType> = typedefs.iter().map(|t| (t.name.clone(), t.target.clone())).collect();

    // Parse & validate globals and functions with unique names and unique RVAs.
    let mut seen_symbol_names: BTreeSet<String> = BTreeSet::new();
    let mut seen_rvas: BTreeSet<u64> = BTreeSet::new();
    let mut globals = Vec::new();
    if let Some(table) = root.get("globals").and_then(toml::Value::as_table) {
        for (rva_key, val) in table {
            let rva = parse_eu4_rva(rva_key, "[globals]")?;
            if !seen_rvas.insert(rva) {
                return Err(format!("{TYPES_PATH}: duplicate RVA {rva:#x} across [globals]/[functions]"));
            }
            let tbl = val.as_table().ok_or_else(|| format!("{TYPES_PATH}: [globals].{rva_key} must be a table"))?;
            for k in tbl.keys() {
                if !matches!(k.as_str(), "name" | "type") {
                    return Err(format!("{TYPES_PATH}: [globals].{rva_key}: unknown key {k:?}"));
                }
            }
            let name = tbl.get("name").and_then(toml::Value::as_str).ok_or_else(|| format!("{TYPES_PATH}: [globals].{rva_key} needs string name"))?;
            validate_c_ident(name, &format!("[globals].{rva_key}"))?;
            if !seen_symbol_names.insert(name.to_string()) {
                return Err(format!("{TYPES_PATH}: duplicate global/function symbol name {name:?}"));
            }
            let ty_str = tbl.get("type").and_then(toml::Value::as_str).ok_or_else(|| format!("{TYPES_PATH}: [globals].{rva_key} needs string type"))?;
            let ty = parse_type_expr(ty_str)?;
            validate_type_refs(&ty, &all_type_names, &format!("[globals].{rva_key}"))?;
            validate_type_well_formed(&ty, &size_cache, &format!("[globals].{rva_key}"))?;
            if type_size(&ty, &size_cache)? == 0 {
                return Err(format!("{TYPES_PATH}: [globals].{rva_key} ({name}) cannot have unsized type"));
            }
            globals.push(WireGlobal { rva, name: name.to_string(), ty });
        }
    } else if root.contains_key("globals") {
        return Err(format!("{TYPES_PATH}: [globals] must be a table"));
    }
    globals.sort_by_key(|g| g.rva);

    let mut functions = Vec::new();
    if let Some(table) = root.get("functions").and_then(toml::Value::as_table) {
        for (rva_key, val) in table {
            let rva = parse_eu4_rva(rva_key, "[functions]")?;
            if !seen_rvas.insert(rva) {
                return Err(format!("{TYPES_PATH}: duplicate RVA {rva:#x} across [globals]/[functions]"));
            }
            let tbl = val.as_table().ok_or_else(|| format!("{TYPES_PATH}: [functions].{rva_key} must be a table"))?;
            for k in tbl.keys() {
                if !matches!(k.as_str(), "name" | "sig") {
                    return Err(format!("{TYPES_PATH}: [functions].{rva_key}: unknown key {k:?}"));
                }
            }
            let name = tbl.get("name").and_then(toml::Value::as_str).ok_or_else(|| format!("{TYPES_PATH}: [functions].{rva_key} needs string name"))?;
            validate_c_ident(name, &format!("[functions].{rva_key}"))?;
            if !seen_symbol_names.insert(name.to_string()) {
                return Err(format!("{TYPES_PATH}: duplicate global/function symbol name {name:?}"));
            }
            let sig_str = tbl.get("sig").and_then(toml::Value::as_str).ok_or_else(|| format!("{TYPES_PATH}: [functions].{rva_key} needs string sig"))?;
            let parsed_sig = parse_signature(sig_str, &all_type_names, &size_cache, &typedef_map, &format!("[functions].{rva_key}"))?;
            if parsed_sig.name.is_some() {
                return Err(format!("{TYPES_PATH}: [functions].{rva_key}.sig should omit the function name (set it in `name = ...`)"));
            }
            functions.push(WireFunction { rva, name: name.to_string(), return_type: parsed_sig.return_type, params: parsed_sig.params });
        }
    } else if root.contains_key("functions") {
        return Err(format!("{TYPES_PATH}: [functions] must be a table"));
    }
    functions.sort_by_key(|f| f.rva);

    let mut overlay = WireOverlay { hash: String::new(), enums, structs, typedefs, globals, functions };
    let canonical = serde_json::to_string(&overlay).map_err(|e| format!("failed serializing types overlay: {e}"))?;
    let mut hasher = crate::saves::Sha256::new();
    hasher.update(canonical.as_bytes());
    overlay.hash = hasher.finish_hex();
    Ok(overlay)
}

struct RawStruct {
    explicit_size: Option<usize>,
    fields: Vec<WireField>,
}

struct ParsedSignature {
    name: Option<String>,
    return_type: WireType,
    params: Vec<WireParam>,
}

/// Parses a CLI `--sig` string such as `"bool(Unit* army, Province* prov)"` or
/// `"bool check_access(Unit* army, Province* prov)"`.
pub fn parse_cli_signature(raw: &str, overlay: Option<&WireOverlay>) -> Result<QueryOverride> {
    let (known, sizes, typedefs) = overlay_type_context(overlay);
    let parsed = parse_signature(raw, &known, &sizes, &typedefs, "--sig")?;
    Ok(QueryOverride { name: parsed.name, return_type: Some(parsed.return_type), full_params: Some(parsed.params), param_overrides: Vec::new() })
}

/// Parses one or more CLI `--type` specifications such as
/// `param_1=Unit*`, `param_2=Province*:prov`, `1=Country*`, or `return=bool`.
pub fn parse_cli_type_overrides(specs: &[String], overlay: Option<&WireOverlay>) -> Result<QueryOverride> {
    let (known, sizes, typedefs) = overlay_type_context(overlay);
    let mut out = QueryOverride::default();
    let mut seen_indices = BTreeSet::new();
    let mut seen_names = BTreeSet::new();
    for spec in specs {
        let (lhs, rhs) = spec.split_once('=').ok_or_else(|| format!("--type {spec:?} must be `<target>=<type>` (e.g. `param_1=Unit*` or `return=bool`)"))?;
        let lhs = lhs.trim();
        let rhs = rhs.trim();
        if rhs.is_empty() {
            return Err(format!("--type {spec:?} is missing a type after '='"));
        }
        if lhs.eq_ignore_ascii_case("return") || lhs.eq_ignore_ascii_case("ret") {
            if out.return_type.is_some() {
                return Err("--type specifies the return type more than once".into());
            }
            let ty = parse_type_expr(rhs)?;
            validate_type_refs(&ty, &known, "--type return")?;
            validate_return_type(&ty, &sizes, &typedefs, "--type return")?;
            out.return_type = Some(ty);
            continue;
        }
        let idx_str = lhs.strip_prefix("param_").unwrap_or(lhs);
        let index: usize = idx_str.parse().map_err(|_| format!("--type {spec:?}: expected `param_<n>`, `<n>`, or `return` before '='"))?;
        if !(1..=MAX_PARAM_INDEX).contains(&index) {
            return Err(format!("--type {spec:?}: parameter index must be in 1..={MAX_PARAM_INDEX}"));
        }
        if !seen_indices.insert(index) {
            return Err(format!("--type specifies parameter {index} more than once"));
        }
        let (type_str, param_name) = match rhs.split_once(':') {
            Some((t, n)) => {
                let n = n.trim();
                validate_c_ident(n, "--type parameter name")?;
                if !seen_names.insert(n.to_string()) {
                    return Err(format!("--type specifies duplicate parameter name {n:?}"));
                }
                (t.trim(), Some(n.to_string()))
            }
            None => (rhs, None),
        };
        let ty = parse_type_expr(type_str)?;
        validate_type_refs(&ty, &known, &format!("--type {lhs}"))?;
        validate_type_well_formed(&ty, &sizes, &format!("--type {lhs}"))?;
        if type_size(&ty, &sizes)? == 0 {
            return Err(format!("--type {lhs}: parameter cannot have unsized type {type_str:?}"));
        }
        out.param_overrides.push(ParamOverride { index, name: param_name, ty });
    }
    out.param_overrides.sort_by_key(|p| p.index);
    Ok(out)
}

fn overlay_type_context(overlay: Option<&WireOverlay>) -> (BTreeSet<String>, HashMap<String, usize>, HashMap<String, WireType>) {
    let mut known = BTreeSet::new();
    let mut sizes = HashMap::new();
    let mut typedefs = HashMap::new();
    let Some(ov) = overlay else {
        return (known, sizes, typedefs);
    };
    for e in &ov.enums {
        known.insert(e.name.clone());
        sizes.insert(e.name.clone(), e.size);
    }
    for s in &ov.structs {
        known.insert(s.name.clone());
        sizes.insert(s.name.clone(), s.size);
    }
    for t in &ov.typedefs {
        known.insert(t.name.clone());
        typedefs.insert(t.name.clone(), t.target.clone());
        if let Ok(sz) = type_size(&t.target, &sizes) {
            sizes.insert(t.name.clone(), sz);
        }
    }
    (known, sizes, typedefs)
}

fn parse_signature(
    raw: &str,
    known_types: &BTreeSet<String>,
    sizes: &HashMap<String, usize>,
    typedefs: &HashMap<String, WireType>,
    ctx: &str,
) -> Result<ParsedSignature> {
    let trimmed = raw.trim();
    let open = trimmed.find('(').ok_or_else(|| format!("{ctx}: invalid signature {raw:?} (missing '(')"))?;
    if !trimmed.ends_with(')') {
        return Err(format!("{ctx}: invalid signature {raw:?} (must end with ')')"));
    }
    let before = trimmed[..open].trim();
    let inside = trimmed[open + 1..trimmed.len() - 1].trim();
    if before.is_empty() {
        return Err(format!("{ctx}: invalid signature {raw:?} (missing return type)"));
    }

    let (ret_type, fn_name) = match split_type_and_optional_name(before) {
        Ok(pair) => pair,
        Err(e) => return Err(format!("{ctx}: {e}")),
    };
    validate_type_refs(&ret_type, known_types, &format!("{ctx} return type"))?;
    validate_return_type(&ret_type, sizes, typedefs, &format!("{ctx} return type"))?;

    let mut params = Vec::new();
    if !inside.is_empty() && inside != "void" {
        let mut seen_names = BTreeSet::new();
        for (i, part) in inside.split(',').enumerate() {
            let part = part.trim();
            if part.is_empty() {
                return Err(format!("{ctx}: empty parameter at position {} in {raw:?}", i + 1));
            }
            let (pty, pname) = split_type_and_optional_name(part).map_err(|e| format!("{ctx} param {}: {e}", i + 1))?;
            validate_type_refs(&pty, known_types, &format!("{ctx} param {}", i + 1))?;
            validate_type_well_formed(&pty, sizes, &format!("{ctx} param {}", i + 1))?;
            if type_size(&pty, sizes)? == 0 {
                return Err(format!("{ctx} param {}: cannot have unsized type", i + 1));
            }
            let final_name = pname.unwrap_or_else(|| format!("param_{}", i + 1));
            if !seen_names.insert(final_name.clone()) {
                return Err(format!("{ctx}: duplicate parameter name {final_name:?}"));
            }
            params.push(WireParam { name: final_name, ty: pty });
        }
    }

    Ok(ParsedSignature { name: fn_name, return_type: ret_type, params })
}

/// Splits `<type>` or `<type> <ident>` (where `<type>` may end in `*` or `[N]`).
fn split_type_and_optional_name(input: &str) -> Result<(WireType, Option<String>)> {
    let trimmed = input.trim();
    if let Ok(ty) = parse_type_expr(trimmed) {
        return Ok((ty, None));
    }
    let ident_len = trimmed.bytes().rev().take_while(|&b| b.is_ascii_alphanumeric() || b == b'_').count();
    if ident_len == 0 || ident_len == trimmed.len() {
        return Err(format!("invalid type/parameter {input:?}"));
    }
    let split_at = trimmed.len() - ident_len;
    let type_part = trimmed[..split_at].trim();
    let name_part = trimmed[split_at..].trim();
    validate_c_ident(name_part, "identifier")?;
    let ty = parse_type_expr(type_part)?;
    Ok((ty, Some(name_part.to_string())))
}

/// Parses a type expression: `[const] <base>[*...][[N]...]` (e.g. `Unit*`,
/// `const char*`, `void*[7]`, `u8[4][8]` where outer dimension is `4`).
pub fn parse_type_expr(raw: &str) -> Result<WireType> {
    let mut s = strip_trailing_const(raw.trim());
    if s.is_empty() {
        return Err("empty type expression".into());
    }

    // Collect contiguous trailing array dimensions `[N][M]...` from right to
    // left, then wrap inner-to-outer so `u8[4][8]` is `Array(Array(u8, 8), 4)`
    // matching C row-major order.
    let mut dims = Vec::new();
    while let Some(before_close) = s.strip_suffix(']') {
        let open = before_close.rfind('[').ok_or_else(|| format!("unmatched ']' in type {raw:?}"))?;
        let count_str = before_close[open + 1..].trim();
        let count: usize = parse_int_literal(count_str).ok_or_else(|| format!("invalid array length {count_str:?} in type {raw:?}"))?;
        if count == 0 || count > MAX_TYPE_BYTES {
            return Err(format!("array length must be in 1..={MAX_TYPE_BYTES:#x} in type {raw:?}"));
        }
        dims.push(count);
        s = strip_trailing_const(before_close[..open].trim());
    }
    if !dims.is_empty() {
        let mut ty = parse_type_expr(s)?;
        for count in dims {
            ty = WireType::Array { inner: Box::new(ty), count };
        }
        return Ok(ty);
    }

    // Parse trailing pointer `*`.
    if let Some(inner_str) = s.strip_suffix('*') {
        let inner = parse_type_expr(inner_str)?;
        return Ok(WireType::Pointer { inner: Box::new(inner) });
    }

    let base = strip_leading_const(s);
    if is_primitive(base) {
        return Ok(WireType::Primitive { name: base.to_string() });
    }
    validate_c_ident(base, "type name")?;
    Ok(WireType::Named { name: base.to_string() })
}

fn strip_leading_const(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("const") {
        if rest.starts_with(char::is_whitespace) {
            return rest.trim_start();
        }
    }
    s
}

fn strip_trailing_const(s: &str) -> &str {
    if let Some(head) = s.strip_suffix("const") {
        if head.ends_with(char::is_whitespace) {
            return head.trim_end();
        }
    }
    s
}

fn parse_int_literal(s: &str) -> Option<usize> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        usize::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<usize>().ok()
    }
}

fn primitive_size(name: &str) -> Option<usize> {
    match name {
        "void" => Some(0),
        "bool" | "char" | "i8" | "u8" => Some(1),
        "i16" | "u16" => Some(2),
        "i32" | "u32" | "f32" => Some(4),
        "i64" | "u64" | "f64" | "usize" | "isize" => Some(8),
        _ => None,
    }
}

fn is_primitive(name: &str) -> bool {
    primitive_size(name).is_some()
}

fn validate_type_name(name: &str, kind: &str) -> Result<()> {
    validate_c_ident(name, kind)?;
    if is_primitive(name) {
        return Err(format!("{TYPES_PATH}: {kind} name {name:?} conflicts with a built-in primitive type"));
    }
    Ok(())
}

fn validate_c_ident(name: &str, ctx: &str) -> Result<()> {
    const C_KEYWORDS: &[&str] = &[
        "_Bool", "auto", "bool", "break", "case", "char", "const", "continue", "default", "do", "double", "else", "enum", "extern", "float", "for", "goto",
        "if", "inline", "int", "long", "register", "restrict", "return", "short", "signed", "sizeof", "static", "struct", "switch", "typedef", "union",
        "unsigned", "void", "volatile", "while",
    ];
    let bytes = name.as_bytes();
    let valid_chars =
        !bytes.is_empty() && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') && bytes.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid_chars {
        return Err(format!("{ctx}: {name:?} is not a valid C identifier"));
    }
    if C_KEYWORDS.contains(&name) {
        return Err(format!("{ctx}: {name:?} is a reserved C keyword"));
    }
    Ok(())
}

fn validate_enum_values(name: &str, size: usize, values: &[WireEnumValue]) -> Result<()> {
    let bits = (size * 8) as u32;
    let (smin, smax): (i128, i128) = (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1);
    let umax: i128 = if bits == 64 { i128::from(i64::MAX) } else { (1i128 << bits) - 1 };
    let all_signed = values.iter().all(|v| (smin..=smax).contains(&i128::from(v.value)));
    let all_unsigned = values.iter().all(|v| (0..=umax).contains(&i128::from(v.value)));
    if !all_signed && !all_unsigned {
        return Err(format!(
            "{TYPES_PATH}: [enums.{name}] values do not fit consistently in a {size}-byte signed ({smin}..={smax}) or unsigned (0..={umax}) enum"
        ));
    }
    Ok(())
}

fn parse_eu4_rva(raw: &str, ctx: &str) -> Result<u64> {
    let hex = raw.strip_prefix("0x").ok_or_else(|| format!("{TYPES_PATH}: {ctx} key {raw:?} must be a lowercase 0x... hex RVA"))?;
    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return Err(format!("{TYPES_PATH}: {ctx} key {raw:?} must be a lowercase 0x... hex RVA"));
    }
    let rva = u64::from_str_radix(hex, 16).map_err(|_| format!("{TYPES_PATH}: {ctx} invalid RVA {raw:?}"))?;
    if format!("{rva:#x}") != raw {
        return Err(format!("{TYPES_PATH}: {ctx} key {raw:?} must be canonical lowercase hex without leading zeros (use {rva:#x})"));
    }
    if !(0x1000..MAX_EU4_IMAGE_SIZE).contains(&rva) {
        return Err(format!("{TYPES_PATH}: {ctx} RVA {raw:?} is outside eu4.exe image bounds (0x1000..{MAX_EU4_IMAGE_SIZE:#x})"));
    }
    Ok(rva)
}

fn validate_type_refs(ty: &WireType, known: &BTreeSet<String>, ctx: &str) -> Result<()> {
    match ty {
        WireType::Primitive { .. } => Ok(()),
        WireType::Named { name } => {
            if known.contains(name) {
                Ok(())
            } else {
                Err(format!("{ctx}: unknown type {name:?}"))
            }
        }
        WireType::Pointer { inner } | WireType::Array { inner, .. } => validate_type_refs(inner, known, ctx),
    }
}

/// Validates that no `Array` anywhere inside `ty` (even behind a `Pointer`) has
/// an unsized element or overflows `MAX_TYPE_BYTES`.
fn validate_type_well_formed(ty: &WireType, sizes: &HashMap<String, usize>, ctx: &str) -> Result<()> {
    match ty {
        WireType::Primitive { .. } | WireType::Named { .. } => Ok(()),
        WireType::Pointer { inner } => validate_type_well_formed(inner, sizes, ctx),
        WireType::Array { inner, count } => {
            validate_type_well_formed(inner, sizes, ctx)?;
            let elem = type_size(inner, sizes)?;
            if elem == 0 {
                return Err(format!("{ctx}: array element type cannot be unsized (void or 0-byte struct)"));
            }
            let total = elem.checked_mul(*count).ok_or_else(|| format!("{ctx}: array byte size overflows"))?;
            if total > MAX_TYPE_BYTES {
                return Err(format!("{ctx}: array byte size ({total:#x}) exceeds maximum {MAX_TYPE_BYTES:#x}"));
            }
            Ok(())
        }
    }
}

fn unwrap_typedefs<'a>(mut ty: &'a WireType, typedefs: &'a HashMap<String, WireType>) -> &'a WireType {
    let mut hops = 0;
    while let WireType::Named { name } = ty {
        let Some(next) = typedefs.get(name) else { break };
        ty = next;
        hops += 1;
        if hops > typedefs.len() {
            break;
        }
    }
    ty
}

fn validate_return_type(ty: &WireType, sizes: &HashMap<String, usize>, typedefs: &HashMap<String, WireType>, ctx: &str) -> Result<()> {
    validate_type_well_formed(ty, sizes, ctx)?;
    let resolved = unwrap_typedefs(ty, typedefs);
    if matches!(resolved, WireType::Array { .. }) {
        return Err(format!("{ctx}: functions cannot return an array by value"));
    }
    if matches!(resolved, WireType::Primitive { name } if name == "void") {
        return Ok(());
    }
    if type_size(ty, sizes)? == 0 {
        return Err(format!("{ctx}: return type cannot be an unsized 0-byte struct"));
    }
    Ok(())
}

fn type_size(ty: &WireType, sizes: &HashMap<String, usize>) -> Result<usize> {
    match ty {
        WireType::Primitive { name } => primitive_size(name).ok_or_else(|| format!("unknown primitive {name:?}")),
        WireType::Pointer { .. } => Ok(PTR_SIZE),
        WireType::Array { inner, count } => {
            let elem = type_size(inner, sizes)?;
            if elem == 0 {
                return Err("array element type cannot be unsized".into());
            }
            elem.checked_mul(*count).ok_or_else(|| "array byte size overflows".into())
        }
        WireType::Named { name } => sizes.get(name).copied().ok_or_else(|| format!("unresolved size for type {name:?}")),
    }
}

/// Topologically orders typedefs over all typedef dependencies (including
/// through pointers and arrays), rejecting any cycle among typedefs.
fn sort_typedef(
    name: &str,
    typedefs: &BTreeMap<String, WireType>,
    visiting: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
    order: &mut Vec<String>,
) -> Result<()> {
    if visited.contains(name) {
        return Ok(());
    }
    if !visiting.insert(name.to_string()) {
        return Err(format!("{TYPES_PATH}: cyclic typedef involving {name:?}"));
    }
    if let Some(target) = typedefs.get(name) {
        let mut referenced = Vec::new();
        collect_named_types(target, &mut referenced);
        for dep in referenced {
            if typedefs.contains_key(&dep) {
                sort_typedef(&dep, typedefs, visiting, visited, order)?;
            }
        }
    }
    visiting.remove(name);
    visited.insert(name.to_string());
    order.push(name.to_string());
    Ok(())
}

fn collect_named_types(ty: &WireType, out: &mut Vec<String>) {
    match ty {
        WireType::Primitive { .. } => {}
        WireType::Named { name } => out.push(name.clone()),
        WireType::Pointer { inner } | WireType::Array { inner, .. } => collect_named_types(inner, out),
    }
}

fn resolve_named_size(
    name: &str,
    typedefs: &BTreeMap<String, WireType>,
    structs: &BTreeMap<String, RawStruct>,
    size_cache: &mut HashMap<String, usize>,
    visiting: &mut BTreeSet<String>,
    struct_order: &mut Vec<String>,
    visited_structs: &mut BTreeSet<String>,
) -> Result<usize> {
    if let Some(&sz) = size_cache.get(name) {
        return Ok(sz);
    }
    if !visiting.insert(name.to_string()) {
        return Err(format!("{TYPES_PATH}: cyclic value dependency involving type {name:?} (use a pointer to break cycles)"));
    }

    let size = if let Some(target) = typedefs.get(name) {
        resolve_expr_size(target, typedefs, structs, size_cache, visiting, struct_order, visited_structs)?
    } else if let Some(raw) = structs.get(name) {
        let mut max_end = 0usize;
        for f in &raw.fields {
            let fsize = resolve_expr_size(&f.ty, typedefs, structs, size_cache, visiting, struct_order, visited_structs)?;
            let end = f.offset.checked_add(fsize).ok_or_else(|| format!("{TYPES_PATH}: struct {name}.{} offset overflows", f.name))?;
            max_end = max_end.max(end);
        }
        let sz = raw.explicit_size.unwrap_or(max_end);
        if visited_structs.insert(name.to_string()) {
            struct_order.push(name.to_string());
        }
        sz
    } else {
        visiting.remove(name);
        return Err(format!("{TYPES_PATH}: unknown type {name:?}"));
    };

    visiting.remove(name);
    size_cache.insert(name.to_string(), size);
    Ok(size)
}

fn resolve_expr_size(
    ty: &WireType,
    typedefs: &BTreeMap<String, WireType>,
    structs: &BTreeMap<String, RawStruct>,
    size_cache: &mut HashMap<String, usize>,
    visiting: &mut BTreeSet<String>,
    struct_order: &mut Vec<String>,
    visited_structs: &mut BTreeSet<String>,
) -> Result<usize> {
    match ty {
        WireType::Primitive { name } => primitive_size(name).ok_or_else(|| format!("unknown primitive {name:?}")),
        WireType::Pointer { .. } => Ok(PTR_SIZE),
        WireType::Array { inner, count } => {
            let elem = resolve_expr_size(inner, typedefs, structs, size_cache, visiting, struct_order, visited_structs)?;
            if elem == 0 {
                return Err("array element type cannot be unsized (void or 0-byte struct)".into());
            }
            elem.checked_mul(*count).ok_or_else(|| "array byte size overflows".into())
        }
        WireType::Named { name } => resolve_named_size(name, typedefs, structs, size_cache, visiting, struct_order, visited_structs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_types_toml_and_orders_typedef_and_struct_dependencies() {
        let toml = r#"
[typedefs]
AliasPtr = "AliasDate*"
AliasDate = "Date"
Date = "i32"
InnerAlias = "Inner"

[enums.Kind]
size = 4
values = { LAND = 0, STRAIT = 1 }

[structs.Outer]
fields = [
  { offset = 0x00, name = "inner", type = "InnerAlias" },
  { offset = 0x10, name = "self_ptr", type = "Outer*" },
  { offset = 0x18, name = "kind", type = "Kind" },
  { offset = 0x1c, name = "matrix", type = "u8[2][3]" },
]

[structs.Inner]
size = 0x08
fields = [
  { offset = 0x00, name = "date", type = "AliasDate" },
  { offset = 0x04, name = "bytes", type = "u8[4]" },
]

[globals]
"0x233fe78" = { name = "g_outer", type = "Outer*" }

[functions]
"0x1a2280" = { name = "check_outer", sig = "bool(Outer* outer, Kind kind, const char* label)" }
"#;
        let ov = parse_types_toml(toml).unwrap();
        let td_names: Vec<&str> = ov.typedefs.iter().map(|t| t.name.as_str()).collect();
        let pos = |n: &str| td_names.iter().position(|&x| x == n).unwrap();
        assert!(pos("Date") < pos("AliasDate"), "{td_names:?}");
        assert!(pos("AliasDate") < pos("AliasPtr"), "{td_names:?}");
        assert_eq!(ov.structs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Inner", "Outer"]);
        // Outer: 0x1c + (2 * 3 = 6) = 0x22.
        assert_eq!(ov.structs[1].size, 0x22);
        // u8[2][3] is outer count 2, inner Array(u8, 3).
        assert_eq!(
            ov.structs[1].fields[3].ty,
            WireType::Array { inner: Box::new(WireType::Array { inner: Box::new(WireType::Primitive { name: "u8".into() }), count: 3 }), count: 2 }
        );
        assert_eq!(ov.symbol_rvas().get("g_outer"), Some(&0x233fe78));
        assert_eq!(ov.symbol_rvas().get("check_outer"), Some(&0x1a2280));
        assert!(!ov.hash.is_empty());
    }

    #[test]
    fn rejects_invalid_layouts_cycles_ranges_duplicates_and_keywords() {
        let overlap = "[structs.Bad]\nfields = [\n  { offset = 0x00, name = \"a\", type = \"u64\" },\n  { offset = 0x04, name = \"b\", type = \"u32\" },\n]\n";
        assert!(parse_types_toml(overlap).unwrap_err().contains("overlap"));

        let value_cycle =
            "[structs.A]\nfields = [{ offset = 0x00, name = \"b\", type = \"B\" }]\n[structs.B]\nfields = [{ offset = 0x00, name = \"a\", type = \"A\" }]\n";
        assert!(parse_types_toml(value_cycle).unwrap_err().contains("cyclic"));

        let ptr_td_cycle = "[typedefs]\nA = \"B*\"\nB = \"A*\"\n";
        assert!(parse_types_toml(ptr_td_cycle).unwrap_err().contains("cyclic typedef"));

        let unknown = "[structs.A]\nfields = [{ offset = 0x00, name = \"x\", type = \"Missing*\" }]\n";
        assert!(parse_types_toml(unknown).unwrap_err().contains("unknown type"));

        let unsized_arr_ptr = "[typedefs]\nBad = \"void[4]*\"\n";
        assert!(parse_types_toml(unsized_arr_ptr).unwrap_err().contains("unsized"));

        let opaque_arr_ptr = "[structs.Empty]\nfields = []\n[typedefs]\nBad = \"Empty[4]*\"\n";
        assert!(parse_types_toml(opaque_arr_ptr).unwrap_err().contains("unsized"));

        let opaque_ret = "[structs.Empty]\nfields = []\n[functions]\n\"0x1000\" = { name = \"f\", sig = \"Empty()\" }\n";
        assert!(parse_types_toml(opaque_ret).unwrap_err().contains("unsized"));

        let array_ret = "[functions]\n\"0x1000\" = { name = \"f\", sig = \"u8[4]()\" }\n";
        assert!(parse_types_toml(array_ret).unwrap_err().contains("array"));

        let bad_enum_range = "[enums.Small]\nsize = 1\nvalues = { TOO_BIG = 500 }\n";
        assert!(parse_types_toml(bad_enum_range).unwrap_err().contains("fit consistently"));

        let mixed_enum_sign = "[enums.Mixed]\nsize = 4\nvalues = { NEG = -1, HIGH = 0x80000000 }\n";
        assert!(parse_types_toml(mixed_enum_sign).unwrap_err().contains("fit consistently"));

        let dup_rva = "[globals]\n\"0x1000\" = { name = \"g\", type = \"u32\" }\n[functions]\n\"0x1000\" = { name = \"f\", sig = \"void()\" }\n";
        assert!(parse_types_toml(dup_rva).unwrap_err().contains("duplicate RVA"));

        let leading_zero = "[globals]\n\"0x01000\" = { name = \"g\", type = \"u32\" }\n";
        assert!(parse_types_toml(leading_zero).unwrap_err().contains("leading zeros"));

        let bad_keyword = "[structs.int]\nfields = []\n";
        assert!(parse_types_toml(bad_keyword).unwrap_err().contains("reserved C keyword"));
    }

    #[test]
    fn parses_cli_type_and_sig_overrides() {
        let ov =
            parse_types_toml("[structs.Unit]\nsize = 0x10\nfields = []\n[structs.Province]\nsize = 0x10\nfields = []\n[structs.Empty]\nfields = []\n").unwrap();
        let types = parse_cli_type_overrides(&["param_2=Province*:prov".into(), "1=Unit*".into(), "return=bool".into()], Some(&ov)).unwrap();
        assert_eq!(types.return_type, Some(WireType::Primitive { name: "bool".into() }));
        assert_eq!(types.param_overrides.len(), 2);
        assert_eq!(types.param_overrides[0].index, 1);
        assert_eq!(types.param_overrides[0].name, None);
        assert_eq!(types.param_overrides[1].index, 2);
        assert_eq!(types.param_overrides[1].name.as_deref(), Some("prov"));

        let sig = parse_cli_signature("bool unit_check(Unit* u, const\tchar* const label, u8 flag)", Some(&ov)).unwrap();
        assert_eq!(sig.name.as_deref(), Some("unit_check"));
        assert_eq!(sig.full_params.as_ref().unwrap().len(), 3);

        assert!(parse_cli_type_overrides(&["param_0=u64".into()], Some(&ov)).is_err());
        assert!(parse_cli_type_overrides(&["param_1=void".into()], Some(&ov)).is_err());
        assert!(parse_cli_type_overrides(&["return=Empty".into()], Some(&ov)).is_err());
        assert!(parse_cli_type_overrides(&["return=u8[4]".into()], Some(&ov)).is_err());
        assert!(parse_cli_type_overrides(&["param_1=Unit*:dup".into(), "param_2=Province*:dup".into()], Some(&ov)).is_err());
        assert!(parse_cli_type_overrides(&["param_1=Unknown*".into()], Some(&ov)).is_err());
    }

    #[test]
    fn repo_types_toml_is_valid() {
        let loaded = load(&crate::repo()).expect("docs/game/types.toml must parse and validate cleanly");
        assert!(loaded.is_some(), "expected docs/game/types.toml to exist");
    }
}
