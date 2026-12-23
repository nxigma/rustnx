use std::fs;
use std::path::Path;

use rustnx_core::boundaries::check_workspace;
use rustnx_core::{BoundaryError, Workspace};
use tempfile::{TempDir, tempdir};

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn package(root: &Path, dir: &str, name: &str, deps: &str, dev_deps: &str) {
    write(
        &root.join(dir).join("Cargo.toml"),
        &format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{deps}\n[dev-dependencies]\n{dev_deps}"
        ),
    );
    write(&root.join(dir).join("src/lib.rs"), "\n");
}

/// `apps/api` -> `crates/domain` -> `crates/shared`; `crates/domain` also uses the
/// external crate `fake-sqlx` (a path dependency outside the workspace) and dev-depends on
/// `crates/testkit`.
fn workspace(rules: &str) -> TempDir {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"apps/*\", \"crates/*\"]\nexclude = [\"vendor/fake-sqlx\"]\n",
    );
    package(root, "crates/shared", "shared", "", "");
    package(root, "crates/testkit", "testkit", "", "");
    package(
        root,
        "crates/domain",
        "domain",
        "shared = { path = \"../shared\" }\nfake-sqlx = { path = \"../../vendor/fake-sqlx\" }\n",
        "testkit = { path = \"../testkit\" }\n",
    );
    package(
        root,
        "apps/api",
        "api",
        "domain = { path = \"../../crates/domain\" }\n",
        "",
    );
    package(root, "vendor/fake-sqlx", "fake-sqlx", "", "");
    write(&root.join("rustnx.toml"), rules);
    dir
}

fn violations(root: &Path) -> Vec<String> {
    Workspace::discover(root)
        .unwrap()
        .check_boundaries()
        .unwrap()
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn allowed_dependencies_pass() {
    let dir = workspace(
        "[boundaries]\n\"crates/domain\" = [\"crates/shared\"]\n\"apps/*\" = [\"crates/*\"]\n",
    );
    assert!(violations(dir.path()).is_empty());
    check_workspace(dir.path()).unwrap();
}

#[test]
fn forbidden_workspace_dependency_is_reported() {
    let dir = workspace("[boundaries]\n\"crates/domain\" = []\n");
    assert_eq!(
        violations(dir.path()),
        ["domain -> shared: not allowed by \"crates/domain\""]
    );
}

#[test]
fn denied_external_crates_are_reported() {
    let dir = workspace(
        "[boundaries.\"crates/domain\"]\nallow = [\"crates/shared\"]\ndeny-external = [\"fake-*\"]\n",
    );
    assert_eq!(
        violations(dir.path()),
        ["domain -> fake-sqlx: external crate denied by \"crates/domain\""]
    );
    let error = check_workspace(dir.path()).unwrap_err();
    assert!(matches!(&error, BoundaryError::Violations(v) if v.len() == 1));
    // `unwrap()` in a test shows the readable list.
    assert_eq!(
        format!("{error:?}"),
        "1 boundary violation(s):\n  domain -> fake-sqlx: external crate denied by \"crates/domain\""
    );
}

#[test]
fn dev_dependencies_are_checked_only_when_enabled() {
    let rules = "[boundaries]\n\"crates/domain\" = [\"crates/shared\"]\n";
    let dir = workspace(rules);
    assert!(violations(dir.path()).is_empty());

    let dir = workspace(&format!(
        "{rules}\n[boundaries.options]\ncheck-dev = true\n"
    ));
    assert_eq!(
        violations(dir.path()),
        ["domain -> testkit (dev-dependency): not allowed by \"crates/domain\""]
    );
}

#[test]
fn unrestricted_packages_and_no_rules() {
    // Only `apps/*` is restricted; domain's dependencies are not checked.
    let dir = workspace("[boundaries]\n\"apps/*\" = [\"crates/domain\"]\n");
    assert!(violations(dir.path()).is_empty());

    let dir = workspace("[workspace]\nname = \"demo\"\n");
    assert!(violations(dir.path()).is_empty());
    let error = check_workspace(dir.path()).unwrap_err();
    assert!(matches!(&error, BoundaryError::Config(m) if m.contains("no [boundaries] rules")));
}

#[test]
fn configuration_mistakes_are_errors() {
    for (rules, expected) in [
        (
            "[boundaries]\n\"crates/domian\" = []\n",
            "rule \"crates/domian\" matches no workspace package",
        ),
        (
            "[boundaries]\n\"crates/domain\" = [\"crates/shraed\"]\n",
            "\"crates/shraed\" in rule \"crates/domain\" matches no workspace package",
        ),
        (
            "[boundaries.\"crates/domain\"]\nalow = []\n",
            "unknown key `alow`",
        ),
        (
            "[boundaries.options]\ncheck-devs = true\n",
            "unknown option `boundaries.options.check-devs`",
        ),
        ("[boundaries]\n\"crates/domain\" = 3\n", "must be a list"),
    ] {
        let dir = workspace(rules);
        let error = Workspace::discover(dir.path())
            .unwrap()
            .check_boundaries()
            .unwrap_err();
        assert!(
            matches!(&error, BoundaryError::Config(m) if m.contains(expected)),
            "{rules}: {error}"
        );
    }
}
