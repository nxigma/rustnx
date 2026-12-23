//! `rustnx target`: report, clean, and shrink a workspace's Cargo `target/` directory.
//!
//! Cargo's `target/` layout is not a stable interface. Two layouts are recognised, per
//! profile directory (`debug/`, `release/`, `<triple>/debug/`, ...):
//!
//! - classic: `.fingerprint/<pkg>-<hash>/`, `deps/<crate>-<hash>.*`, `build/<pkg>-<hash>/`
//! - build-dir: `build/<pkg>/<hash>/{fingerprint,out,run}/`
//!
//! A unit is one compiled piece (a library, a binary, a build script, a build script run),
//! identified through its fingerprint. Anything `gc` cannot identify is kept, and an
//! unrecognised layout makes `gc` stop without deleting anything.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand};
use rustnx_core::manifest::{self, ProfileSetting};

#[derive(Debug, Args)]
pub struct TargetArgs {
    #[command(subcommand)]
    command: TargetCommand,
}

#[derive(Debug, Subcommand)]
enum TargetCommand {
    /// Show what takes space in target/, per profile, category, and package
    Size {
        /// Print the report as JSON
        #[arg(long)]
        json: bool,
        /// Number of packages to list
        #[arg(long, default_value_t = 10)]
        top: usize,
    },
    /// Remove artifacts no current build can use
    Gc {
        /// List what would be removed and the space it frees, without removing it
        #[arg(long)]
        dry_run: bool,
        /// Also remove artifacts not rebuilt within this time (for example 14d, 12h, 2w)
        #[arg(long, value_parser = parse_duration)]
        older_than: Option<Duration>,
        /// Print the result as JSON
        #[arg(long)]
        json: bool,
    },
    /// Write dev-profile settings that shrink target/ to the workspace Cargo.toml
    Tune {
        /// Write without asking for confirmation
        #[arg(long, short)]
        yes: bool,
    },
}

pub fn run(args: TargetArgs) -> Result<i32> {
    let cwd = std::env::current_dir().context("failed to read the current directory")?;
    let dirs = TargetDirs::locate(&cwd)?;
    match args.command {
        TargetCommand::Size { json, top } => size(&dirs, json, top),
        TargetCommand::Gc {
            dry_run,
            older_than,
            json,
        } => gc(&dirs, dry_run, older_than, json),
        TargetCommand::Tune { yes } => tune(&dirs, yes),
    }
}

// ---------------------------------------------------------------------------------------
// Locations

struct TargetDirs {
    workspace_root: PathBuf,
    target: PathBuf,
    /// Where intermediate artifacts live (`build.build-dir`); the target dir by default.
    build: PathBuf,
}

impl TargetDirs {
    fn locate(cwd: &Path) -> Result<Self> {
        let output = Command::new("cargo")
            .args(["metadata", "--format-version", "1", "--no-deps"])
            .current_dir(cwd)
            .output()
            .context("failed to run `cargo metadata`")?;
        if !output.status.success() {
            bail!(
                "no Cargo workspace found: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let path = |key: &str| metadata[key].as_str().map(PathBuf::from);
        let target = path("target_directory").context("cargo metadata has no target_directory")?;
        Ok(Self {
            workspace_root: path("workspace_root")
                .context("cargo metadata has no workspace_root")?,
            build: path("build_directory").unwrap_or_else(|| target.clone()),
            target,
        })
    }

    /// Profile directories: directories with a `.cargo-lock` and build output, one or two
    /// levels down (`package/` also has a `.cargo-lock`).
    fn profiles(&self) -> Vec<PathBuf> {
        let is_profile = |dir: &Path| {
            dir.join(".cargo-lock").exists()
                && ["build", "deps", ".fingerprint", "incremental"]
                    .iter()
                    .any(|name| dir.join(name).is_dir())
        };
        let mut profiles = Vec::new();
        for root in self.roots() {
            for entry in read_dir(&root) {
                if !entry.is_dir() {
                    continue;
                }
                if is_profile(&entry) {
                    profiles.push(entry);
                } else {
                    for nested in read_dir(&entry) {
                        if nested.is_dir() && is_profile(&nested) {
                            profiles.push(nested);
                        }
                    }
                }
            }
        }
        profiles.sort();
        profiles.dedup();
        profiles
    }

    fn roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.target.clone()];
        if self.build != self.target {
            roots.push(self.build.clone());
        }
        roots
    }
}

