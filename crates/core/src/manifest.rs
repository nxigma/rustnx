use std::fs;
use std::path::{Path, PathBuf};

use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveMemberResult {
    Removed(String),
    NotPresent(String),
}

pub fn init_workspace(root: impl AsRef<Path>, members: &[String]) -> Result<PathBuf> {
    let root = root.as_ref();
    let manifest_path = root.join("Cargo.toml");
    if manifest_path.exists() {
        return Err(Error::InvalidManifest {
            path: manifest_path,
            reason: "Cargo.toml already exists".to_string(),
        });
    }

    fs::create_dir_all(root).map_err(|source| Error::Write {
        path: root.to_path_buf(),
        source,
    })?;

    let mut document = DocumentMut::new();
    let mut workspace = Table::new();
    let mut member_array = Array::new();
    for member in members {
        member_array.push(member.as_str());
    }
    workspace.insert("members", Item::Value(Value::Array(member_array)));
    workspace.insert("resolver", Item::Value(Value::from("3")));
    document.insert("workspace", Item::Table(workspace));

    write_manifest(&manifest_path, &document)?;
    Ok(manifest_path)
}

pub fn remove_workspace_member(
    workspace_root: impl AsRef<Path>,
    member_dir: impl AsRef<Path>,
) -> Result<RemoveMemberResult> {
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
    let mut removed = false;
    let mut index = 0;
    while index < members.len() {
        if members.get(index).and_then(Value::as_str) == Some(member.as_str()) {
            members.remove(index);
            removed = true;
        } else {
            index += 1;
        }
    }

    if !removed {
        return Ok(RemoveMemberResult::NotPresent(member));
    }

    write_manifest(&manifest_path, &document)?;
    Ok(RemoveMemberResult::Removed(member))
}

pub fn add_path_dependency(
    from_manifest: impl AsRef<Path>,
    target_name: &str,
    target_dir: impl AsRef<Path>,
) -> Result<bool> {
    let from_manifest = from_manifest.as_ref();
    let from_dir = project_dir(from_manifest);
    let rel_path = normalize_path(&relative_path(&from_dir, target_dir.as_ref()));

    let mut document = read_manifest(from_manifest)?;
    if document.get("dependencies").is_none() {
        document.insert("dependencies", Item::Table(Table::new()));
    }
    let deps = document
        .get_mut("dependencies")
        .and_then(Item::as_table_mut)
        .ok_or_else(|| Error::InvalidManifest {
            path: from_manifest.to_path_buf(),
            reason: "[dependencies] must be a table".to_string(),
        })?;

    if let Some(existing) = deps.get(target_name)
        && existing
            .as_table_like()
            .and_then(|t| t.get("path"))
            .and_then(Item::as_str)
            == Some(rel_path.as_str())
    {
        return Ok(false);
    }

    let mut inline = InlineTable::new();
    inline.insert("path", Value::from(rel_path));
    deps.insert(target_name, Item::Value(Value::InlineTable(inline)));
    write_manifest(from_manifest, &document)?;
    Ok(true)
}

pub fn remove_path_dependency(from_manifest: impl AsRef<Path>, target_name: &str) -> Result<bool> {
    let from_manifest = from_manifest.as_ref();
    let mut document = read_manifest(from_manifest)?;
    let Some(deps) = document
        .get_mut("dependencies")
        .and_then(Item::as_table_mut)
    else {
        return Ok(false);
    };

    if deps.remove(target_name).is_none() {
        return Ok(false);
    }

    write_manifest(from_manifest, &document)?;
    Ok(true)
}

pub fn list_dependencies(from_manifest: impl AsRef<Path>) -> Result<Vec<(String, Option<String>)>> {
    let from_manifest = from_manifest.as_ref();
    let document = read_manifest(from_manifest)?;
    let Some(deps) = document.get("dependencies").and_then(Item::as_table_like) else {
        return Ok(Vec::new());
    };

    let mut result = Vec::new();
    for (name, item) in deps.iter() {
        let path = item
            .as_table_like()
            .and_then(|t| t.get("path"))
            .and_then(Item::as_str)
            .map(ToOwned::to_owned);
        result.push((name.to_string(), path));
    }
    Ok(result)
}

fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from_components: Vec<_> = from.components().collect();
    let to_components: Vec<_> = to.components().collect();

    let common = from_components
        .iter()
        .zip(to_components.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let mut result = PathBuf::new();
    for _ in common..from_components.len() {
        result.push("..");
    }
    for component in &to_components[common..] {
        result.push(component.as_os_str());
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    result
}

pub fn project_dir(manifest_path: impl AsRef<Path>) -> PathBuf {
    manifest_path
        .as_ref()
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}
