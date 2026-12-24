#![doc = include_str!("../README.md")]

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// Generates `OUT_DIR/migration_registry.rs` from migration files in `dir`.
///
/// Intended to be called from a crate's `build.rs`:
/// ```no_run
/// rustnx_data_build::generate("src/migrations").unwrap();
/// ```
pub fn generate(dir: impl AsRef<Path>) -> Result<PathBuf, String> {
    let out_dir = env::var("OUT_DIR").map_err(|_| "OUT_DIR is not set".to_string())?;
    let out_file = Path::new(&out_dir).join("migration_registry.rs");
    generate_to(dir, &out_file, true)?;
    Ok(out_file)
}

/// Generates a migration registry file at `out_file` from migration files in `dir`.
///
/// When `emit_cargo_directives` is `true`, prints `cargo:rerun-if-changed=...` lines.
pub fn generate_to(
    dir: impl AsRef<Path>,
    out_file: impl AsRef<Path>,
    emit_cargo_directives: bool,
) -> Result<(), String> {
    let dir = dir.as_ref();
    let out_file = out_file.as_ref();

    if emit_cargo_directives {
        println!("cargo:rerun-if-changed={}", dir.display());
    }

    let entries = collect_migrations(dir, emit_cargo_directives)?;
    let code = render_registry(&entries);

    if let Some(parent) = out_file.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    fs::write(out_file, code).map_err(|e| format!("failed to write {}: {e}", out_file.display()))
}

enum DiscoveredSource {
    Rust {
        path: PathBuf,
        mod_name: String,
    },
    Sql {
        up_path: PathBuf,
        down_path: Option<PathBuf>,
    },
}

struct DiscoveredMigration {
    id: String,
    version: String,
    name: String,
    checksum: String,
    source: DiscoveredSource,
}

fn collect_migrations(
    dir: &Path,
    emit_cargo_directives: bool,
) -> Result<Vec<DiscoveredMigration>, String> {
    if !dir.exists() {
        return Ok(Vec::new());
    }

    let read_dir = fs::read_dir(dir)
        .map_err(|e| format!("failed to read migrations directory {}: {e}", dir.display()))?;

    let mut rust_files: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut sql_pairs: BTreeMap<String, (Option<PathBuf>, Option<PathBuf>)> = BTreeMap::new();

    for entry in read_dir {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }

        let Some(file_name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned)
        else {
            continue;
        };

        if file_name == "mod.rs" {
            continue;
        }

        let abs = fs::canonicalize(&path).unwrap_or(path);
        if emit_cargo_directives {
            println!("cargo:rerun-if-changed={}", abs.display());
        }

        if let Some(stem) = file_name.strip_suffix(".rs") {
            rust_files.insert(stem.to_string(), abs);
        } else if let Some(id) = file_name.strip_suffix(".up.sql") {
            sql_pairs.entry(id.to_string()).or_default().0 = Some(abs);
        } else if let Some(id) = file_name.strip_suffix(".down.sql") {
            sql_pairs.entry(id.to_string()).or_default().1 = Some(abs);
        }
    }

    let mut seen_versions = HashSet::new();
    let mut seen_ids = HashSet::new();
    let mut all: BTreeMap<String, DiscoveredMigration> = BTreeMap::new();

    for (id, path) in rust_files {
        let (version, name) = split_version_and_name(&id);
        validate_unique(&id, &version, &mut seen_ids, &mut seen_versions)?;
        let content =
            fs::read(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let mod_name = sanitize_ident(&id);
        all.insert(
            id.clone(),
            DiscoveredMigration {
                id,
                version,
                name,
                checksum: fnv1a_hex(&content),
                source: DiscoveredSource::Rust { path, mod_name },
            },
        );
    }

    for (id, (up_path, down_path)) in sql_pairs {
        let Some(up_path) = up_path else {
            continue;
        };
        let (version, name) = split_version_and_name(&id);
        validate_unique(&id, &version, &mut seen_ids, &mut seen_versions)?;
        let mut content =
            fs::read(&up_path).map_err(|e| format!("failed to read {}: {e}", up_path.display()))?;
        if let Some(down) = &down_path {
            let down_bytes =
                fs::read(down).map_err(|e| format!("failed to read {}: {e}", down.display()))?;
            content.extend_from_slice(&down_bytes);
        }
        all.insert(
            id.clone(),
            DiscoveredMigration {
                id,
                version,
                name,
                checksum: fnv1a_hex(&content),
                source: DiscoveredSource::Sql { up_path, down_path },
            },
        );
    }

    Ok(all.into_values().collect())
}

fn validate_unique(
    id: &str,
    version: &str,
    seen_ids: &mut HashSet<String>,
    seen_versions: &mut HashSet<String>,
) -> Result<(), String> {
    if !seen_ids.insert(id.to_string()) {
        return Err(format!("duplicate migration id '{id}'"));
    }
    if !seen_versions.insert(version.to_string()) {
        return Err(format!(
            "duplicate migration version '{version}' (at '{id}')"
        ));
    }
    Ok(())
}

fn split_version_and_name(id: &str) -> (String, String) {
    match id.split_once('_') {
        Some((version, name)) if !version.is_empty() && !name.is_empty() => {
            (version.to_string(), name.to_string())
        }
        _ => (id.to_string(), id.to_string()),
    }
}

fn sanitize_ident(raw: &str) -> String {
    let mut out = String::from("m_");
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out
}

fn fnv1a_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn render_registry(entries: &[DiscoveredMigration]) -> String {
    let mut out = String::from("// @generated by rustnx-data-build\n\n");

    for entry in entries {
        if let DiscoveredSource::Rust { path, mod_name } = &entry.source {
            let escaped = path.display().to_string().escape_default().to_string();
            let _ = writeln!(out, "#[path = \"{escaped}\"]");
            let _ = writeln!(out, "pub mod {mod_name};");
        }
    }

    out.push_str("\npub const MIGRATION_METADATA: &[rustnx_data::MigrationMeta] = &[\n");
    for entry in entries {
        let _ = writeln!(
            out,
            "    rustnx_data::MigrationMeta {{ id: \"{}\", version: \"{}\", name: \"{}\", checksum: \"{}\" }},",
            entry.id.escape_default(),
            entry.version.escape_default(),
            entry.name.escape_default(),
            entry.checksum.escape_default(),
        );
    }
    out.push_str("];\n\n");

    out.push_str("pub fn migrations() -> Vec<Box<dyn rustnx_data::Migration>> {\n");
    out.push_str("    vec![\n");
    for entry in entries {
        match &entry.source {
            DiscoveredSource::Rust { mod_name, .. } => {
                let _ = writeln!(out, "        Box::new({mod_name}::Migration),");
            }
            DiscoveredSource::Sql { up_path, down_path } => {
                let up = up_path.display().to_string().escape_default().to_string();
                let down = match down_path {
                    Some(p) => {
                        let d = p.display().to_string().escape_default().to_string();
                        format!("Some(include_str!(\"{d}\"))")
                    }
                    None => "None".to_string(),
                };
                let _ = writeln!(
                    out,
                    "        Box::new(rustnx_data::SqlFileMigration::embedded(\"{}\", include_str!(\"{up}\"), {down})),",
                    entry.id.escape_default(),
                );
            }
        }
    }
    out.push_str("    ]\n");
    out.push_str("}\n");
    out
}
