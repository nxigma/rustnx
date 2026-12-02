use std::fs;
use std::process::Command;

use tempfile::tempdir;

fn tsnx() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tsnx"))
}

#[test]
fn new_console_creates_standalone_project() {
    let temp = tempdir().unwrap();

    let output = tsnx()
        .current_dir(temp.path())
        .args(["new", "console", "hello"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(temp.path().join("hello/Cargo.toml").is_file());
    assert!(temp.path().join("hello/src/main.rs").is_file());
}

#[test]
fn new_library_registers_workspace_member() {
    let temp = tempdir().unwrap();
    let root = temp.path();

    let existing = root.join("apps/existing");
    fs::create_dir_all(existing.join("src")).unwrap();
    fs::write(
        existing.join("Cargo.toml"),
        "[package]\nname = \"existing\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(existing.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"apps/existing\"]\nresolver = \"3\"\n",
    )
    .unwrap();

    let output = tsnx()
        .current_dir(root)
        .args(["new", "library", "domain"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join("domain/Cargo.toml").is_file());

    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(manifest.contains("domain"));
}

#[test]
fn graph_json_contains_packages_and_order() {
    let temp = tempdir().unwrap();
    let root = temp.path();

    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"core\", \"app\"]\nresolver = \"3\"\n",
    )
    .unwrap();

    fs::create_dir_all(root.join("core/src")).unwrap();
    fs::write(
        root.join("core/Cargo.toml"),
        "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(root.join("core/src/lib.rs"), "pub fn value() -> u8 { 1 }\n").unwrap();

    fs::create_dir_all(root.join("app/src")).unwrap();
    fs::write(
        root.join("app/Cargo.toml"),
        "[package]\nname = \"demo-app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
    )
    .unwrap();
    fs::write(
        root.join("app/src/main.rs"),
        "fn main() { println!(\"{}\", demo_core::value()); }\n",
    )
    .unwrap();

    let output = tsnx()
        .current_dir(root)
        .args(["graph", "--json"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        json["packages"],
        serde_json::json!(["demo-app", "demo-core"])
    );
    assert_eq!(
        json["build_order"],
        serde_json::json!(["demo-core", "demo-app"])
    );
}

#[test]
fn new_with_relative_path_registers_workspace_member() {
    let temp = tempdir().unwrap();
    let root = temp.path();

    let existing = root.join("apps/existing");
    fs::create_dir_all(existing.join("src")).unwrap();
    fs::write(
        existing.join("Cargo.toml"),
        "[package]\nname = \"existing\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(existing.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"apps/existing\"]\nresolver = \"3\"\n",
    )
    .unwrap();

    let output = tsnx()
        .current_dir(root)
        .args(["new", "library", "domain", "--path", "apps/domain"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(root.join("apps/domain/Cargo.toml").is_file());

    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(manifest.contains("apps/domain"));
}

#[test]
fn workspace_init_and_ref_workflow() {
    let temp = tempdir().unwrap();
    let root = temp.path();

    let init_out = tsnx()
        .current_dir(root)
        .args(["workspace", "init"])
        .output()
        .unwrap();
    assert!(
        init_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    assert!(
        tsnx()
            .current_dir(root)
            .args(["new", "library", "domain", "--path", "crates/domain"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        tsnx()
            .current_dir(root)
            .args(["new", "console", "api", "--path", "apps/api"])
            .output()
            .unwrap()
            .status
            .success()
    );

    let add_ref = tsnx()
        .current_dir(root)
        .args(["ref", "add", "domain", "--project", "api"])
        .output()
        .unwrap();
    assert!(
        add_ref.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&add_ref.stderr)
    );

    let list_ref = tsnx()
        .current_dir(root)
        .args(["ref", "list", "api"])
        .output()
        .unwrap();
    assert!(list_ref.status.success());
    let stdout = String::from_utf8_lossy(&list_ref.stdout);
    assert!(stdout.contains("domain"));

    let remove_ref = tsnx()
        .current_dir(root)
        .args(["ref", "remove", "domain", "--project", "api"])
        .output()
        .unwrap();
    assert!(remove_ref.status.success());
}

#[test]
fn check_restore_and_watch_commands_parse_and_check_runs() {
    let temp = tempdir().unwrap();

    assert!(
        tsnx()
            .current_dir(temp.path())
            .args(["new", "console", "hello"])
            .output()
            .unwrap()
            .status
            .success()
    );

    let check_out = tsnx()
        .current_dir(temp.path().join("hello"))
        .args(["check"])
        .output()
        .unwrap();
    assert!(
        check_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );

    for cmd in ["restore", "watch"] {
        let help = tsnx().args([cmd, "--help"]).output().unwrap();
        assert!(help.status.success(), "{cmd} --help failed");
    }
}
