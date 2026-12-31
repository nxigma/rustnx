mod target;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
use std::thread;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use rustnx_core::{CreateProjectOptions, ProjectTemplate, Workspace, create_project};

#[derive(Debug, Parser)]
#[command(
    name = "rustnx",
    version,
    about = "RustNX CLI - Rust workspace and application tooling"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Create a new Rust project
    New(NewArgs),
    /// Build the current package or workspace
    Build(BuildArgs),
    /// Build and run a binary
    Run(RunArgs),
    /// Run tests
    Test(TestArgs),
    /// Remove build artifacts
    Clean(CleanArgs),
    /// Check the current package or workspace without producing binaries
    Check(CheckArgs),
    /// Fetch and cache dependencies (cargo fetch)
    Restore(RestoreArgs),
    /// Watch source files and re-run a cargo command on changes
    Watch(WatchArgs),
    /// Print the workspace dependency graph
    Graph(GraphArgs),
    /// List the packages affected by changes since a git base
    Affected(AffectedArgs),
    /// Report, clean, and shrink the Cargo target/ directory
    Target(target::TargetArgs),
    /// Check crate dependencies against the [boundaries] rules in rustnx.toml
    Boundaries(BoundariesArgs),
    /// Manage the Cargo workspace
    Workspace(WorkspaceArgs),
    /// Manage inter-crate dependencies in the workspace
    Ref(RefArgs),
    /// Manage SQL database migrations
    Db(DbArgs),
}

#[derive(Debug, Args)]
struct NewArgs {
    /// Project template
    #[arg(value_parser = ["console", "library", "lib", "webapi", "web"])]
    template: String,

    /// Project name
    name: String,

