use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::tempdir;

fn rustnx() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rustnx"))
}

#[test]
fn new_console_creates_standalone_project() {
    let temp = tempdir().unwrap();

    let output = rustnx()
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

    let output = rustnx()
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

    let output = rustnx()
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

    let output = rustnx().current_dir(root).arg("graph").output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Workspace Project Graph: \""));
    assert!(stdout.contains("Topological Build Order (DAG):"));
    assert!(stdout.contains("1. demo-core (library)"));
    assert!(stdout.contains("2. demo-app (console)"));
    assert!(stdout.contains("Dependency Details:"));
    assert!(stdout.contains("Project: demo-app"));
    assert!(stdout.contains("Dependencies: demo-core"));
    assert!(stdout.contains("Dependents:   (none)"));
    assert!(stdout.contains("Project: demo-core"));
    assert!(stdout.contains("Dependents:   demo-app"));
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

    let output = rustnx()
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
fn workspace_init_skill_links_to_the_docs_of_its_version() {
    let temp = tempdir().unwrap();
    let output = rustnx()
        .current_dir(temp.path())
        .args(["workspace", "init"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let skill = fs::read_to_string(temp.path().join(".agents/skills/rustnx/SKILL.md")).unwrap();

    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tag = concat!("/v", env!("CARGO_PKG_VERSION"), "/");
    let links: Vec<&str> = skill
        .split_whitespace()
        .filter(|word| word.starts_with("https://"))
        .collect();
    assert!(!links.is_empty());
    for link in links {
        let (_, path) = link.split_once(tag).expect(link);
        assert!(repository.join(path).exists(), "broken link: {link}");
    }
}

#[test]
fn workspace_init_and_ref_workflow() {
    let temp = tempdir().unwrap();
    let root = temp.path();

    let init_out = rustnx()
        .current_dir(root)
        .args(["workspace", "init"])
        .output()
        .unwrap();
    assert!(
        init_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let init_stdout = String::from_utf8_lossy(&init_out.stdout);
    assert!(init_stdout.contains("Initialized RustNX workspace:"));
    assert!(init_stdout.contains("✓ Cargo.toml"));
    assert!(init_stdout.contains("✓ rustnx.toml"));
    assert!(init_stdout.contains("✓ AGENTS.md & .agents/skills/rustnx/SKILL.md"));
    assert!(init_stdout.contains("✓ rust-toolchain.toml & .gitignore"));
    assert!(init_stdout.contains("✓ apps/ & crates/ directories"));

    for path in [
        "rustnx.toml",
        "AGENTS.md",
        ".agents/skills/rustnx/SKILL.md",
        "rust-toolchain.toml",
        ".gitignore",
        "apps",
        "crates",
    ] {
        assert!(root.join(path).exists(), "missing {path}");
    }

    assert!(
        rustnx()
            .current_dir(root)
            .args(["new", "library", "domain", "--path", "crates/domain"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        rustnx()
            .current_dir(root)
            .args(["new", "console", "api", "--path", "apps/api"])
            .output()
            .unwrap()
            .status
            .success()
    );

    let add_ref = rustnx()
        .current_dir(root)
        .args(["ref", "add", "domain", "--project", "api"])
        .output()
        .unwrap();
    assert!(
        add_ref.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&add_ref.stderr)
    );
    let add_stdout = String::from_utf8_lossy(&add_ref.stdout);
    assert!(add_stdout.contains("Added reference api -> domain"));
    assert!(add_stdout.contains("Source:     api"));
    assert!(add_stdout.contains("Target:     domain"));
    assert!(add_stdout.contains("Manifest:   apps/api/Cargo.toml"));
    assert!(add_stdout.contains("Dependency: domain = { path = \"../../crates/domain\" }"));

    let list_ref = rustnx()
        .current_dir(root)
        .args(["ref", "list", "api"])
        .output()
        .unwrap();
    assert!(list_ref.status.success());
    let stdout = String::from_utf8_lossy(&list_ref.stdout);
    assert!(stdout.contains("domain"));

    let remove_ref = rustnx()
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
        rustnx()
            .current_dir(temp.path())
            .args(["new", "console", "hello"])
            .output()
            .unwrap()
            .status
            .success()
    );

    let check_out = rustnx()
        .current_dir(temp.path().join("hello"))
        .args(["check"])
        .output()
        .unwrap();
    assert!(
        check_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );

    for cmd in ["restore", "watch", "db"] {
        let help = rustnx().args([cmd, "--help"]).output().unwrap();
        assert!(help.status.success(), "{cmd} --help failed");
    }
}

#[test]
fn db_add_status_migrate_and_rollback_workflow() {
    let temp = tempdir().unwrap();
    let root = temp.path();

    let db_path = root.join("app.db");
    let conn_url = format!("sqlite://{}?mode=rwc", db_path.display());
    fs::write(
        root.join("appsettings.json"),
        format!(r#"{{"Database":{{"ConnectionString":"{conn_url}"}}}}"#),
    )
    .unwrap();

    let add_out = rustnx()
        .current_dir(root)
        .args(["db", "add", "create_items"])
        .output()
        .unwrap();
    assert!(
        add_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );

    let up_file = fs::read_dir(root.join("migrations"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with(".up.sql"))
        .unwrap();
    let down_file = fs::read_dir(root.join("migrations"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with(".down.sql"))
        .unwrap();

    fs::write(
        &up_file,
        "CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT NOT NULL);",
    )
    .unwrap();
    fs::write(&down_file, "DROP TABLE items;").unwrap();

    let status_before = rustnx()
        .current_dir(root)
        .args(["db", "status"])
        .output()
        .unwrap();
    assert!(status_before.status.success());
    assert!(String::from_utf8_lossy(&status_before.stdout).contains("[pending]"));

    let migrate_out = rustnx()
        .current_dir(root)
        .args(["db", "migrate"])
        .output()
        .unwrap();
    assert!(
        migrate_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&migrate_out.stderr)
    );
    assert!(String::from_utf8_lossy(&migrate_out.stdout).contains("Applied migration"));

    let status_after = rustnx()
        .current_dir(root)
        .args(["db", "status"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&status_after.stdout).contains("[applied]"));

    let rollback_out = rustnx()
        .current_dir(root)
        .args(["db", "rollback"])
        .output()
        .unwrap();
    assert!(rollback_out.status.success());
    assert!(String::from_utf8_lossy(&rollback_out.stdout).contains("Rolled back migration"));
}

#[test]
fn db_migrate_dry_run_status_diagnostics_and_multi_step_rollback() {
    let temp = tempdir().unwrap();
    let root = temp.path();

    let db_path = root.join("cli_hardening.db");
    let conn_url = format!("sqlite://{}?mode=rwc", db_path.display());
    fs::write(
        root.join("appsettings.json"),
        format!(r#"{{"Database":{{"ConnectionString":"{conn_url}"}}}}"#),
    )
    .unwrap();

    let mig_dir = root.join("migrations");
    fs::create_dir_all(&mig_dir).unwrap();
    let first_up_orig = "CREATE TABLE first_t (id INTEGER PRIMARY KEY);";
    let first_down_orig = "DROP TABLE first_t;";
    let second_up_orig = "CREATE TABLE second_t (id INTEGER PRIMARY KEY);";
    let second_down_orig = "DROP TABLE second_t;";

    fs::write(mig_dir.join("001_first.up.sql"), first_up_orig).unwrap();
    fs::write(mig_dir.join("001_first.down.sql"), first_down_orig).unwrap();
    fs::write(mig_dir.join("002_second.up.sql"), second_up_orig).unwrap();
    fs::write(mig_dir.join("002_second.down.sql"), second_down_orig).unwrap();

    // 1. Dry-run plans without applying.
    let dry_out = rustnx()
        .current_dir(root)
        .args([
            "db",
            "migrate",
            "--dry-run",
            "--lock-timeout",
            "15",
            "--lock-key",
            "cli_test",
        ])
        .output()
        .unwrap();
    assert!(
        dry_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&dry_out.stderr)
    );
    let dry_stdout = String::from_utf8_lossy(&dry_out.stdout);
    assert!(dry_stdout.contains("Would apply migration 001_first"));
    assert!(dry_stdout.contains("Would apply migration 002_second"));

    let status_pending = rustnx()
        .current_dir(root)
        .args(["db", "status"])
        .output()
        .unwrap();
    assert!(status_pending.status.success());
    let pending_stdout = String::from_utf8_lossy(&status_pending.stdout);
    assert!(pending_stdout.contains("[pending] 001_first"));
    assert!(pending_stdout.contains("[pending] 002_second"));

    // 2. Apply migrations.
    let apply_out = rustnx()
        .current_dir(root)
        .args([
            "db",
            "migrate",
            "--lock-timeout",
            "15",
            "--lock-key",
            "cli_test",
        ])
        .output()
        .unwrap();
    assert!(
        apply_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&apply_out.stderr)
    );

    // 3. Tamper 001_first.up.sql -> status reports [checksum mismatch] and dry-run fails closed.
    fs::write(
        mig_dir.join("001_first.up.sql"),
        "CREATE TABLE first_t (id INTEGER PRIMARY KEY, tampered TEXT);",
    )
    .unwrap();
    let status_mismatch = rustnx()
        .current_dir(root)
        .args(["db", "status"])
        .output()
        .unwrap();
    assert!(status_mismatch.status.success());
    assert!(
        String::from_utf8_lossy(&status_mismatch.stdout).contains("[checksum mismatch] 001_first")
    );

    let dry_tampered = rustnx()
        .current_dir(root)
        .args(["db", "migrate", "--dry-run"])
        .output()
        .unwrap();
    assert!(!dry_tampered.status.success());
    assert!(String::from_utf8_lossy(&dry_tampered.stderr).contains("checksum mismatch"));

    // 4. Restore 001_first and remove 002_second.* -> status reports [missing] 002_second.
    fs::write(mig_dir.join("001_first.up.sql"), first_up_orig).unwrap();
    fs::remove_file(mig_dir.join("002_second.up.sql")).unwrap();
    fs::remove_file(mig_dir.join("002_second.down.sql")).unwrap();
    let status_missing = rustnx()
        .current_dir(root)
        .args(["db", "status"])
        .output()
        .unwrap();
    assert!(status_missing.status.success());
    assert!(String::from_utf8_lossy(&status_missing.stdout).contains("[missing] 002_second"));

    // 5. Restore 002_second and roll back 2 steps.
    fs::write(mig_dir.join("002_second.up.sql"), second_up_orig).unwrap();
    fs::write(mig_dir.join("002_second.down.sql"), second_down_orig).unwrap();
    let rb_out = rustnx()
        .current_dir(root)
        .args([
            "db",
            "rollback",
            "--steps",
            "2",
            "--lock-timeout",
            "15",
            "--lock-key",
            "cli_test",
        ])
        .output()
        .unwrap();
    assert!(
        rb_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&rb_out.stderr)
    );
    let rb_stdout = String::from_utf8_lossy(&rb_out.stdout);
    assert!(rb_stdout.contains("Rolled back migration 002_second"));
    assert!(rb_stdout.contains("Rolled back migration 001_first"));

    let status_final = rustnx()
        .current_dir(root)
        .args(["db", "status"])
        .output()
        .unwrap();
    assert!(status_final.status.success());
    let final_stdout = String::from_utf8_lossy(&status_final.stdout);
    assert!(final_stdout.contains("[pending] 001_first"));
    assert!(final_stdout.contains("[pending] 002_second"));
}

#[test]
fn affected_lists_packages_and_scopes_check() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let git = |args: &[&str]| {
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
            .current_dir(root)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"lib-a\", \"app-b\"]\n",
    )
    .unwrap();
    for (name, deps) in [
        ("lib-a", ""),
        ("app-b", "lib-a = { path = \"../lib-a\" }\n"),
    ] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
        fs::write(
            root.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{deps}"
            ),
        )
        .unwrap();
        fs::write(root.join(name).join("src/lib.rs"), "\n").unwrap();
    }
    fs::write(root.join(".gitignore"), "/target\n").unwrap();
    assert!(
        rustnx()
            .current_dir(root)
            .args(["graph"])
            .status()
            .unwrap()
            .success()
    );
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "base"]);
    git(&["branch", "base"]);

    let nothing = rustnx()
        .current_dir(root)
        .args(["check", "--affected", "--base", "base"])
        .output()
        .unwrap();
    assert!(nothing.status.success());
    assert!(String::from_utf8_lossy(&nothing.stdout).contains("No packages affected"));

    fs::write(root.join("lib-a/src/lib.rs"), "pub fn x() {}\n").unwrap();
    let json = rustnx()
        .current_dir(root)
        .args(["affected", "--base", "base", "--json"])
        .output()
        .unwrap();
    assert!(
        json.status.success(),
        "{}",
        String::from_utf8_lossy(&json.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|package| package["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["app-b", "lib-a"]);
    assert_eq!(value["packages"][0]["reason"]["kind"], "depends_on");

    let check = rustnx()
        .current_dir(root)
        .args(["check", "--affected", "--base", "base"])
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    assert!(String::from_utf8_lossy(&check.stdout).contains("Affected since base: app-b, lib-a"));

    let conflict = rustnx()
        .current_dir(root)
        .args(["check", "--affected", "--workspace"])
        .output()
        .unwrap();
    assert!(!conflict.status.success());
}

fn cargo_quiet(root: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new("cargo")
        .args(args)
        .args(["--offline"])
        .current_dir(root)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_BUILD_DIR")
        .env_remove("RUSTUP_TOOLCHAIN")
        .output()
        .unwrap()
}

/// A downgraded dependency: `gc` removes the old version and nothing the next build needs.
/// Runs on the active toolchain (build-dir layout on recent Cargo) and, when installed, on
/// Rust 1.88 (classic `deps/` layout).
#[test]
fn target_gc_removes_downgraded_versions_only() {
    for toolchain in [None, Some("1.88")] {
        if let Some(toolchain) = toolchain {
            let installed = Command::new("rustup")
                .args(["run", toolchain, "cargo", "--version"])
                .output()
                .is_ok_and(|output| output.status.success());
            if !installed {
                eprintln!("skipping Rust {toolchain}: not installed");
                continue;
            }
        }
        let temp = tempdir().unwrap();
        let root = temp.path();
        if let Some(toolchain) = toolchain {
            fs::write(
                root.join("rust-toolchain.toml"),
                format!("[toolchain]\nchannel = \"{toolchain}\"\n"),
            )
            .unwrap();
        }
        // Two versions of a local dependency in directories named `<name>-<version>`,
        // like registry sources, so the test needs no registry.
        for version in ["0.2.0", "0.1.0"] {
            let dir = root.join("vendor").join(format!("dep-{version}"));
            fs::create_dir_all(dir.join("src")).unwrap();
            fs::write(
                dir.join("Cargo.toml"),
                format!("[package]\nname = \"dep\"\nversion = \"{version}\"\nedition = \"2021\"\n"),
            )
            .unwrap();
            fs::write(dir.join("src/lib.rs"), "pub fn f() -> u32 { 1 }\n").unwrap();
        }
        let manifest = |version: &str| {
            format!(
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[dependencies]\ndep = {{ path = \"vendor/dep-{version}\" }}\n"
            )
        };
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn f() -> u32 { dep::f() }\n").unwrap();
        fs::write(root.join("Cargo.toml"), manifest("0.2.0")).unwrap();
        let first = cargo_quiet(root, &["build"]);
        assert!(
            first.status.success(),
            "{}",
            String::from_utf8_lossy(&first.stderr)
        );
        fs::write(root.join("Cargo.toml"), manifest("0.1.0")).unwrap();
        assert!(cargo_quiet(root, &["build"]).status.success());

        let dry = rustnx()
            .current_dir(root)
            .env_remove("RUSTUP_TOOLCHAIN")
            .args(["target", "gc", "--dry-run", "--json"])
            .output()
            .unwrap();
        assert!(
            dry.status.success(),
            "{}",
            String::from_utf8_lossy(&dry.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&dry.stdout).unwrap();
        let removed = value["removed"].as_array().unwrap();
        assert!(!removed.is_empty(), "{toolchain:?}: {value:#}");
        assert!(
            removed.iter().all(|item| item["package"] == "dep"
                && item["reason"] == "version 0.2.0 not in Cargo.lock"),
            "{toolchain:?}: {value:#}"
        );
        assert!(
            removed
                .iter()
                .all(|item| std::path::Path::new(item["path"].as_str().unwrap()).exists())
        );

        let gc = rustnx()
            .current_dir(root)
            .env_remove("RUSTUP_TOOLCHAIN")
            .args(["target", "gc"])
            .output()
            .unwrap();
        assert!(
            gc.status.success(),
            "{}",
            String::from_utf8_lossy(&gc.stderr)
        );
        assert!(String::from_utf8_lossy(&gc.stdout).contains("Freed"));
        assert!(
            removed
                .iter()
                .all(|item| !std::path::Path::new(item["path"].as_str().unwrap()).exists())
        );

        // The next build has nothing to compile.
        let next = cargo_quiet(root, &["build"]);
        assert!(next.status.success());
        assert!(
            !String::from_utf8_lossy(&next.stderr).contains("Compiling"),
            "{toolchain:?}: {}",
            String::from_utf8_lossy(&next.stderr)
        );

        let again = rustnx()
            .current_dir(root)
            .env_remove("RUSTUP_TOOLCHAIN")
            .args(["target", "gc", "--dry-run"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&again.stdout).contains("Nothing to collect"));

        let size = rustnx()
            .current_dir(root)
            .args(["target", "size", "--json"])
            .output()
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&size.stdout).unwrap();
        assert_eq!(value["profiles"][0]["name"], "debug");
        assert!(
            value["largest_packages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "dep")
        );
    }
}

#[test]
fn target_tune_is_idempotent_and_needs_confirmation() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[profile.dev]\ndebug = 1\n",
    )
    .unwrap();

    let refused = rustnx()
        .current_dir(root)
        .args(["target", "tune"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        !fs::read_to_string(root.join("Cargo.toml"))
            .unwrap()
            .contains("package.\"*\"")
    );

    let tuned = rustnx()
        .current_dir(root)
        .args(["target", "tune", "--yes"])
        .output()
        .unwrap();
    assert!(tuned.status.success());
    let stdout = String::from_utf8_lossy(&tuned.stdout);
    assert!(stdout.contains("profile.dev.debug = 1 (kept"), "{stdout}");
    assert!(
        stdout.contains("+ profile.dev.package.\"*\".debug = false"),
        "{stdout}"
    );
    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(
        manifest
            .ends_with("[profile.dev]\ndebug = 1\n\n[profile.dev.package.\"*\"]\ndebug = false\n"),
        "{manifest}"
    );

    let again = rustnx()
        .current_dir(root)
        .args(["target", "tune"])
        .output()
        .unwrap();
    assert!(again.status.success());
    assert!(String::from_utf8_lossy(&again.stdout).contains("Nothing to change"));
    assert_eq!(
        fs::read_to_string(root.join("Cargo.toml")).unwrap(),
        manifest
    );
}

#[test]
fn boundaries_command_reports_violations_and_ref_add_warns() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n",
    )
    .unwrap();
    for name in ["domain", "shared", "web"] {
        let dir = root.join("crates").join(name);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n"),
        )
        .unwrap();
        fs::write(dir.join("src/lib.rs"), "\n").unwrap();
    }
    fs::write(
        root.join("rustnx.toml"),
        "[boundaries]\n\"crates/domain\" = [\"crates/shared\"]\n",
    )
    .unwrap();

    let ok = rustnx()
        .current_dir(root)
        .args(["boundaries"])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );

    let add = rustnx()
        .current_dir(root)
        .args(["ref", "add", "web", "--project", "domain"])
        .output()
        .unwrap();
    assert!(add.status.success());
    assert!(
        String::from_utf8_lossy(&add.stderr)
            .contains("warning: domain -> web: not allowed by \"crates/domain\""),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );

    let failed = rustnx()
        .current_dir(root)
        .args(["boundaries"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1));
    let json = rustnx()
        .current_dir(root)
        .args(["boundaries", "--json"])
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value["violations"][0]["dependency"], "web");
    assert_eq!(value["violations"][0]["external"], false);
}