fn read_dir(path: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(path)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    entries.sort();
    entries
}

fn file_name(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
}

// ---------------------------------------------------------------------------------------
// Sizes

/// Disk usage counted once per file (hard links in `target/` share their data).
#[derive(Default)]
struct Usage {
    seen: HashSet<(u64, u64)>,
}

impl Usage {
    /// Allocated bytes of `path`, or 0 when this file was already counted.
    fn file(&mut self, path: &Path, metadata: &fs::Metadata) -> u64 {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() > 1 && !self.seen.insert((metadata.dev(), metadata.ino())) {
                return 0;
            }
            let _ = path;
            metadata.blocks() * 512
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            metadata.len()
        }
    }

    /// Walks `path`, calling `visit` with each file and its counted size.
    fn walk(&mut self, path: &Path, visit: &mut dyn FnMut(&Path, u64, &fs::Metadata)) {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return;
        };
        if metadata.is_dir() {
            for entry in read_dir(path) {
                self.walk(&entry, visit);
            }
        } else {
            let size = self.file(path, &metadata);
            visit(path, size, &metadata);
        }
    }

    fn total(&mut self, path: &Path) -> u64 {
        let mut total = 0;
        self.walk(path, &mut |_, size, _| total += size);
        total
    }
}

fn newest(path: &Path) -> Option<SystemTime> {
    let metadata = fs::symlink_metadata(path).ok()?;
    let own = metadata.modified().ok();
    if metadata.is_dir() {
        read_dir(path)
            .iter()
            .filter_map(|entry| newest(entry))
            .chain(own)
            .max()
    } else {
        own
    }
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn category(path: &Path, metadata: &fs::Metadata) -> &'static str {
    let components: Vec<&str> = path
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect();
    if components.contains(&"incremental") {
        return "incremental";
    }
    if components.contains(&"fingerprint") || components.contains(&".fingerprint") {
        return "metadata";
    }
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("rlib") => "rlib",
        Some("rmeta") => "rmeta",
        Some("so" | "dylib" | "dll") => "dylib/proc-macro",
        Some("dwo" | "dwp" | "pdb" | "dSYM") => "debuginfo",
        Some("d" | "json" | "timestamp" | "lock") => "metadata",
        Some("exe") => "executables",
        _ if is_executable(metadata) => "executables",
        _ => "other",
    }
}

