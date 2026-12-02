use std::fs;
use std::path::{Path, PathBuf};

use toml_edit::{Array, DocumentMut, Item, Value};

use crate::error::{Error, Result};

pub fn read_manifest(path: impl AsRef<Path>) -> Result<DocumentMut> {
    let path = path.as_ref();
    let raw = fs::read_to_string(path).map_err(|source| Error::Read {
        path: path.to_path_buf(),
        source,
    })?;

    raw.parse::<DocumentMut>()
        .map_err(|source| Error::Manifest {
            path: path.to_path_buf(),
            source,
        })
}

pub fn write_manifest(path: impl AsRef<Path>, document: &DocumentMut) -> Result<()> {
    let path = path.as_ref();
    fs::write(path, document.to_string()).map_err(|source| Error::Write {
        path: path.to_path_buf(),
        source,
    })
}

pub fn has_workspace_table(manifest_path: impl AsRef<Path>) -> Result<bool> {
    let path = manifest_path.as_ref();
    if !path.exists() {
        return Ok(false);
    }

    let document = read_manifest(path)?;
    Ok(document.get("workspace").is_some())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddMemberResult {
    Added(String),
    AlreadyPresent(String),
    CoveredByGlob(String),
}

pub fn add_workspace_member(
    workspace_root: impl AsRef<Path>,
    member_dir: impl AsRef<Path>,
) -> Result<AddMemberResult> {
    let workspace_root = workspace_root.as_ref();
    let member_dir = member_dir.as_ref();
    let manifest_path = workspace_root.join("Cargo.toml");

    let mut document = read_manifest(&manifest_path)?;
    let Some(workspace) = document.get_mut("workspace") else {
        return Err(Error::NotAWorkspace(manifest_path));
    };

    let member = member_dir
        .strip_prefix(workspace_root)
        .map_err(|_| Error::OutsideWorkspace {
            path: member_dir.to_path_buf(),
            root: workspace_root.to_path_buf(),
        })?;

    let member = normalize_path(member);

    let members = ensure_members_array(workspace, &manifest_path)?;
    let existing: Vec<String> = members
        .iter()
        .filter_map(|item| item.as_str().map(ToString::to_string))
        .collect();

    if existing.iter().any(|entry| entry == &member) {
        return Ok(AddMemberResult::AlreadyPresent(member));
    }

    if let Some(pattern) = existing.iter().find(|entry| glob_matches(entry, &member)) {
        return Ok(AddMemberResult::CoveredByGlob(pattern.clone()));
    }

    if !member_dir.join("Cargo.toml").is_file() {
        return Err(Error::MissingPackageManifest(member_dir.to_path_buf()));
    }

    members.push(member.clone());
    write_manifest(&manifest_path, &document)?;

    Ok(AddMemberResult::Added(member))
}

fn ensure_members_array<'a>(
    workspace: &'a mut Item,
    manifest_path: &Path,
) -> Result<&'a mut Array> {
    let table = workspace
        .as_table_mut()
        .ok_or_else(|| Error::InvalidManifest {
            path: manifest_path.to_path_buf(),
            reason: "[workspace] must be a table".to_string(),
        })?;

    if table.get("members").is_none() {
        table.insert("members", Item::Value(Value::Array(Array::new())));
    }

    table
        .get_mut("members")
        .and_then(Item::as_array_mut)
        .ok_or_else(|| Error::InvalidManifest {
            path: manifest_path.to_path_buf(),
            reason: "[workspace].members must be an array".to_string(),
        })
}

fn normalize_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn glob_matches(pattern: &str, candidate: &str) -> bool {
    let options = glob::MatchOptions {
        require_literal_separator: true,
        ..glob::MatchOptions::new()
    };

    glob::Pattern::new(pattern)
        .map(|pattern| pattern.matches_with(candidate, options))
        .unwrap_or(false)
}

pub fn project_dir(manifest_path: impl AsRef<Path>) -> PathBuf {
    manifest_path
        .as_ref()
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}
