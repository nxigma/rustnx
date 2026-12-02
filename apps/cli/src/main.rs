use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use tsnx_core::{CreateProjectOptions, ProjectTemplate, Workspace, create_project};

#[derive(Debug, Parser)]
#[command(
    name = "tsnx",
    version,
    about = "TSNX CLI - Rust workspace and application tooling"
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
    /// Print the workspace dependency graph
    Graph(GraphArgs),
    /// Manage the Cargo workspace
    Workspace(WorkspaceArgs),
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
    /// List workspace packages
    List,
    /// Add a package directory to the workspace
    Add {
        /// Path to the package directory
        path: PathBuf,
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
        Commands::Graph(args) => run_graph(args),
        Commands::Workspace(args) => run_workspace(args),
    }
}

fn run_new(args: NewArgs) -> Result<i32> {
    let cwd = env::current_dir().context("failed to read the current directory")?;
    let template: ProjectTemplate = args.template.parse()?;
    let target_dir = match args.path {
        Some(path) => resolve_path(&cwd, path),
        None => cwd.join(&args.name),
    };

    let workspace_root = Workspace::discover(&cwd)
        .ok()
        .filter(Workspace::is_workspace)
        .map(|workspace| workspace.root().to_path_buf());

    let created = create_project(CreateProjectOptions {
        name: args.name.clone(),
        template,
        target_dir,
        workspace_root: workspace_root.clone(),
    })?;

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
    let mut cargo_args = package_args(args.package.as_deref(), args.workspace);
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
    let mut cargo_args = package_args(args.package.as_deref(), args.workspace);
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

    println!(
        "Workspace: {} ({})",
        workspace.name(),
        workspace.root().display()
    );

    println!("\nBuild order:");
    for (index, name) in build_order.iter().enumerate() {
        let path = graph
            .path(name)
            .map(|path| format!(" ({})", path.display()))
            .unwrap_or_default();
        println!("  {}. {name}{path}", index + 1);
    }

    println!("\nDependencies:");
    let edges = graph.edges();
    if edges.is_empty() {
        println!("  (none)");
    } else {
        for (from, to) in edges {
            println!("  {from} -> {to}");
        }
    }

    Ok(0)
}

fn run_workspace(args: WorkspaceArgs) -> Result<i32> {
    let cwd = current_dir()?;
    let workspace = Workspace::discover(&cwd)
        .context("no Cargo workspace found; run this command inside a workspace")?;

    match args.command {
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
            let result = tsnx_core::manifest::add_workspace_member(workspace.root(), &member)?;

            match result {
                tsnx_core::manifest::AddMemberResult::Added(member) => {
                    println!("Added {member} to the workspace.");
                }
                tsnx_core::manifest::AddMemberResult::AlreadyPresent(member) => {
                    println!("{member} is already a workspace member.");
                }
                tsnx_core::manifest::AddMemberResult::CoveredByGlob(pattern) => {
                    println!(
                        "{} is already covered by the workspace member pattern {pattern}.",
                        member.display()
                    );
                }
            }

            Ok(0)
        }
    }
}

fn current_dir() -> Result<PathBuf> {
    env::current_dir().context("failed to read the current directory")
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