fn is_executable(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

fn size(dirs: &TargetDirs, json: bool, top: usize) -> Result<i32> {
    let mut usage = Usage::default();
    let profiles = dirs.profiles();
    let mut report_profiles = Vec::new();
    let mut packages: BTreeMap<String, u64> = BTreeMap::new();

    for profile in &profiles {
        // Units first, so package attribution owns the bytes before the hard-linked
        // copies at the profile root are seen.
        let scan = scan_profile(profile);
        for unit in &scan.units {
            let mut bytes = 0;
            for path in &unit.paths {
                bytes += usage.total(path);
            }
            *packages.entry(unit.package.clone()).or_default() += bytes;
        }
        let mut categories: BTreeMap<&'static str, u64> = BTreeMap::new();
        let mut walker = Usage::default();
        walker.walk(profile, &mut |path, size, metadata| {
            *categories.entry(category(path, metadata)).or_default() += size;
        });
        let total = categories.values().sum::<u64>();
        report_profiles.push((relative(profile, dirs), total, categories));
    }
    let mut other = Vec::new();
    for root in dirs.roots() {
        for entry in read_dir(&root) {
            if !profiles
                .iter()
                .any(|profile| profile == &entry || profile.starts_with(&entry))
            {
                other.push((relative(&entry, dirs), usage.total(&entry)));
            }
        }
    }
    let mut counter = Usage::default();
    let total: u64 = dirs.roots().iter().map(|root| counter.total(root)).sum();
    let mut largest: Vec<(String, u64)> = packages.into_iter().collect();
    largest.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    largest.truncate(top);
    let filesystem = filesystem_note(&dirs.target);

    if json {
        let value = serde_json::json!({
            "target_directory": dirs.target,
            "build_directory": dirs.build,
            "total_bytes": total,
            "filesystem": filesystem.as_ref().map(|(fstype, compressed, _)| serde_json::json!({
                "type": fstype,
                "compressed": compressed,
            })),
            "profiles": report_profiles.iter().map(|(name, bytes, categories)| serde_json::json!({
                "name": name,
                "bytes": bytes,
                "categories": categories,
            })).collect::<Vec<_>>(),
            "other": other.iter().map(|(name, bytes)| serde_json::json!({"name": name, "bytes": bytes})).collect::<Vec<_>>(),
            "largest_packages": largest.iter().map(|(name, bytes)| serde_json::json!({"name": name, "bytes": bytes})).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(0);
    }

    println!("{}  {}", dirs.target.display(), human(total));
    if dirs.build != dirs.target {
        println!("build-dir: {}", dirs.build.display());
    }
    if let Some((_, _, note)) = &filesystem {
        println!("{note}");
    }
    for (name, bytes, categories) in &report_profiles {
        println!("\n{name}  {}", human(*bytes));
        let mut sorted: Vec<_> = categories.iter().collect();
        sorted.sort_by(|a, b| b.1.cmp(a.1));
        for (category, bytes) in sorted.into_iter().filter(|(_, bytes)| **bytes > 0) {
            println!(
                "  {category:<18} {:>9}  {:>3}%",
                human(*bytes),
                percent(*bytes, total)
            );
        }
    }
    let other: Vec<_> = other.into_iter().filter(|(_, bytes)| *bytes > 0).collect();
    if !other.is_empty() {
        println!();
        for (name, bytes) in other {
            println!("{name}  {}", human(bytes));
        }
    }
    if !largest.is_empty() {
        println!("\nLargest packages (all profiles):");
        for (name, bytes) in &largest {
            println!("  {name:<30} {:>9}", human(*bytes));
        }
    }
    println!(
        "\n`rustnx target gc --dry-run` shows what can go; `rustnx target tune` shrinks future builds."
    );
    Ok(0)
}

fn percent(part: u64, total: u64) -> u64 {
    (part * 100).checked_div(total).unwrap_or(0)
}

fn relative(path: &Path, dirs: &TargetDirs) -> String {
    for root in dirs.roots() {
        if let Ok(relative) = path.strip_prefix(&root) {
            return relative.display().to_string();
        }
    }
    path.display().to_string()
}

/// `(fstype, compressed, note)` for the filesystem holding `path` (Linux only).
fn filesystem_note(path: &Path) -> Option<(String, bool, String)> {
    let path = path.canonicalize().ok()?;
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").ok()?;
    let mut best: Option<(usize, String, String)> = None;
    for line in mountinfo.lines() {
        // id parent major:minor root mountpoint options [optional...] - fstype source superoptions
        let fields: Vec<&str> = line.split(' ').collect();
        let Some(separator) = fields.iter().position(|field| *field == "-") else {
            continue;
        };
        let (Some(mountpoint), Some(fstype), Some(options)) = (
            fields.get(4),
            fields.get(separator + 1),
            fields.get(separator + 3),
        ) else {
            continue;
        };
        let mountpoint = mountpoint.replace("\\040", " ");
        if path.starts_with(&mountpoint)
            && best
                .as_ref()
                .is_none_or(|(length, _, _)| mountpoint.len() > *length)
        {
            best = Some((mountpoint.len(), fstype.to_string(), options.to_string()));
        }
    }
    let (_, fstype, options) = best?;
    let compression = options
        .split(',')
        .find(|option| option.starts_with("compress"))
        .map(str::to_string);
    let note = match (fstype.as_str(), &compression) {
        ("btrfs", Some(option)) => format!(
            "filesystem: btrfs ({option}); sizes are before compression, so the real use is lower (`compsize` shows it)"
        ),
        ("btrfs", None) => "filesystem: btrfs without compression; mounting with compress=zstd:1 typically saves 40-60% on target/".to_string(),
        (other, _) => format!("filesystem: {other}"),
    };
    Some((fstype, compression.is_some(), note))
}

// ---------------------------------------------------------------------------------------
// Units

#[derive(Debug)]
struct Unit {
    package: String,
    /// Everything that belongs to the unit and only to it.
    paths: Vec<PathBuf>,
    /// Hash of the `rustc` that built it, from its fingerprint.
    rustc: Option<u64>,
    /// Package version, from the dep-info of a registry/git source.
    version: Option<String>,
    /// The unit's own fingerprint values.
    fingerprints: Vec<u64>,
    /// Fingerprint values of the build script this unit runs (build script run units).
    build_script: Vec<u64>,
}

struct ProfileScan {
    units: Vec<Unit>,
    /// Set when the profile has build output in a layout this module does not know.
    unknown: Option<String>,
}

fn scan_profile(profile: &Path) -> ProfileScan {
    let mut units = Vec::new();
    let mut unknown = None;

    // build-dir layout: build/<pkg>/<hash>/fingerprint
    let build = profile.join("build");
    let mut classic_build_dirs = Vec::new();
    for package_dir in read_dir(&build) {
        if !package_dir.is_dir() {
            continue;
        }
        let hashed: Vec<PathBuf> = read_dir(&package_dir)
            .into_iter()
            .filter(|dir| dir.join("fingerprint").is_dir())
            .collect();
        if hashed.is_empty() {
            classic_build_dirs.push(package_dir);
            continue;
        }
        let package = file_name(&package_dir).to_string();
        for unit_dir in hashed {
            let mut unit = Unit {
                package: package.clone(),
                paths: vec![unit_dir.clone()],
                rustc: None,
                version: None,
                fingerprints: Vec::new(),
                build_script: Vec::new(),
            };
            read_fingerprint_dir(&unit_dir.join("fingerprint"), &mut unit);
            unit.version = dep_info_version(&unit_dir.join("out"), &package);
            units.push(unit);
        }
    }

    // classic layout: .fingerprint/<pkg>-<hash>
    let fingerprint_root = profile.join(".fingerprint");
    if fingerprint_root.is_dir() {
        let deps = read_dir(&profile.join("deps"));
        let mut claimed_build_dirs = HashSet::new();
        for dir in read_dir(&fingerprint_root) {
            let name = file_name(&dir).to_string();
            let Some((package, hash)) = name.rsplit_once('-') else {
                continue;
            };
            if hash.len() != 16 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                continue;
            }
            let mut unit = Unit {
                package: package.to_string(),
                paths: vec![dir.clone()],
                rustc: None,
                version: None,
                fingerprints: Vec::new(),
                build_script: Vec::new(),
            };
            read_fingerprint_dir(&dir, &mut unit);
            let marker = format!("-{hash}");
            for file in &deps {
                let file_name = file_name(file);
                if let Some(position) = file_name.find(&marker) {
                    let rest = &file_name[position + marker.len()..];
                    if rest.is_empty() || rest.starts_with('.') {
                        unit.paths.push(file.clone());
                    }
                }
            }
            let build_dir = profile.join("build").join(&name);
            if build_dir.is_dir() {
                claimed_build_dirs.insert(build_dir.clone());
                unit.version = dep_info_version(&build_dir, package);
                unit.paths.push(build_dir);
            }
            if unit.version.is_none() {
                unit.version = unit
                    .paths
                    .iter()
                    .filter(|path| path.extension().is_some_and(|ext| ext == "d"))
                    .find_map(|path| version_in_dep_file(path, package));
            }
            units.push(unit);
        }
        classic_build_dirs.retain(|dir| !claimed_build_dirs.contains(dir));
    } else if profile.join("deps").is_dir() && !read_dir(&profile.join("deps")).is_empty() {
        unknown = Some(format!(
            "{} has deps/ but no .fingerprint/",
            profile.display()
        ));
    }

    // Directories under build/ that belong to neither layout.
    if unknown.is_none()
        && let Some(dir) = classic_build_dirs.iter().find(|dir| {
            // In the classic layout every build/<pkg>-<hash> has a .fingerprint twin.
            !fingerprint_root.join(file_name(dir)).is_dir()
        })
    {
        unknown = Some(format!("unrecognised directory {}", dir.display()));
    }
    ProfileScan { units, unknown }
}

fn read_fingerprint_dir(dir: &Path, unit: &mut Unit) {
    for file in read_dir(dir) {
        let name = file_name(&file);
        if name.ends_with(".json") {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            if let Some(rustc) = value["rustc"].as_u64() {
                unit.rustc = Some(rustc);
            }
            if name.starts_with("run-build-script") {
                for dep in value["deps"].as_array().into_iter().flatten() {
                    if dep[1].as_str() == Some("build_script_build")
                        && let Some(fingerprint) = dep[3].as_u64()
                    {
                        unit.build_script.push(fingerprint);
                    }
                }
            }
        } else if !name.starts_with("dep-")
            && !name.starts_with("output-")
            && !name.contains('.')
            && let Ok(text) = fs::read_to_string(&file)
            && let Ok(value) = u64::from_str_radix(text.trim(), 16)
        {
            unit.fingerprints.push(value);
        }
    }
}

/// The version in a `.d` file under `dir` that names `/<package>-<version>/`.
fn dep_info_version(dir: &Path, package: &str) -> Option<String> {
    read_dir(dir)
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "d"))
        .find_map(|path| version_in_dep_file(&path, package))
}

