use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::error::{Error, Result};
use crate::manifest;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectTemplate {
    Console,
    Library,
}

impl ProjectTemplate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::Library => "library",
        }
    }
}

impl fmt::Display for ProjectTemplate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ProjectTemplate {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "console" => Ok(Self::Console),
            "library" | "lib" => Ok(Self::Library),
            other => Err(Error::InvalidProjectName {
                name: other.to_string(),
                reason: "supported templates are console and library".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreateProjectOptions {
    pub name: String,
    pub template: ProjectTemplate,
    pub target_dir: PathBuf,
    pub workspace_root: Option<PathBuf>,
}

pub fn create_project(options: CreateProjectOptions) -> Result<PathBuf> {
    validate_project_name(&options.name)?;

    let target_dir = &options.target_dir;
    if target_dir.exists() {
        let mut entries = fs::read_dir(target_dir).map_err(|source| Error::Read {
            path: target_dir.clone(),
            source,
        })?;

        if entries.next().is_some() {
            return Err(Error::TargetExists(target_dir.clone()));
        }
    }

    fs::create_dir_all(target_dir).map_err(|source| Error::Write {
        path: target_dir.clone(),
        source,
    })?;

    write_file(
        target_dir.join("Cargo.toml"),
        &package_manifest(&options.name),
    )?;
    write_file(target_dir.join(".gitignore"), "/target\n")?;

    match options.template {
        ProjectTemplate::Console => {
            write_file(
                target_dir.join("src").join("main.rs"),
                &console_source(&options.name),
            )?;
        }
        ProjectTemplate::Library => {
            write_file(
                target_dir.join("src").join("lib.rs"),
                &library_source(&options.name),
            )?;
        }
    }

    if let Some(workspace_root) = &options.workspace_root {
        if manifest::has_workspace_table(workspace_root.join("Cargo.toml"))? {
            manifest::add_workspace_member(workspace_root, target_dir)?;
        }
    }

    Ok(target_dir.clone())
}

fn validate_project_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::InvalidProjectName {
            name: name.to_string(),
            reason: "name cannot be empty".to_string(),
        });
    }

    if !name
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '-' || character == '_')
    {
        return Err(Error::InvalidProjectName {
            name: name.to_string(),
            reason: "use only ASCII letters, digits, hyphens, and underscores".to_string(),
        });
    }

    let first = name.chars().next().expect("name is not empty");
    if !first.is_ascii_alphabetic() && first != '_' {
        return Err(Error::InvalidProjectName {
            name: name.to_string(),
            reason: "name must start with a letter or underscore".to_string(),
        });
    }

    Ok(())
}

fn package_manifest(name: &str) -> String {
    format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[dependencies]
"#
    )
}

fn console_source(name: &str) -> String {
    format!(
        r#"fn main() {{
    println!("Hello from {name}!");
}}
"#
    )
}

fn library_source(name: &str) -> String {
    format!(
        r#"//! {name}

pub fn greet() -> &'static str {{
    "Hello from {name}!"
}}

#[cfg(test)]
mod tests {{
    use super::*;

    #[test]
    fn greet_works() {{
        assert_eq!(greet(), "Hello from {name}!");
    }}
}}
"#
    )
}

fn write_file(path: impl AsRef<Path>, contents: &str) -> Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| Error::Write {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    fs::write(path, contents).map_err(|source| Error::Write {
        path: path.to_path_buf(),
        source,
    })
}
