//! Packages affected by a change: the packages whose files changed since a git base, plus
//! everything that depends on them.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;

use cargo_metadata::PackageId;
use serde::Serialize;

use crate::workspace::Workspace;

/// Base ref used when neither `--base` nor `[affected] base` in `rustnx.toml` is set and
/// `origin/HEAD` does not name the default branch of the remote.
pub const DEFAULT_BASE: &str = "origin/main";

/// Tried after [`DEFAULT_BASE`], for repositories without a `main` branch.
const FALLBACK_BASE: &str = "origin/develop";

/// Files, relative to the workspace root, whose change affects every package.
const GLOBAL_FILES: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "rustnx.toml",
    "rust-toolchain.toml",
    "rust-toolchain",
    ".cargo/config.toml",
    ".cargo/config",
];

/// Errors from [`Workspace::affected`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AffectedError {
    /// `git` could not be run or reported an error.
    #[error("git {command} failed: {message}")]
    Git { command: String, message: String },

    /// The base ref does not name a commit.
    #[error(
        "base {0:?} is not a commit in this repository; pass --base <ref> or set `[affected] base` in rustnx.toml"
    )]
    UnknownBase(String),

    /// `rustnx.toml` could not be read or has an invalid `[affected]` table.
    #[error("invalid rustnx.toml: {0}")]
    Config(String),
}

/// Options for [`Workspace::affected`].
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct AffectedOptions {
    /// Git ref to compare with; defaults to `[affected] base` in `rustnx.toml`, then the
    /// default branch of the remote (`origin/HEAD`), [`DEFAULT_BASE`], and `origin/develop`.
    pub base: Option<String>,
}

impl AffectedOptions {
    /// Options comparing with `base`.
    pub fn with_base(base: impl Into<String>) -> Self {
        Self {
            base: Some(base.into()),
        }
    }
}

/// Why a package is affected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AffectedReason {
    /// Files inside the package changed (paths relative to the workspace root).
    Changed { files: Vec<PathBuf> },
    /// A workspace-wide file changed, such as `Cargo.lock`.
    GlobalFile { file: PathBuf },
    /// The package depends, directly or transitively, on the named affected package.
    DependsOn { package: String },
}

/// An affected package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct AffectedPackage {
    pub name: String,
    pub reason: AffectedReason,
}

/// The result of [`Workspace::affected`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Affected {
    /// The base ref that was compared with.
    pub base: String,
    /// Changed files, relative to the workspace root (files outside it are left out).
    pub changed_files: Vec<PathBuf>,
    /// Affected packages, sorted by name.
    pub packages: Vec<AffectedPackage>,
}

impl Affected {
    /// The affected package names, sorted.
    pub fn package_names(&self) -> Vec<&str> {
        self.packages
            .iter()
            .map(|package| package.name.as_str())
            .collect()
    }
}

#[derive(Debug, Default)]
struct AffectedConfig {
    base: Option<String>,
    global: Vec<glob::Pattern>,
}

impl Workspace {
    /// The packages affected by changes since `options.base`: committed changes on this
    /// branch (`git diff <base>...HEAD`), plus staged, unstaged, and untracked files.
    ///
    /// A package is affected when one of its files changed, when a workspace-wide file
    /// changed (`Cargo.toml`, `Cargo.lock`, `rustnx.toml`, the toolchain file, Cargo config,
    /// or a glob in `[affected] global`), or when it depends on an affected package,
    /// transitively and including dev-dependencies.
    pub fn affected(
        &self,
        options: &AffectedOptions,
    ) -> std::result::Result<Affected, AffectedError> {
        let config = read_config(self.root())?;
        let base = options
            .base
            .clone()
            .or(config.base.clone())
            .unwrap_or_else(|| default_base(self.root()));

        let git_root = PathBuf::from(git(self.root(), &["rev-parse", "--show-toplevel"])?.trim());
        let git_root = git_root.canonicalize().unwrap_or(git_root);
        let workspace_root = self
            .root()
            .canonicalize()
            .unwrap_or_else(|_| self.root().to_path_buf());

        if !is_commit(self.root(), &base) {
            return Err(AffectedError::UnknownBase(base));
        }

        let mut changed = HashSet::new();
        for args in [
            vec!["diff", "--name-only", "-z", &format!("{base}...HEAD")],
            vec!["diff", "--name-only", "-z", "HEAD"],
            vec!["ls-files", "--others", "--exclude-standard", "-z"],
        ] {
            // `ls-files` reports paths relative to the current directory; run everything
            // from the git root so all paths share one base.
            let output = git(&git_root, &args)?;
            for path in output.split('\0').filter(|path| !path.is_empty()) {
                if let Ok(relative) = git_root.join(path).strip_prefix(&workspace_root) {
                    changed.insert(relative.to_path_buf());
                }
            }
        }
        let mut changed_files: Vec<PathBuf> = changed.into_iter().collect();
        changed_files.sort();

        let packages = self.affected_packages(&workspace_root, &changed_files, &config);
        Ok(Affected {
            base,
            changed_files,
            packages,
        })
    }

