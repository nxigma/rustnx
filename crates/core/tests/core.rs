use std::fs;

use rustnx_core::manifest::{
    AddMemberResult, RemoveMemberResult, add_workspace_member, init_workspace,
    remove_workspace_member,
};
use rustnx_core::{CreateProjectOptions, ProjectTemplate, Workspace, create_project};
use tempfile::tempdir;

#[test]
fn creates_console_project() {
    let temp = tempdir().unwrap();
    let target = temp.path().join("hello");

    let created = create_project(CreateProjectOptions::new(
        "hello",
        ProjectTemplate::Console,
        target.clone(),
    ))
    .unwrap();

    assert_eq!(created, target);
    assert!(target.join("Cargo.toml").is_file());
    assert!(target.join("src/main.rs").is_file());
    assert!(
        fs::read_to_string(target.join("src/main.rs"))
            .unwrap()
            .contains("Hello from hello!")
    );
}

#[test]
fn creates_library_project() {
    let temp = tempdir().unwrap();
    let target = temp.path().join("domain");

    create_project(CreateProjectOptions::new(
        "domain",
        ProjectTemplate::Library,
        target.clone(),
    ))
    .unwrap();

    assert!(target.join("Cargo.toml").is_file());
    assert!(target.join("src/lib.rs").is_file());
    assert!(
        fs::read_to_string(target.join("src/lib.rs"))
            .unwrap()
            .contains("greet")
    );
}

#[test]
fn creates_webapi_project() {
    let temp = tempdir().unwrap();
    let target = temp.path().join("orders-api");

    create_project(CreateProjectOptions::new(
        "orders-api",
        ProjectTemplate::WebApi,
        target.clone(),
    ))
    .unwrap();

    let manifest = fs::read_to_string(target.join("Cargo.toml")).unwrap();
    assert!(manifest.contains("rustnx = { version ="));
    assert!(manifest.contains("features = [\"web\"]"));
    assert!(target.join("appsettings.json").is_file());

    let main_rs = fs::read_to_string(target.join("src/main.rs")).unwrap();
    assert!(main_rs.contains("use rustnx::web::{Results, WebApplication};"));
    assert!(main_rs.contains("WebApplication::builder_with_args"));
    assert!(main_rs.contains("Hello from orders-api!"));
}

#[test]
fn rejects_non_empty_target() {
    let temp = tempdir().unwrap();
    let target = temp.path().join("existing");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("file.txt"), "hello").unwrap();

    let error = create_project(CreateProjectOptions::new(
        "existing",
        ProjectTemplate::Console,
        target,
    ))
    .unwrap_err();

    assert!(error.to_string().contains("already exists"));
}

#[test]
fn adds_workspace_member() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = []\nresolver = \"3\"\n",
    )
    .unwrap();

    let member = root.join("apps/api");
    fs::create_dir_all(member.join("src")).unwrap();
    fs::write(
        member.join("Cargo.toml"),
        "[package]\nname = \"api\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(member.join("src/main.rs"), "fn main() {}\n").unwrap();

    let result = add_workspace_member(root, &member).unwrap();
    assert_eq!(result, AddMemberResult::Added("apps/api".to_string()));

    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(manifest.contains("apps/api"));
}

#[test]
fn skips_member_covered_by_glob() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"apps/*\"]\nresolver = \"3\"\n",
    )
    .unwrap();

    let member = root.join("apps/api");
    fs::create_dir_all(&member).unwrap();

    let result = add_workspace_member(root, &member).unwrap();
    assert_eq!(result, AddMemberResult::CoveredByGlob("apps/*".to_string()));
}

