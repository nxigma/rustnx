use std::fs;
use std::path::Path;
use std::process::Command;

use rustnx_core::{AffectedError, AffectedOptions, AffectedReason, Workspace};
use tempfile::{TempDir, tempdir};

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?}");
}

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn package(root: &Path, name: &str, deps: &str, dev_deps: &str) {
    write(
        &root.join(format!("crates/{name}/Cargo.toml")),
        &format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{deps}\n[dev-dependencies]\n{dev_deps}"
        ),
    );
    write(&root.join(format!("crates/{name}/src/lib.rs")), "\n");
}

/// `core` <- `domain` <- `api`; `tools` dev-depends on `core`; `docs-site` is independent.
/// The base commit is the branch `base`.
fn workspace() -> TempDir {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n",
    );
    package(root, "core", "", "");
    package(root, "domain", "core = { path = \"../core\" }\n", "");
    package(root, "api", "domain = { path = \"../domain\" }\n", "");
    package(root, "tools", "", "core = { path = \"../core\" }\n");
    package(root, "docs-site", "", "");
    write(&root.join("README.md"), "# demo\n");
    // Creates Cargo.lock before the base commit.
    Workspace::discover(root).unwrap();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    git(root, &["branch", "base"]);
    dir
}

fn affected(root: &Path) -> Vec<String> {
    Workspace::discover(root)
        .unwrap()
        .affected(&AffectedOptions::with_base("base"))
        .unwrap()
        .package_names()
        .into_iter()
        .map(str::to_string)
        .collect()
}

#[test]
fn leaf_change_affects_only_the_leaf() {
    let dir = workspace();
    write(&dir.path().join("crates/api/src/lib.rs"), "pub fn x() {}\n");
    assert_eq!(affected(dir.path()), ["api"]);
}

#[test]
fn shared_change_affects_dependents_including_dev_dependencies() {
    let dir = workspace();
    let root = dir.path();
    write(&root.join("crates/core/src/lib.rs"), "pub fn x() {}\n");
    git(root, &["commit", "-q", "-am", "change core"]);

    assert_eq!(affected(root), ["api", "core", "domain", "tools"]);

    let result = Workspace::discover(root)
        .unwrap()
        .affected(&AffectedOptions::with_base("base"))
        .unwrap();
    let reason = |name: &str| {
        result
            .packages
            .iter()
            .find(|package| package.name == name)
            .map(|package| package.reason.clone())
    };
    assert_eq!(
        reason("core"),
        Some(AffectedReason::Changed {
            files: vec!["crates/core/src/lib.rs".into()]
        })
    );
    assert_eq!(
        reason("api"),
        Some(AffectedReason::DependsOn {
            package: "domain".to_string()
        })
    );
}

#[test]
fn untracked_and_staged_files_count() {
    let dir = workspace();
    let root = dir.path();
    write(&root.join("crates/docs-site/src/new.rs"), "\n");
    write(&root.join("crates/domain/src/lib.rs"), "pub fn x() {}\n");
    git(root, &["add", "crates/domain/src/lib.rs"]);
    assert_eq!(affected(root), ["api", "docs-site", "domain"]);
}

#[test]
fn global_files_affect_everything_and_docs_affect_nothing() {
    let dir = workspace();
    let root = dir.path();
    write(&root.join("README.md"), "# changed\n");
    assert!(affected(root).is_empty());

    write(
        &root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n# edited\n",
    );
    assert_eq!(
        affected(root),
        ["api", "core", "docs-site", "domain", "tools"]
    );
}

#[test]
fn rustnx_toml_configures_base_and_global_globs() {
    let dir = workspace();
    let root = dir.path();
    write(
        &root.join("rustnx.toml"),
        "[affected]\nbase = \"base\"\nglobal = [\"shared/**\"]\n",
    );
    git(root, &["add", "rustnx.toml"]);
    git(root, &["commit", "-q", "-m", "config"]);
    git(root, &["branch", "-f", "base"]);

    write(&root.join("shared/schema.sql"), "-- x\n");
    let result = Workspace::discover(root)
        .unwrap()
        .affected(&AffectedOptions::default())
        .unwrap();
    assert_eq!(result.base, "base");
    assert_eq!(result.packages.len(), 5);

    write(&root.join("rustnx.toml"), "[affected]\nbse = \"x\"\n");
    let error = Workspace::discover(root)
        .unwrap()
        .affected(&AffectedOptions::default())
        .unwrap_err();
    assert!(matches!(error, AffectedError::Config(m) if m.contains("affected.bse")));
}

#[test]
fn default_base_follows_the_default_branch_of_the_remote() {
    let dir = workspace();
    let root = dir.path();
    let base = || {
        Workspace::discover(root)
            .unwrap()
            .affected(&AffectedOptions::default())
            .unwrap()
            .base
    };

    git(root, &["update-ref", "refs/remotes/origin/develop", "HEAD"]);
    assert_eq!(base(), "origin/develop");
    git(root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    assert_eq!(base(), "origin/main");

    let head = "refs/remotes/origin/HEAD";
    git(root, &["symbolic-ref", head, "refs/remotes/origin/develop"]);
    assert_eq!(base(), "origin/develop");
    // A stale `origin/HEAD`, whose branch was deleted, is skipped.
    git(root, &["symbolic-ref", head, "refs/remotes/origin/gone"]);
    assert_eq!(base(), "origin/main");
}

#[test]
fn unknown_base_is_an_error() {
    let dir = workspace();
    let error = Workspace::discover(dir.path())
        .unwrap()
        .affected(&AffectedOptions::default())
        .unwrap_err();
    assert!(
        matches!(&error, AffectedError::UnknownBase(base) if base == "origin/main"),
        "{error}"
    );
    assert!(error.to_string().contains("--base"));
}