fn version_in_dep_file(path: &Path, package: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let needle = format!("/{package}-");
    let mut rest = text.as_str();
    while let Some(position) = rest.find(&needle) {
        let after = &rest[position + needle.len()..];
        let end = after.find(['/', '\\'])?;
        let candidate = &after[..end];
        if candidate.starts_with(|c: char| c.is_ascii_digit())
            && candidate.contains('.')
            && candidate
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        {
            return Some(candidate.to_string());
        }
        rest = &after[end..];
    }
    None
}

// ---------------------------------------------------------------------------------------
// gc

struct Removal {
    path: PathBuf,
    package: Option<String>,
    reason: String,
    bytes: u64,
}

fn gc(dirs: &TargetDirs, dry_run: bool, older_than: Option<Duration>, json: bool) -> Result<i32> {
    let profiles = dirs.profiles();
    if profiles.is_empty() {
        println!(
            "Nothing to collect: no build output in {}.",
            dirs.target.display()
        );
        return Ok(0);
    }
    // Held until the end: Cargo waits for us instead of racing the deletion.
    let _locks = lock_profiles(&profiles)?;

    let scans: Vec<(PathBuf, ProfileScan)> = profiles
        .iter()
        .map(|profile| (profile.clone(), scan_profile(profile)))
        .collect();
    if let Some(reason) = scans.iter().find_map(|(_, scan)| scan.unknown.clone()) {
        bail!(
            "unrecognised target/ layout ({reason}); `rustnx target gc` deletes nothing it cannot identify. \
             Use `cargo clean` instead, or report the Cargo version (`cargo --version`)."
        );
    }

    let mut notes = Vec::new();
    let lock = lock_packages(&dirs.workspace_root);
    let shared = !dirs.target.starts_with(&dirs.workspace_root)
        || !dirs.build.starts_with(&dirs.workspace_root);
    let lock = match lock {
        Some(_) if shared => {
            notes.push(
                "target/ is outside the workspace and may be shared with other projects; \
                 packages missing from this Cargo.lock are kept"
                    .to_string(),
            );
            None
        }
        Some(lock) => Some(lock),
        None => {
            notes.push("no Cargo.lock; packages and versions are not checked".to_string());
            None
        }
    };
    let rustc = match current_rustc(&dirs.workspace_root) {
        Ok(rustc) => Some(rustc),
        Err(error) => {
            notes.push(format!(
                "could not identify the active rustc ({error}); artifacts of other compilers are kept"
            ));
            None
        }
    };
    let cutoff = older_than.and_then(|age| SystemTime::now().checked_sub(age));

    let mut usage = Usage::default();
    let mut removals = Vec::new();
    for (profile, scan) in &scans {
        // Build script runs inherit the version of the build script they run.
        let versions: HashMap<u64, String> = scan
            .units
            .iter()
            .filter_map(|unit| unit.version.as_ref().map(|version| (unit, version)))
            .flat_map(|(unit, version)| {
                unit.fingerprints
                    .iter()
                    .map(move |fingerprint| (*fingerprint, version.clone()))
            })
            .collect();
        for unit in &scan.units {
            let version = unit.version.clone().or_else(|| {
                unit.build_script
                    .iter()
                    .find_map(|fingerprint| versions.get(fingerprint).cloned())
            });
            let reason = if let Some(lock) = &lock {
                match lock.get(&unit.package) {
                    None => Some("package not in Cargo.lock".to_string()),
                    Some(locked) => version
                        .filter(|version| !locked.contains(version))
                        .map(|version| format!("version {version} not in Cargo.lock")),
                }
            } else {
                None
            };
            let reason = reason.or_else(|| match (rustc, unit.rustc) {
                (Some(current), Some(built)) if current != built => {
                    Some("built by another rustc".to_string())
                }
                _ => None,
            });
            let reason = reason.or_else(|| {
                let cutoff = cutoff?;
                let newest = unit.paths.iter().filter_map(|path| newest(path)).max()?;
                (newest < cutoff).then(|| "not rebuilt recently".to_string())
            });
            if let Some(reason) = reason {
                for path in &unit.paths {
                    removals.push(Removal {
                        path: path.clone(),
                        package: Some(unit.package.clone()),
                        reason: reason.clone(),
                        bytes: usage.total(path),
                    });
                }
            }
        }
        incremental_removals(
            &profile.join("incremental"),
            cutoff,
            &mut usage,
            &mut removals,
        );
    }

    let freed: u64 = removals.iter().map(|removal| removal.bytes).sum();
    if !dry_run {
        for removal in &removals {
            let result = if removal.path.is_dir() {
                fs::remove_dir_all(&removal.path)
            } else {
                fs::remove_file(&removal.path)
            };
            if let Err(error) = result
                && error.kind() != std::io::ErrorKind::NotFound
            {
                return Err(error)
                    .with_context(|| format!("failed to remove {}", removal.path.display()));
            }
        }
    }

    if json {
        let value = serde_json::json!({
            "dry_run": dry_run,
            "freed_bytes": freed,
            "notes": notes,
            "removed": removals.iter().map(|removal| serde_json::json!({
                "path": removal.path,
                "package": removal.package,
                "reason": removal.reason,
                "bytes": removal.bytes,
            })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(0);
    }

    for note in &notes {
        eprintln!("note: {note}");
    }
    // One line per package and reason.
    let mut grouped: BTreeMap<(String, String), (usize, u64)> = BTreeMap::new();
    for removal in &removals {
        let entry = grouped
            .entry((
                removal
                    .package
                    .clone()
                    .unwrap_or_else(|| "incremental".to_string()),
                removal.reason.clone(),
            ))
            .or_default();
        entry.0 += 1;
        entry.1 += removal.bytes;
    }
    for ((package, reason), (count, bytes)) in &grouped {
        println!(
            "  {package:<30} {:>9}  {reason} ({count} item(s))",
            human(*bytes)
        );
    }
    if removals.is_empty() {
        println!("Nothing to collect.");
    } else if dry_run {
        println!("Would free {} (dry run; nothing removed).", human(freed));
    } else {
        println!("Freed {}.", human(freed));
    }
    Ok(0)
}

/// Package name to versions in `Cargo.lock`.
fn lock_packages(root: &Path) -> Option<HashMap<String, HashSet<String>>> {
    let text = fs::read_to_string(root.join("Cargo.lock")).ok()?;
    let document: toml_edit::DocumentMut = text.parse().ok()?;
    let mut packages: HashMap<String, HashSet<String>> = HashMap::new();
    for package in document.get("package")?.as_array_of_tables()?.iter() {
        let (Some(name), Some(version)) = (
            package.get("name").and_then(|item| item.as_str()),
            package.get("version").and_then(|item| item.as_str()),
        ) else {
            continue;
        };
        packages
            .entry(name.to_string())
            .or_default()
            .insert(version.to_string());
    }
    Some(packages)
}

/// The `rustc` hash Cargo records in fingerprints for the toolchain active in `root`,
/// read from a one-file probe crate built in a temporary directory.
fn current_rustc(root: &Path) -> Result<u64> {
    let probe = std::env::temp_dir().join(format!(
        "rustnx-rustc-probe-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|time| time.as_nanos())
            .unwrap_or_default()
    ));
    fs::create_dir_all(probe.join("src"))?;
    let result = (|| {
        fs::write(
            probe.join("Cargo.toml"),
            "[package]\nname = \"rustnx-rustc-probe\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n",
        )?;
        fs::write(probe.join("src/lib.rs"), "")?;
        let target = probe.join("target");
        // Run from the workspace so its rust-toolchain file and Cargo config apply.
        let output = Command::new("cargo")
            .args(["build", "--quiet", "--offline", "--manifest-path"])
            .arg(probe.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(&target)
            .env("CARGO_BUILD_BUILD_DIR", &target)
            .env_remove("CARGO_TARGET_DIR")
            .current_dir(root)
            .output()?;
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        let mut found = None;
        Usage::default().walk(&target, &mut |path, _, _| {
            if found.is_none()
                && path.extension().is_some_and(|ext| ext == "json")
                && let Ok(text) = fs::read_to_string(path)
                && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
            {
                found = value["rustc"].as_u64();
            }
        });
        found.ok_or_else(|| anyhow!("no fingerprint in the probe build"))
    })();
    let _ = fs::remove_dir_all(&probe);
    result
}

/// All but the newest session of each crate's incremental cache, and with a cutoff, whole
/// caches not used since then.
fn incremental_removals(
    dir: &Path,
    cutoff: Option<SystemTime>,
    usage: &mut Usage,
    removals: &mut Vec<Removal>,
) {
    for crate_dir in read_dir(dir) {
        if !crate_dir.is_dir() {
            continue;
        }
        let crate_name = file_name(&crate_dir)
            .rsplit_once('-')
            .map_or(file_name(&crate_dir), |(name, _)| name)
            .to_string();
        if let Some(cutoff) = cutoff
            && newest(&crate_dir).is_some_and(|time| time < cutoff)
        {
            removals.push(Removal {
                bytes: usage.total(&crate_dir),
                path: crate_dir,
                package: Some(crate_name),
                reason: "incremental cache not used recently".to_string(),
            });
            continue;
        }
        let entries = read_dir(&crate_dir);
        let sessions: Vec<&PathBuf> = entries
            .iter()
            .filter(|path| path.is_dir() && file_name(path).starts_with("s-"))
            .collect();
        let Some(keep) = sessions
            .iter()
            .max_by_key(|path| newest(path).unwrap_or(SystemTime::UNIX_EPOCH))
            .copied()
        else {
            continue;
        };
        for entry in &entries {
            let name = file_name(entry);
            let stale = if entry == keep {
                false
            } else if let Some(stem) = name.strip_suffix(".lock") {
                // `s-<time>-<id>.lock` guards the session directory `s-<time>-<id>-<svh>`.
                !file_name(keep).starts_with(&format!("{stem}-"))
            } else {
                entry.is_dir() && name.starts_with("s-")
            };
            if stale {
                removals.push(Removal {
                    bytes: usage.total(entry),
                    path: entry.clone(),
                    package: Some(crate_name.clone()),
                    reason: "old incremental session".to_string(),
                });
            }
        }
    }
}

#[cfg(unix)]
fn lock_profiles(profiles: &[PathBuf]) -> Result<Vec<fs::File>> {
    use rustix::fs::{FlockOperation, flock};
    let mut held = Vec::new();
    for profile in profiles {
        for name in [".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"] {
            let path = profile.join(name);
            let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(&path) else {
                continue;
            };
            if flock(&file, FlockOperation::NonBlockingLockExclusive).is_err() {
                bail!(
                    "Cargo is using {} (a build, test, or rust-analyzer check is running); \
                     run `rustnx target gc` when it has finished",
                    profile.display()
                );
            }
            held.push(file);
        }
    }
    Ok(held)
}

#[cfg(not(unix))]
fn lock_profiles(_profiles: &[PathBuf]) -> Result<Vec<fs::File>> {
    bail!(
        "`rustnx target gc` cannot check Cargo's build lock on this platform yet; use `cargo clean`"
    )
}

pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| format!("{text:?}: add a unit (s, m, h, d, or w), for example 14d"))?;
    let (number, unit) = text.split_at(split);
    let number: u64 = number
        .parse()
        .map_err(|_| format!("{text:?}: expected a number followed by s, m, h, d, or w"))?;
    let seconds = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => {
            return Err(format!(
                "{text:?}: unknown unit {unit:?} (use s, m, h, d, or w)"
            ));
        }
    };
    Ok(Duration::from_secs(number * seconds))
}

// ---------------------------------------------------------------------------------------
// tune

fn tune(dirs: &TargetDirs, yes: bool) -> Result<i32> {
    let manifest_path = dirs.workspace_root.join("Cargo.toml");
    let mut document = manifest::read_manifest(&manifest_path)?;
    let changes = manifest::apply_lean_dev_profile(&mut document);
    println!("{}:", manifest_path.display());
    for change in &changes {
        match &change.setting {
            ProfileSetting::Added => println!("  + {} = {}", change.key, change.value),
            ProfileSetting::AlreadySet => {
                println!("    {} = {} (already set)", change.key, change.value)
            }
            ProfileSetting::Kept { existing } => println!(
                "    {} = {existing} (kept; RustNX suggests {})",
                change.key, change.value
            ),
            _ => {}
        }
    }
    if !changes
        .iter()
        .any(|change| change.setting == ProfileSetting::Added)
    {
        println!("Nothing to change.");
        return Ok(0);
    }
    println!(
        "\nWorkspace crates keep file:line backtraces; dependencies are built without debuginfo,\n\
         which typically cuts target/ by about 40% and speeds up linking."
    );
    if !yes {
        if !std::io::stdin().is_terminal() {
            eprintln!("Not writing: pass --yes to confirm when not running interactively.");
            return Ok(1);
        }
        print!("Write these settings? [y/N] ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            println!("Not written.");
            return Ok(0);
        }
    }
    manifest::write_manifest(&manifest_path, &document)?;
    println!(
        "Written. The next build rebuilds dependencies once; after it, \
         `rustnx target gc --older-than 1h` removes the artifacts it replaced."
    );
    Ok(0)
}
