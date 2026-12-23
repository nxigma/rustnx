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
    WebApi,
}

impl ProjectTemplate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::Library => "library",
            Self::WebApi => "webapi",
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
            "webapi" | "web" => Ok(Self::WebApi),
            other => Err(Error::InvalidProjectName {
                name: other.to_string(),
                reason: "supported templates are console, library, and webapi".to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CreateProjectOptions {
    pub name: String,
    pub template: ProjectTemplate,
    pub target_dir: PathBuf,
    pub workspace_root: Option<PathBuf>,
}

impl CreateProjectOptions {
    /// Options for creating project `name` from `template` in `target_dir`, outside any
    /// workspace. Set [`Self::workspace_root`] to register it with a workspace.
    pub fn new(
        name: impl Into<String>,
        template: ProjectTemplate,
        target_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            name: name.into(),
            template,
            target_dir: target_dir.into(),
            workspace_root: None,
        }
    }

    /// Registers the new project with the workspace at `workspace_root`.
    pub fn with_workspace_root(mut self, workspace_root: impl Into<PathBuf>) -> Self {
        self.workspace_root = Some(workspace_root.into());
        self
    }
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

    let manifest_content = match options.template {
        ProjectTemplate::Console | ProjectTemplate::Library => package_manifest(&options.name),
        ProjectTemplate::WebApi => webapi_manifest(&options.name),
    };
    write_file(target_dir.join("Cargo.toml"), &manifest_content)?;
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
        ProjectTemplate::WebApi => {
            write_file(
                target_dir.join("src").join("main.rs"),
                &webapi_source(&options.name),
            )?;
            write_file(target_dir.join("appsettings.json"), webapi_appsettings())?;
        }
    }

    if let Some(workspace_root) = &options.workspace_root
        && manifest::has_workspace_table(workspace_root.join("Cargo.toml"))?
    {
        manifest::add_workspace_member(workspace_root, target_dir)?;
    } else {
        // A standalone package is its own root manifest, where profiles take effect.
        let manifest_path = target_dir.join("Cargo.toml");
        let mut document = manifest::read_manifest(&manifest_path)?;
        manifest::apply_lean_dev_profile(&mut document);
        manifest::write_manifest(&manifest_path, &document)?;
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

fn webapi_manifest(name: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[dependencies]
http = "1"
serde = {{ version = "1", features = ["derive"] }}
tokio = {{ version = "1", features = ["macros", "rt-multi-thread"] }}
rustnx = {{ version = "{version}", features = ["web"] }}
"#
    )
}

fn webapi_source(name: &str) -> String {
    format!(
        r#"use http::StatusCode;
use serde::Serialize;
use rustnx::web::{{Results, WebApplication}};

#[derive(Serialize)]
struct HealthResponse {{
    status: &'static str,
}}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {{
    let builder = WebApplication::builder_with_args(std::env::args().skip(1));
    let port = builder
        .configuration()
        .get_string("Server:Port")
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(3000);

    let mut app = builder.try_build()?;

    app.map_get("/", || async {{
        Results::text(StatusCode::OK, "Hello from {name}!")
    }})?;

    app.map_get("/health", || async {{
        Results::json(StatusCode::OK, &HealthResponse {{ status: "ok" }})
    }})?;

    app.run(([127, 0, 0, 1], port)).await?;
    Ok(())
}}
"#
    )
}

fn webapi_appsettings() -> &'static str {
    r#"{
  "Server": {
    "Port": 3000
  }
}
"#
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