    /// Exact directory to create (defaults to ./<name>)
    #[arg(short, long)]
    path: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct BuildArgs {
    /// Package to build
    #[arg(short, long)]
    package: Option<String>,

    /// Only the packages affected by changes since the git base (see `rustnx affected`)
    #[arg(long, conflicts_with_all = ["package", "workspace"])]
    affected: bool,

    /// Git ref `--affected` compares with (default: `[affected] base` in rustnx.toml, then the remote's default branch)
    #[arg(long, requires = "affected")]
    base: Option<String>,

    /// Build all workspace members
    #[arg(long)]
    workspace: bool,

    /// Build with optimizations
    #[arg(long)]
    release: bool,

    /// Additional arguments passed to cargo build
    #[arg(last = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

#[derive(Debug, Args)]
struct RunArgs {
    /// Package to run
    #[arg(short, long)]
    package: Option<String>,

    /// Build with optimizations
    #[arg(long)]
    release: bool,

    /// Arguments passed to the application
    #[arg(last = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

#[derive(Debug, Args)]
struct TestArgs {
    /// Package to test
    #[arg(short, long)]
    package: Option<String>,

    /// Only the packages affected by changes since the git base (see `rustnx affected`)
    #[arg(long, conflicts_with_all = ["package", "workspace"])]
    affected: bool,

    /// Git ref `--affected` compares with (default: `[affected] base` in rustnx.toml, then the remote's default branch)
    #[arg(long, requires = "affected")]
    base: Option<String>,

    /// Test all workspace members
    #[arg(long)]
    workspace: bool,

    /// Test with optimizations
    #[arg(long)]
    release: bool,

    /// Additional arguments passed to cargo test
    #[arg(last = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

#[derive(Debug, Args)]
struct CleanArgs {
    /// Package to clean
    #[arg(short, long)]
    package: Option<String>,

    /// Clean all workspace members
    #[arg(long)]
    workspace: bool,

    /// Additional arguments passed to cargo clean
    #[arg(last = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

#[derive(Debug, Args)]
struct CheckArgs {
    /// Package to check
    #[arg(short, long)]
    package: Option<String>,

    /// Only the packages affected by changes since the git base (see `rustnx affected`)
    #[arg(long, conflicts_with_all = ["package", "workspace"])]
    affected: bool,

    /// Git ref `--affected` compares with (default: `[affected] base` in rustnx.toml, then the remote's default branch)
    #[arg(long, requires = "affected")]
    base: Option<String>,

    /// Check all workspace members
    #[arg(long)]
    workspace: bool,

    /// Check all targets (tests, benches, examples)
    #[arg(long)]
    all_targets: bool,

    /// Additional arguments passed to cargo check
    #[arg(last = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

#[derive(Debug, Args)]
struct RestoreArgs {
    /// Require Cargo.lock to be up to date
    #[arg(long)]
    locked: bool,

    /// Additional arguments passed to cargo fetch
    #[arg(last = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

#[derive(Debug, Args)]
struct WatchArgs {
    /// Cargo subcommand to run on change
    #[arg(default_value = "run", value_parser = ["run", "test", "build", "check"])]
    action: String,

    /// Package to watch
    #[arg(short, long)]
    package: Option<String>,

    /// Watch all workspace members
    #[arg(long)]
    workspace: bool,

    /// Poll interval in milliseconds
    #[arg(long, default_value_t = 350)]
    interval_ms: u64,

    /// Additional arguments passed to the cargo subcommand
    #[arg(last = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

#[derive(Debug, Args)]
struct AffectedArgs {
    /// Git ref to compare with (default: `[affected] base` in rustnx.toml, then the remote's default branch)
    #[arg(long)]
    base: Option<String>,

    /// Print the result as JSON (base, changed files, and each package with its reason)
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct BoundariesArgs {
    /// Print the violations as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct GraphArgs {
    /// Print the graph as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct WorkspaceArgs {
    #[command(subcommand)]
    command: WorkspaceCommand,
}

#[derive(Debug, Subcommand)]
enum WorkspaceCommand {
    /// Initialize a new Cargo workspace manifest
    Init {
        /// Directory to initialize (defaults to current directory)
        #[arg(short, long)]
        path: Option<PathBuf>,
        /// Initial member globs or paths
        #[arg(short, long)]
        members: Vec<String>,
    },
    /// List workspace packages
    List,
    /// Add a package directory to the workspace
    Add {
        /// Path to the package directory
        path: PathBuf,
    },
    /// Remove a package directory from [workspace].members
    Remove {
        /// Path to the package directory
        path: PathBuf,
    },
}

#[derive(Debug, Args)]
struct RefArgs {
    #[command(subcommand)]
    command: RefCommand,
}

#[derive(Debug, Args)]
struct DbArgs {
    #[command(subcommand)]
    command: DbCommand,
}

#[derive(Debug, Subcommand)]
enum DbCommand {
    /// Scaffold a new timestamped .up.sql / .down.sql migration pair
    Add {
        /// Migration name (e.g. create_orders)
        name: String,
        /// Migrations directory (defaults to ./migrations)
        #[arg(short, long, default_value = "migrations")]
        dir: PathBuf,
    },
    /// Apply all pending SQL migrations
    Migrate {
        /// Migrations directory (defaults to ./migrations)
        #[arg(short, long, default_value = "migrations")]
        dir: PathBuf,
        /// Database connection URL (defaults to Database:ConnectionString in appsettings.json)
        #[arg(short, long)]
        connection: Option<String>,
        /// Timeout in seconds to wait for the database migration lock
        #[arg(long, default_value_t = 30, value_name = "SECS")]
        lock_timeout: u64,
        /// Optional timeout in seconds for each migration step execution
        #[arg(long, value_name = "SECS")]
        statement_timeout: Option<u64>,
        /// Optional timeout in seconds for DDL table lock acquisition (Postgres/MySQL)
        #[arg(long, value_name = "SECS")]
        ddl_lock_timeout: Option<u64>,
        /// Optional custom lock key namespace for PostgreSQL/MySQL advisory locks
        #[arg(long, value_name = "KEY")]
        lock_key: Option<String>,
        /// Validate and print pending migrations without applying them
        #[arg(long)]
        dry_run: bool,
        /// Allow pending migrations that sort before already-applied migrations
        #[arg(long)]
        allow_out_of_order: bool,
        /// Allow applied migrations in database missing from the local migrations directory
        #[arg(long)]
        allow_missing_applied: bool,
        /// Skip verifying checksums of already-applied migrations
        #[arg(long)]
        no_verify_checksums: bool,
    },
    /// Roll back applied SQL migrations
    Rollback {
        /// Migrations directory (defaults to ./migrations)
        #[arg(short, long, default_value = "migrations")]
        dir: PathBuf,
        /// Database connection URL (defaults to Database:ConnectionString in appsettings.json)
        #[arg(short, long)]
        connection: Option<String>,
        /// Number of applied migrations to roll back
        #[arg(long, default_value_t = 1, value_name = "N")]
        steps: usize,
        /// Timeout in seconds to wait for the database migration lock
        #[arg(long, default_value_t = 30, value_name = "SECS")]
        lock_timeout: u64,
        /// Optional timeout in seconds for each migration step execution
        #[arg(long, value_name = "SECS")]
        statement_timeout: Option<u64>,
        /// Optional timeout in seconds for DDL table lock acquisition (Postgres/MySQL)
        #[arg(long, value_name = "SECS")]
        ddl_lock_timeout: Option<u64>,
        /// Optional custom lock key namespace for PostgreSQL/MySQL advisory locks
        #[arg(long, value_name = "KEY")]
        lock_key: Option<String>,
    },
    /// Show applied, pending, checksum mismatch, and missing SQL migrations
    Status {
        /// Migrations directory (defaults to ./migrations)
        #[arg(short, long, default_value = "migrations")]
        dir: PathBuf,
        /// Database connection URL (defaults to Database:ConnectionString in appsettings.json)
        #[arg(short, long)]
        connection: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum RefCommand {
    /// Add a path dependency from one workspace package to another
    Add {
        /// Target package name to reference
        target: String,
        /// Source package name (defaults to package in current directory)
        #[arg(short, long)]
        project: Option<String>,
    },
    /// Remove a dependency from a workspace package
    Remove {
        /// Target package name to remove
        target: String,
        /// Source package name (defaults to package in current directory)
        #[arg(short, long)]
        project: Option<String>,
    },
    /// List dependencies of a workspace package
    List {
        /// Package name (defaults to package in current directory)
        project: Option<String>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match run(cli) {
        Ok(code) => ExitCode::from(code as u8),
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<i32> {
    match cli.command {
        Commands::New(args) => run_new(args),
        Commands::Build(args) => run_build(args),
        Commands::Run(args) => run_run(args),
        Commands::Test(args) => run_test(args),
        Commands::Clean(args) => run_clean(args),
        Commands::Check(args) => run_check(args),
        Commands::Restore(args) => run_restore(args),
        Commands::Watch(args) => run_watch(args),
        Commands::Graph(args) => run_graph(args),
        Commands::Affected(args) => run_affected(args),
        Commands::Target(args) => target::run(args),
        Commands::Boundaries(args) => run_boundaries(args),
        Commands::Workspace(args) => run_workspace(args),
        Commands::Ref(args) => run_ref(args),
        Commands::Db(args) => run_db(args),
    }
}

fn run_new(args: NewArgs) -> Result<i32> {
    let cwd = env::current_dir().context("failed to read the current directory")?;
    let template: ProjectTemplate = args.template.parse()?;
    let target_dir = match args.path {
        Some(path) => resolve_path(&cwd, path),
        None => cwd.join(&args.name),
    };

    let workspace_root = find_enclosing_workspace_root(&cwd);

    let mut options = CreateProjectOptions::new(args.name.clone(), template, target_dir);
    options.workspace_root = workspace_root.clone();
    let created = create_project(options)?;

    println!("Created {template} project at {}", created.display());

    if workspace_root.is_some() {
        println!("Registered the project in the workspace.");
    }

    match template {
        ProjectTemplate::Console | ProjectTemplate::WebApi => {
            println!("\nNext steps:\n  cd {}\n  cargo run", created.display());
        }
        ProjectTemplate::Library => {
            println!("\nNext steps:\n  cd {}\n  cargo test", created.display());
        }
    }

    Ok(0)
}

fn run_build(args: BuildArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let Some(mut cargo_args) = selection_args(
        &cwd,
        args.package.as_deref(),
        args.workspace,
        args.affected,
        args.base,
    )?
    else {
        return Ok(0);
    };
    if args.release {
        cargo_args.push("--release".to_string());
    }
    cargo_args.extend(args.args);

    run_cargo("build", &cwd, cargo_args)
}

fn run_run(args: RunArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let mut cargo_args = package_args(args.package.as_deref(), false);
    if args.release {
        cargo_args.push("--release".to_string());
    }

    if !args.args.is_empty() {
        cargo_args.push("--".to_string());
        cargo_args.extend(args.args);
    }

    run_cargo("run", &cwd, cargo_args)
}

fn run_test(args: TestArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let Some(mut cargo_args) = selection_args(
        &cwd,
        args.package.as_deref(),
        args.workspace,
        args.affected,
        args.base,
    )?
    else {
        return Ok(0);
    };
    if args.release {
        cargo_args.push("--release".to_string());
    }
    cargo_args.extend(args.args);

    run_cargo("test", &cwd, cargo_args)
}

fn run_clean(args: CleanArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let mut cargo_args = package_args(args.package.as_deref(), args.workspace);
    cargo_args.extend(args.args);

    run_cargo("clean", &cwd, cargo_args)
}

fn run_check(args: CheckArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let Some(mut cargo_args) = selection_args(
        &cwd,
        args.package.as_deref(),
        args.workspace,
        args.affected,
        args.base,
    )?
    else {
        return Ok(0);
    };
    if args.all_targets {
        cargo_args.push("--all-targets".to_string());
    }
    cargo_args.extend(args.args);

    run_cargo("check", &cwd, cargo_args)
}

fn run_restore(args: RestoreArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let mut cargo_args = Vec::new();
    if args.locked {
        cargo_args.push("--locked".to_string());
    }
    cargo_args.extend(args.args);

    run_cargo("fetch", &cwd, cargo_args)
}

fn run_watch(args: WatchArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let mut cargo_args = package_args(
        args.package.as_deref(),
        args.workspace && args.action != "run",
    );
    if args.action == "run" && !args.args.is_empty() {
        cargo_args.push("--".to_string());
        cargo_args.extend(args.args.clone());
    } else {
        cargo_args.extend(args.args.clone());
    }

    let interval = Duration::from_millis(args.interval_ms.max(50));
    let mut last_snapshot = snapshot_watched_files(&cwd);
    let mut child = Some(spawn_cargo(&args.action, &cwd, &cargo_args)?);

    loop {
        thread::sleep(interval);

        if let Some(proc) = child.as_mut()
            && let Some(status) = proc.try_wait()?
        {
            eprintln!(
                "[rustnx watch] `cargo {}` exited with status {}",
                args.action, status
            );
            child = None;
        }

        let next_snapshot = snapshot_watched_files(&cwd);
        if next_snapshot != last_snapshot {
            last_snapshot = next_snapshot;
            if let Some(mut proc) = child.take() {
                let _ = proc.kill();
                let _ = proc.wait();
            }
            eprintln!(
                "[rustnx watch] change detected, running `cargo {}`...",
                args.action
            );
            child = Some(spawn_cargo(&args.action, &cwd, &cargo_args)?);
        }
    }
}

fn spawn_cargo(subcommand: &str, cwd: &Path, args: &[String]) -> Result<Child> {
    Command::new("cargo")
        .arg(subcommand)
        .args(args)
        .current_dir(cwd)
        .spawn()
        .with_context(|| format!("failed to spawn `cargo {subcommand}`"))
}

fn snapshot_watched_files(root: &Path) -> BTreeMap<PathBuf, SystemTime> {
    let mut files = BTreeMap::new();
    collect_watched_files(root, &mut files);
    files
}

fn collect_watched_files(dir: &Path, out: &mut BTreeMap<PathBuf, SystemTime>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();

        if path.is_dir() {
            if matches!(name.as_ref(), "target" | ".git" | "node_modules") {
                continue;
            }
            collect_watched_files(&path, out);
            continue;
        }

        let is_watched = name.ends_with(".rs")
            || name == "Cargo.toml"
            || name == "Cargo.lock"
            || (name.starts_with("appsettings") && name.ends_with(".json"));

        if is_watched
            && let Ok(meta) = entry.metadata()
            && let Ok(modified) = meta.modified()
        {
            out.insert(path, modified);
        }
    }
}

fn run_boundaries(args: BoundariesArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let workspace = Workspace::discover(&cwd).context(
        "no Cargo workspace found; run this command inside a Cargo package or workspace",
    )?;
    let violations = workspace.check_boundaries()?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "violations": violations }))?
        );
    } else if violations.is_empty() {
        println!("Boundaries OK: no dependency breaks the rules in rustnx.toml.");
    } else {
        eprintln!("{} boundary violation(s):", violations.len());
        for violation in &violations {
            eprintln!("  {violation}");
        }
    }
    Ok(if violations.is_empty() { 0 } else { 1 })
}

fn run_graph(args: GraphArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let workspace = Workspace::discover(&cwd).context(
        "no Cargo workspace found; run this command inside a Cargo package or workspace",
    )?;
    let graph = workspace.graph()?;
    let build_order = graph.build_order()?;

    if args.json {
        let payload = serde_json::json!({
            "workspace": {
                "name": workspace.name(),
                "root": workspace.root(),
            },
            "packages": graph.package_names(),
            "edges": graph.edges(),
            "build_order": build_order,
        });

        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(0);
    }

    println!("Workspace Project Graph: \"{}\"", workspace.name());
    println!();
    println!("Topological Build Order (DAG):");
    for (index, name) in build_order.iter().enumerate() {
        let kind = workspace.package_kind(name).unwrap_or("package");
        println!("  {}. {name} ({kind})", index + 1);
    }

    println!();
    println!("Dependency Details:");
    println!("{}", "-".repeat(80));
    for name in build_order.iter().rev() {
        println!("Project: {name}");
        println!(
            "  Dependencies: {}",
            format_relation(&graph.dependencies(name))
        );
        println!(
            "  Dependents:   {}",
            format_relation(&graph.dependents(name))
        );
    }

    Ok(0)
}

fn format_relation(items: &[String]) -> String {
    if items.is_empty() {
        "(none)".to_string()
    } else {
        items.join(", ")
    }
}

fn run_workspace(args: WorkspaceArgs) -> Result<i32> {
    let cwd = current_dir()?;

    if let WorkspaceCommand::Init { path, members } = args.command {
        let root = match path {
            Some(path) => resolve_path(&cwd, path),
            None => cwd,
        };
        let members = if members.is_empty() {
            vec!["apps/*".to_string(), "crates/*".to_string()]
        } else {
            members
        };
        let manifest = rustnx_core::manifest::init_workspace(&root, &members)?;
        init_workspace_layout(&root)?;

        println!("Initialized RustNX workspace:");
        println!("  ✓ Cargo.toml (workspace & shared dependencies)");
        println!("  ✓ rustnx.toml (workspace layout & boundary rules)");
        println!("  ✓ AGENTS.md & .agents/skills/rustnx/SKILL.md (AI agent context)");
        println!("  ✓ rust-toolchain.toml & .gitignore");
        println!("  ✓ apps/ & crates/ directories");
        println!("\nManifest: {}", manifest.display());
        return Ok(0);
    }

    let workspace = Workspace::discover(&cwd)
        .context("no Cargo workspace found; run this command inside a workspace")?;

    match args.command {
        WorkspaceCommand::Init { .. } => unreachable!(),
        WorkspaceCommand::List => {
            println!(
                "Workspace: {} ({})",
                workspace.name(),
                workspace.root().display()
            );
            println!();

            for package in workspace.packages() {
                let relative = package
                    .manifest_path
                    .parent()
                    .and_then(|path| path.as_std_path().strip_prefix(workspace.root()).ok())
                    .unwrap_or_else(|| Path::new("."));

                println!(
                    "  {:<28} {:<10} {}",
                    package.name.as_ref(),
                    package.version,
                    relative.display()
                );
            }

            Ok(0)
        }
        WorkspaceCommand::Add { path } => {
            if !workspace.is_workspace() {
                bail!(
                    "{} is not a Cargo workspace; add a [workspace] table to Cargo.toml first",
                    workspace.root().display()
                );
            }

            let member = absolute_path(&path)?;
            let result = rustnx_core::manifest::add_workspace_member(workspace.root(), &member)?;

            match result {
                rustnx_core::manifest::AddMemberResult::Added(member) => {
                    println!("Added {member} to the workspace.");
                }
                rustnx_core::manifest::AddMemberResult::AlreadyPresent(member) => {
                    println!("{member} is already a workspace member.");
                }
                rustnx_core::manifest::AddMemberResult::CoveredByGlob(pattern) => {
                    println!(
                        "{} is already covered by the workspace member pattern {pattern}.",
                        member.display()
                    );
                }
            }

            Ok(0)
        }
        WorkspaceCommand::Remove { path } => {
            if !workspace.is_workspace() {
                bail!(
                    "{} is not a Cargo workspace; add a [workspace] table to Cargo.toml first",
                    workspace.root().display()
                );
            }

            let member = absolute_path(&path)?;
            match rustnx_core::manifest::remove_workspace_member(workspace.root(), &member)? {
                rustnx_core::manifest::RemoveMemberResult::Removed(member) => {
                    println!("Removed {member} from the workspace.");
                }
                rustnx_core::manifest::RemoveMemberResult::NotPresent(member) => {
                    println!("{member} is not listed in [workspace].members.");
                }
            }
            Ok(0)
        }
    }
}

fn init_workspace_layout(root: &Path) -> Result<()> {
    let workspace_name = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("workspace");

    let rustnx_toml = format!(
        r#"# RustNX workspace layout and boundary rules.
# `rustnx boundaries` checks [boundaries]; see docs/cli.md in RustNX for the format.

[workspace]
name = "{workspace_name}"
apps = "apps"
crates = "crates"

[affected]
# Git ref that `rustnx affected` and `--affected` compare with.
base = "origin/main"

[boundaries]
# Allowed workspace dependencies per package directory (globs), for example:
# "crates/domain" = ["crates/shared"]
# Or a table that also denies external crates:
# [boundaries."crates/domain"]
# allow = ["crates/shared"]
# deny-external = ["sqlx", "rustnx-web"]
"#
    );

    let agents_md = r#"# RustNX Workspace

This workspace is managed by the RustNX CLI.

## Layout

- `apps/` - executable applications and API hosts.
- `crates/` - reusable libraries.
- `rustnx.toml` - workspace layout and dependency boundary rules.

## Agent Context

Read `.agents/skills/rustnx/SKILL.md` before changing the workspace.

## Common Commands

```bash
rustnx new webapi server --path apps/server
rustnx new library domain --path crates/domain
rustnx ref add domain --project server
rustnx graph
rustnx boundaries
rustnx test --affected
rustnx target gc --dry-run
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
"#;

    // Links are pinned to the CLI's release tag, so they describe the generated version.
    let version = env!("CARGO_PKG_VERSION");
    let raw = format!("https://raw.githubusercontent.com/nxigma/rustnx/v{version}");
    let skill_md = format!(
        r#"---
name: rustnx
description: Work in the {workspace_name} RustNX workspace. Use for Rust, RustNX, workspace layout, Cargo, and agent guidance.
---

# RustNX Workspace

This project uses the RustNX framework.

## Layout

- `apps/` contains executable applications and API hosts.
- `crates/` contains reusable libraries.
- `rustnx.toml` records workspace layout and boundary rules.

## Rules

- Use the `rustnx` facade crate for framework APIs.
- Add inter-crate dependencies with `rustnx ref add <target> --project <source>`.
- Inspect the workspace with `rustnx workspace list` and `rustnx graph`.
- Keep `rustnx boundaries` passing; extend `[boundaries]` in `rustnx.toml` instead of working around a violation.
- Test a branch with `rustnx test --affected`; free disk with `rustnx target gc`, never by deleting `target/` subdirectories.
- Verify changes with `cargo fmt --all`, workspace clippy, and workspace tests.

## Framework Rules

- `map_*`, `api_*`, `group`, and the OpenAPI and health-check mappings return `Result`; propagate it with `?`.
- A handler takes at most one `FromBody<T>`.
- Register services before `builder.build()`; `FromServices<T>` resolves only registered services.
- Enable exactly one `data-<driver>` feature. `full` includes `data-sqlite`.
- Prefer `api_*` over `map_*` when the OpenAPI document matters.
- Do not edit applied migrations; add a new one.

## Documentation

Read the page for the task before using an API you have not used in this workspace. The links are for RustNX {version}: after upgrading `rustnx`, change the tag in them to the new version.

- Index of all pages: {raw}/llms.txt
- Quick start and features: {raw}/docs/quick-start.md
- Routing: {raw}/docs/routing.md
- Request binding: {raw}/docs/declarative-binding.md
- Dependency injection: {raw}/docs/dependency-injection.md
- Configuration: {raw}/docs/configuration.md
- Data access and migrations: {raw}/docs/data.md
- Authentication: {raw}/docs/auth.md
- OpenAPI: {raw}/docs/openapi.md
- CLI: {raw}/docs/cli.md
- Common mistakes: {raw}/skills/rustnx/references/pitfalls.md
- Examples: https://github.com/nxigma/rustnx/tree/v{version}/skills/rustnx/examples
"#
    );

    write_if_missing(&root.join("rustnx.toml"), &rustnx_toml)?;
    write_if_missing(&root.join("AGENTS.md"), agents_md)?;
    write_if_missing(&root.join(".agents/skills/rustnx/SKILL.md"), &skill_md)?;
    write_if_missing(
        &root.join("rust-toolchain.toml"),
        r#"[toolchain]
channel = "stable"
components = ["rustfmt", "clippy"]
"#,
    )?;
    write_if_missing(&root.join(".gitignore"), "/target\n")?;

    fs::create_dir_all(root.join("apps"))
        .with_context(|| format!("failed to create {}", root.join("apps").display()))?;
    fs::create_dir_all(root.join("crates"))
        .with_context(|| format!("failed to create {}", root.join("crates").display()))?;

    Ok(())
}

fn write_if_missing(path: &Path, contents: &str) -> Result<()> {
    if path.exists() {
        return Ok(());
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }

    fs::write(path, contents).with_context(|| format!("failed to write {}", path.display()))
}

fn run_ref(args: RefArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let workspace = Workspace::discover(&cwd)
        .context("no Cargo workspace found; run this command inside a workspace")?;

    let resolve_project = |project: Option<&str>| -> Result<String> {
        if let Some(name) = project {
            return Ok(name.to_string());
        }
        workspace
            .package_for_dir(&cwd)
            .map(|pkg| pkg.name.to_string())
            .context("could not infer package from current directory; pass --project <name>")
    };

    match args.command {
        RefCommand::Add { target, project } => {
            let from = resolve_project(project.as_deref())?;
            let from_package = workspace
                .package(&from)
                .with_context(|| format!("package {from:?} not found in workspace"))?;
            let target_package = workspace
                .package(&target)
                .with_context(|| format!("package {target:?} not found in workspace"))?;
            let target_name = target_package.name.as_ref();
            let manifest = from_package.manifest_path.as_std_path();

            if workspace.add_reference(&from, &target)? {
                println!("Added reference {from} -> {target}");
            } else {
                println!("{from} already references {target}");
            }

            println!("  Source:     {from}");
            println!("  Target:     {target}");
            println!(
                "  Manifest:   {}",
                workspace_relative_path(&workspace, manifest)
            );
            if let Some(path) = dependency_path(&workspace, &from, target_name)? {
                println!("  Dependency: {target_name} = {{ path = {path:?} }}");
            }
            warn_boundaries(&cwd, &from, target_name);
            Ok(0)
        }
        RefCommand::Remove { target, project } => {
            let from = resolve_project(project.as_deref())?;
            let from_package = workspace
                .package(&from)
                .with_context(|| format!("package {from:?} not found in workspace"))?;
            let manifest = from_package.manifest_path.as_std_path();

            if workspace.remove_reference(&from, &target)? {
                println!("Removed reference {from} -> {target}");
            } else {
                println!("{from} does not reference {target}");
            }

            println!("  Source:     {from}");
            println!("  Target:     {target}");
            println!(
                "  Manifest:   {}",
                workspace_relative_path(&workspace, manifest)
            );
            Ok(0)
        }
        RefCommand::List { project } => {
            let name = resolve_project(project.as_deref())?;
            let package = workspace
                .package(&name)
                .with_context(|| format!("package {name:?} not found in workspace"))?;
            let deps =
                rustnx_core::manifest::list_dependencies(package.manifest_path.as_std_path())?;

            println!("References for {name}:");
            if deps.is_empty() {
                println!("  (none)");
            } else {
                for (dep, path) in deps {
                    match path {
                        Some(path) => println!("  {dep} (path = {path})"),
                        None => println!("  {dep}"),
                    }
                }
            }
            Ok(0)
        }
    }
}

fn workspace_relative_path(workspace: &Workspace, path: &Path) -> String {
    path.strip_prefix(workspace.root())
        .unwrap_or(path)
        .display()
        .to_string()
}

fn dependency_path(workspace: &Workspace, project: &str, target: &str) -> Result<Option<String>> {
    let package = workspace
        .package(project)
        .with_context(|| format!("package {project:?} not found in workspace"))?;
    let dependencies =
        rustnx_core::manifest::list_dependencies(package.manifest_path.as_std_path())?;

    Ok(dependencies
        .into_iter()
        .find(|(name, _)| name == target)
        .and_then(|(_, path)| path))
}

fn find_enclosing_workspace_root(start: &Path) -> Option<PathBuf> {
    start.ancestors().find_map(|dir| {
        let manifest = dir.join("Cargo.toml");
        rustnx_core::manifest::has_workspace_table(&manifest)
            .ok()
            .filter(|has_ws| *has_ws)
            .map(|_| dir.to_path_buf())
    })
}

fn current_dir() -> Result<PathBuf> {
    env::current_dir().context("failed to read the current directory")
}

/// `-p` / `--workspace` arguments, or one `-p` per affected package. `None` when
/// `--affected` finds nothing to do.
fn selection_args(
    cwd: &Path,
    package: Option<&str>,
    workspace: bool,
    affected: bool,
    base: Option<String>,
) -> Result<Option<Vec<String>>> {
    if !affected {
        return Ok(Some(package_args(package, workspace)));
    }
    let result = compute_affected(cwd, base)?;
    if result.packages.is_empty() {
        println!(
            "No packages affected since {} ({} changed files).",
            result.base,
            result.changed_files.len()
        );
        return Ok(None);
    }
    println!(
        "Affected since {}: {}",
        result.base,
        result.package_names().join(", ")
    );
    Ok(Some(
        result
            .package_names()
            .into_iter()
            .flat_map(|name| ["-p".to_string(), name.to_string()])
            .collect(),
    ))
}

fn compute_affected(cwd: &Path, base: Option<String>) -> Result<rustnx_core::Affected> {
    let workspace = Workspace::discover(cwd).context(
        "no Cargo workspace found; run this command inside a Cargo package or workspace",
    )?;
    let options = match base {
        Some(base) => rustnx_core::AffectedOptions::with_base(base),
        None => rustnx_core::AffectedOptions::default(),
    };
    Ok(workspace.affected(&options)?)
}

fn run_affected(args: AffectedArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let result = compute_affected(&cwd, args.base)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(0);
    }
    println!(
        "Base: {} ({} changed files)",
        result.base,
        result.changed_files.len()
    );
    if result.packages.is_empty() {
        println!("No packages affected.");
        return Ok(0);
    }
    for package in &result.packages {
        let reason = match &package.reason {
            rustnx_core::AffectedReason::Changed { files } => {
                format!("{} changed file(s)", files.len())
            }
            rustnx_core::AffectedReason::GlobalFile { file } => {
                format!("workspace file {} changed", file.display())
            }
            rustnx_core::AffectedReason::DependsOn { package } => {
                format!("depends on {package}")
            }
            _ => "affected".to_string(),
        };
        println!("  {}  ({reason})", package.name);
    }
    Ok(0)
}

/// Warns when the reference `from -> target` breaks a boundary rule.
fn warn_boundaries(cwd: &Path, from: &str, target: &str) {
    let Ok(workspace) = Workspace::discover(cwd) else {
        return;
    };
    match workspace.check_boundaries() {
        Ok(violations) => {
            for violation in violations
                .iter()
                .filter(|violation| violation.package == from && violation.dependency == target)
            {
                eprintln!("warning: {violation} (rustnx.toml [boundaries])");
            }
        }
        Err(error) => eprintln!("warning: could not check boundaries: {error}"),
    }
}

fn package_args(package: Option<&str>, workspace: bool) -> Vec<String> {
    let mut args = Vec::new();

    if let Some(package) = package {
        args.push("-p".to_string());
        args.push(package.to_string());
    }

    if workspace {
        args.push("--workspace".to_string());
    }

    args
}

fn run_cargo(subcommand: &str, cwd: &Path, args: Vec<String>) -> Result<i32> {
    let status = Command::new("cargo")
        .arg(subcommand)
        .args(args)
        .current_dir(cwd)
        .status()
        .with_context(|| format!("failed to run `cargo {subcommand}`"))?;

    Ok(status.code().unwrap_or(1))
}

fn resolve_path(cwd: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

fn absolute_path(path: &Path) -> Result<PathBuf> {
    let path = resolve_path(&current_dir()?, path.to_path_buf());
    Ok(path.canonicalize().unwrap_or(path))
}

fn run_db(args: DbArgs) -> Result<i32> {
    let cwd = current_dir()?;

    match args.command {
        DbCommand::Add { name, dir } => {
            let migrations_dir = resolve_path(&cwd, dir);
            let (up_path, down_path) = rustnx_data::scaffold_sql_migration(&migrations_dir, &name)?;
            println!(
                "Created migration:\n  {}\n  {}",
                up_path.display(),
                down_path.display()
            );
            Ok(0)
        }
        DbCommand::Migrate {
            dir,
            connection,
            lock_timeout,
            statement_timeout,
            ddl_lock_timeout,
            lock_key,
            dry_run,
            allow_out_of_order,
            allow_missing_applied,
            no_verify_checksums,
        } => {
            let migrations_dir = resolve_path(&cwd, dir);
            let conn = resolve_connection_string(&cwd, connection)?;
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let pool =
                    rustnx_data::DbPool::connect(&rustnx_data::DbContextOptions::new(conn)).await?;
                let mut migrator = rustnx_data::Migrator::from_dir(pool, &migrations_dir)?;
                migrator = configure_migrator_options(
                    migrator,
                    lock_timeout,
                    statement_timeout,
                    ddl_lock_timeout,
                    lock_key,
                )
                .with_allow_out_of_order(allow_out_of_order)
                .with_allow_missing_applied(allow_missing_applied)
                .with_verify_checksums(!no_verify_checksums);

                if dry_run {
                    let pending = migrator.plan_migrate().await?;
                    if pending.is_empty() {
                        println!("Database is up to date (dry-run).");
                    } else {
                        for id in pending {
                            println!("Would apply migration {id}");
                        }
                    }
                } else {
                    let applied = migrator.migrate().await?;
                    if applied.is_empty() {
                        println!("Database is up to date.");
                    } else {
                        for id in applied {
                            println!("Applied migration {id}");
                        }
                    }
                }
                Ok::<_, anyhow::Error>(0)
            })
        }
        DbCommand::Rollback {
            dir,
            connection,
            steps,
            lock_timeout,
            statement_timeout,
            ddl_lock_timeout,
            lock_key,
        } => {
            let migrations_dir = resolve_path(&cwd, dir);
            let conn = resolve_connection_string(&cwd, connection)?;
            if steps == 0 {
                println!("No migrations rolled back (steps = 0).");
                return Ok(0);
            }
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let pool =
                    rustnx_data::DbPool::connect(&rustnx_data::DbContextOptions::new(conn)).await?;
                let migrator = configure_migrator_options(
                    rustnx_data::Migrator::from_dir(pool, &migrations_dir)?,
                    lock_timeout,
                    statement_timeout,
                    ddl_lock_timeout,
                    lock_key,
                );
                let mut rolled_back_count = 0usize;
                for _ in 0..steps {
                    match migrator.rollback_last().await? {
                        Some(id) => {
                            println!("Rolled back migration {id}");
                            rolled_back_count += 1;
                        }
                        None => break,
                    }
                }
                if rolled_back_count == 0 {
                    println!("No applied migrations to roll back.");
                }
                Ok::<_, anyhow::Error>(0)
            })
        }
        DbCommand::Status { dir, connection } => {
            let migrations_dir = resolve_path(&cwd, dir);
            let conn = resolve_connection_string(&cwd, connection)?;
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let pool =
                    rustnx_data::DbPool::connect(&rustnx_data::DbContextOptions::new(conn)).await?;
                let migrator = rustnx_data::Migrator::from_dir(pool, &migrations_dir)?;
                let statuses = migrator.status_detailed().await?;
                if statuses.is_empty() {
                    println!("No migrations found in {}.", migrations_dir.display());
                } else {
                    for entry in statuses {
                        let label = match entry.state {
                            rustnx_data::MigrationState::Applied => "applied",
                            rustnx_data::MigrationState::Pending => "pending",
                            rustnx_data::MigrationState::ChecksumMismatch => "checksum mismatch",
                            rustnx_data::MigrationState::Missing => "missing",
                        };
                        println!("  [{label}] {}", entry.id);
                    }
                }
                Ok::<_, anyhow::Error>(0)
            })
        }
    }
}

fn configure_migrator_options(
    mut migrator: rustnx_data::Migrator,
    lock_timeout_secs: u64,
    statement_timeout_secs: Option<u64>,
    ddl_lock_timeout_secs: Option<u64>,
    lock_key: Option<String>,
) -> rustnx_data::Migrator {
    migrator = migrator.with_lock_timeout(std::time::Duration::from_secs(lock_timeout_secs));
    if let Some(secs) = statement_timeout_secs {
        migrator = migrator.with_statement_timeout(std::time::Duration::from_secs(secs));
    }
    if let Some(secs) = ddl_lock_timeout_secs {
        migrator = migrator.with_ddl_lock_timeout(std::time::Duration::from_secs(secs));
    }
    if let Some(key) = lock_key {
        migrator = migrator.with_lock_key(key);
    }
    migrator
}

fn resolve_connection_string(cwd: &Path, explicit: Option<String>) -> Result<String> {
    if let Some(conn) = explicit {
        return Ok(conn);
    }

    let builder = rustnx_hosting::HostApplicationBuilder::with_settings(|settings| {
        settings.content_root_path = Some(cwd.to_path_buf());
    });

    builder
        .configuration
        .get_string("Database:ConnectionString")
        .or_else(|| builder.configuration.get_string("ConnectionStrings:Default"))
        .context("no database connection string found; pass --connection <url> or set Database:ConnectionString in appsettings.json")
}