#[test]
fn builds_workspace_dependency_graph_in_order() {
    let temp = tempdir().unwrap();
    let root = temp.path();

    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/core\", \"apps/cli\"]\nresolver = \"3\"\n",
    )
    .unwrap();

    let core = root.join("crates/core");
    fs::create_dir_all(core.join("src")).unwrap();
    fs::write(
        core.join("Cargo.toml"),
        "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(core.join("src/lib.rs"), "pub fn value() -> u8 { 1 }\n").unwrap();

    let cli = root.join("apps/cli");
    fs::create_dir_all(cli.join("src")).unwrap();
    fs::write(
        cli.join("Cargo.toml"),
        "[package]\nname = \"demo-cli\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\ndemo-core = { path = \"../../crates/core\" }\n",
    )
    .unwrap();
    fs::write(
        cli.join("src/main.rs"),
        "fn main() { println!(\"{}\", demo_core::value()); }\n",
    )
    .unwrap();

    let workspace = Workspace::discover(root).unwrap();
    assert!(workspace.is_workspace());

    let graph = workspace.graph().unwrap();
    assert_eq!(graph.build_order().unwrap(), ["demo-core", "demo-cli"]);
    assert_eq!(
        graph.edges(),
        [("demo-cli".to_string(), "demo-core".to_string())]
    );
    assert_eq!(graph.dependencies("demo-cli"), ["demo-core"]);
    assert_eq!(graph.dependents("demo-core"), ["demo-cli"]);
}

#[test]
fn init_and_remove_workspace_member() {
    let temp = tempdir().unwrap();
    let root = temp.path();

    let manifest = init_workspace(root, &["crates/*".to_string()]).unwrap();
    assert!(manifest.is_file());

    let api = root.join("apps/api");
    fs::create_dir_all(api.join("src")).unwrap();
    fs::write(
        api.join("Cargo.toml"),
        "[package]\nname = \"api\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(api.join("src/main.rs"), "fn main() {}\n").unwrap();

    assert_eq!(
        add_workspace_member(root, &api).unwrap(),
        AddMemberResult::Added("apps/api".to_string())
    );
    assert_eq!(
        remove_workspace_member(root, &api).unwrap(),
        RemoveMemberResult::Removed("apps/api".to_string())
    );
    assert_eq!(
        remove_workspace_member(root, &api).unwrap(),
        RemoveMemberResult::NotPresent("apps/api".to_string())
    );
}

#[test]
fn add_remove_and_cycle_check_references() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    init_workspace(root, &["crates/domain".to_string(), "apps/api".to_string()]).unwrap();

    create_project(CreateProjectOptions::new(
        "domain",
        ProjectTemplate::Library,
        root.join("crates/domain"),
    ))
    .unwrap();
    create_project(CreateProjectOptions::new(
        "api",
        ProjectTemplate::Console,
        root.join("apps/api"),
    ))
    .unwrap();

    let workspace = Workspace::discover(root).unwrap();
    assert!(workspace.add_reference("api", "domain").unwrap());
    assert!(!workspace.add_reference("api", "domain").unwrap());

    let reloaded = Workspace::discover(root).unwrap();
    let err = reloaded.add_reference("domain", "api").unwrap_err();
    assert!(err.to_string().contains("cycle"));

    assert!(reloaded.remove_reference("api", "domain").unwrap());
    assert!(!reloaded.remove_reference("api", "domain").unwrap());
}

#[test]
fn lean_dev_profile_adds_missing_settings_and_keeps_existing_ones() {
    use rustnx_core::manifest::{ProfileSetting, apply_lean_dev_profile};
    use toml_edit::DocumentMut;

    let mut document: DocumentMut = "[workspace]\nmembers = []\n".parse().unwrap();
    let changes = apply_lean_dev_profile(&mut document);
    assert!(changes.iter().all(|c| c.setting == ProfileSetting::Added));
    assert_eq!(
        document.to_string(),
        "[workspace]\nmembers = []\n\n[profile.dev]\ndebug = \"line-tables-only\"\n\n[profile.dev.package.\"*\"]\ndebug = false\n"
    );
    assert_eq!(changes[1].key, "profile.dev.package.\"*\".debug");

    let again = apply_lean_dev_profile(&mut document);
    assert!(
        again
            .iter()
            .all(|c| c.setting == ProfileSetting::AlreadySet)
    );

    let mut custom: DocumentMut = "[profile.dev]\ndebug = true\nopt-level = 1\n"
        .parse()
        .unwrap();
    let changes = apply_lean_dev_profile(&mut custom);
    assert_eq!(
        changes[0].setting,
        ProfileSetting::Kept {
            existing: "true".into()
        }
    );
    assert_eq!(changes[1].setting, ProfileSetting::Added);
    assert!(
        custom
            .to_string()
            .starts_with("[profile.dev]\ndebug = true\nopt-level = 1\n")
    );
}