    fn affected_packages(
        &self,
        workspace_root: &Path,
        changed_files: &[PathBuf],
        config: &AffectedConfig,
    ) -> Vec<AffectedPackage> {
        let metadata = self.metadata();
        let members: HashSet<&PackageId> = metadata.workspace_members.iter().collect();
        let packages: Vec<(&PackageId, String, PathBuf)> = metadata
            .packages
            .iter()
            .filter(|package| members.contains(&package.id))
            .filter_map(|package| {
                let dir = package.manifest_path.parent()?.as_std_path();
                let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
                let relative = dir.strip_prefix(workspace_root).ok()?.to_path_buf();
                Some((&package.id, package.name.to_string(), relative))
            })
            .collect();

        let mut reasons: BTreeMap<String, AffectedReason> = BTreeMap::new();

        let global = changed_files.iter().find(|file| {
            GLOBAL_FILES
                .iter()
                .any(|global| file.as_path() == Path::new(global))
                || config
                    .global
                    .iter()
                    .any(|pattern| pattern.matches_path(file))
        });
        if let Some(file) = global {
            for (_, name, _) in &packages {
                reasons.insert(
                    name.clone(),
                    AffectedReason::GlobalFile { file: file.clone() },
                );
            }
            return into_packages(reasons);
        }

        let mut files_by_package: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        for file in changed_files {
            let owner = packages
                .iter()
                .filter(|(_, _, dir)| file.starts_with(dir))
                .max_by_key(|(_, _, dir)| dir.components().count());
            if let Some((_, name, _)) = owner {
                files_by_package
                    .entry(name.clone())
                    .or_default()
                    .push(file.clone());
            }
        }
        for (name, files) in files_by_package {
            reasons.insert(name, AffectedReason::Changed { files });
        }

        // Reverse edges between workspace members, dev-dependencies included.
        let names: HashMap<&PackageId, &str> = packages
            .iter()
            .map(|(id, name, _)| (*id, name.as_str()))
            .collect();
        let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
        if let Some(resolve) = &metadata.resolve {
            for node in &resolve.nodes {
                let Some(from) = names.get(&node.id) else {
                    continue;
                };
                for dependency in &node.deps {
                    if let Some(to) = names.get(&dependency.pkg) {
                        dependents.entry(to).or_default().push(from);
                    }
                }
            }
        }

        let mut queue: VecDeque<String> = reasons.keys().cloned().collect();
        while let Some(name) = queue.pop_front() {
            let mut next: Vec<&str> = dependents.get(name.as_str()).cloned().unwrap_or_default();
            next.sort_unstable();
            for dependent in next {
                if !reasons.contains_key(dependent) {
                    reasons.insert(
                        dependent.to_string(),
                        AffectedReason::DependsOn {
                            package: name.clone(),
                        },
                    );
                    queue.push_back(dependent.to_string());
                }
            }
        }
        into_packages(reasons)
    }
}

fn is_commit(root: &Path, base: &str) -> bool {
    let commit = format!("{base}^{{commit}}");
    git(root, &["rev-parse", "--verify", "--quiet", &commit]).is_ok()
}

/// The first of `origin/HEAD`, [`DEFAULT_BASE`], and [`FALLBACK_BASE`] that is a commit, else
/// [`DEFAULT_BASE`]. A CI checkout often has no `origin/HEAD`.
fn default_base(root: &Path) -> String {
    let head = git(
        root,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    );
    let head = head.ok().map(|name| name.trim().to_string());
    head.into_iter()
        .chain([DEFAULT_BASE.to_string(), FALLBACK_BASE.to_string()])
        .find(|base| is_commit(root, base))
        .unwrap_or_else(|| DEFAULT_BASE.to_string())
}

fn into_packages(reasons: BTreeMap<String, AffectedReason>) -> Vec<AffectedPackage> {
    reasons
        .into_iter()
        .map(|(name, reason)| AffectedPackage { name, reason })
        .collect()
}

fn read_config(root: &Path) -> std::result::Result<AffectedConfig, AffectedError> {
    let path = root.join("rustnx.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(AffectedConfig::default());
    };
    let document: toml_edit::DocumentMut = text
        .parse()
        .map_err(|error| AffectedError::Config(format!("{}: {error}", path.display())))?;
    let Some(table) = document.get("affected") else {
        return Ok(AffectedConfig::default());
    };
    let table = table
        .as_table_like()
        .ok_or_else(|| AffectedError::Config("`affected` must be a table".to_string()))?;

    let mut config = AffectedConfig::default();
    for (key, value) in table.iter() {
        match key {
            "base" => {
                config.base = Some(
                    value
                        .as_str()
                        .ok_or_else(|| {
                            AffectedError::Config("`affected.base` must be a string".to_string())
                        })?
                        .to_string(),
                );
            }
            "global" => {
                let array = value.as_array().ok_or_else(|| {
                    AffectedError::Config("`affected.global` must be an array of globs".to_string())
                })?;
                for item in array.iter() {
                    let glob = item.as_str().ok_or_else(|| {
                        AffectedError::Config(
                            "`affected.global` must be an array of globs".to_string(),
                        )
                    })?;
                    config
                        .global
                        .push(glob::Pattern::new(glob).map_err(|error| {
                            AffectedError::Config(format!(
                                "`affected.global` glob {glob:?}: {error}"
                            ))
                        })?);
                }
            }
            other => {
                return Err(AffectedError::Config(format!(
                    "unknown key `affected.{other}` (expected `base` or `global`)"
                )));
            }
        }
    }
    Ok(config)
}

fn git(dir: &Path, args: &[&str]) -> std::result::Result<String, AffectedError> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|error| AffectedError::Git {
            command: args.join(" "),
            message: error.to_string(),
        })?;
    if !output.status.success() {
        return Err(AffectedError::Git {
            command: args.join(" "),
            message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
