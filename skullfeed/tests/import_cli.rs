use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const ORIGINAL: &str =
    "# Sample Edition 1\n\n## 1. First idea\n\nOriginal summary.\n\nOriginal details.\n";
const REVISED: &str =
    "# Sample Edition 1\n\n## 1. First idea\n\nRevised summary.\n\nRevised details.\n";
const ALPHA: &str = "# Inbox Edition 1\n\n## 1. Alpha\n\nAlpha summary.\n\nAlpha details.\n";
const ZETA: &str = "# Inbox Edition 2\n\n## 1. Zeta\n\nZeta summary.\n\nZeta details.\n";
const IGNORED: &str =
    "# Inbox Edition 3\n\n## 1. Ignored\n\nIgnored summary.\n\nIgnored details.\n";

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock is after the Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "skullfeed-cli-{}-{timestamp}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("create test directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(data_directory: &Path, arguments: &[&OsStr]) -> Output {
    run_cli_with_storage(Some(data_directory), None, None, arguments)
}

fn run_cli_with_storage(
    data_directory: Option<&Path>,
    xdg_data_home: Option<&Path>,
    home: Option<&Path>,
    arguments: &[&OsStr],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_skullfeed"));
    command.args(arguments).env_remove("SKULLFEED_IMPORT");
    for (name, path) in [
        ("SKULLFEED_DATA_DIR", data_directory),
        ("XDG_DATA_HOME", xdg_data_home),
        ("HOME", home),
    ] {
        if let Some(path) = path {
            command.env(name, path);
        } else {
            command.env_remove(name);
        }
    }
    command.output().expect("run skullfeed binary")
}

fn export_to(data_directory: &Path, destination: &Path) -> Output {
    run_cli(
        data_directory,
        &[OsStr::new("--export"), destination.as_os_str()],
    )
}

#[test]
fn import_and_export_preserve_exact_bytes_and_export_never_overwrites() {
    let temporary = TestDirectory::new();
    let data_directory = temporary.path().join("data");
    let source = temporary.path().join("edition.md");
    let destination = temporary.path().join("exported.md");
    fs::write(&source, ORIGINAL.as_bytes()).expect("write source edition");

    let imported = run_cli(
        &data_directory,
        &[OsStr::new("--import"), source.as_os_str()],
    );
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );

    let exported = export_to(&data_directory, &destination);
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    assert_eq!(
        fs::read(&destination).expect("read export"),
        ORIGINAL.as_bytes()
    );

    fs::write(&destination, b"keep existing bytes").expect("write existing destination");
    let refused = export_to(&data_directory, &destination);
    assert!(!refused.status.success());
    assert_eq!(
        fs::read(&destination).expect("read existing destination"),
        b"keep existing bytes"
    );
}

#[test]
fn failed_import_is_atomic_and_reimporting_an_old_revision_is_idempotent() {
    let temporary = TestDirectory::new();
    let data_directory = temporary.path().join("data");
    let source = temporary.path().join("edition.md");
    let destination = temporary.path().join("exported.md");

    fs::write(&source, ORIGINAL.as_bytes()).expect("write original edition");
    let imported = run_cli(
        &data_directory,
        &[OsStr::new("--import"), source.as_os_str()],
    );
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );

    fs::write(&source, REVISED.as_bytes()).expect("write revised edition");
    let revised = run_cli(
        &data_directory,
        &[OsStr::new("--import"), source.as_os_str()],
    );
    assert!(
        revised.status.success(),
        "{}",
        String::from_utf8_lossy(&revised.stderr)
    );

    fs::write(&source, ORIGINAL.as_bytes()).expect("restore original edition");
    let duplicate = run_cli(
        &data_directory,
        &[OsStr::new("--import"), source.as_os_str()],
    );
    assert!(
        duplicate.status.success(),
        "{}",
        String::from_utf8_lossy(&duplicate.stderr)
    );

    fs::write(&source, "# Broken Edition 1\n\n<script>alert(1)</script>\n")
        .expect("write invalid edition");
    let rejected = run_cli(
        &data_directory,
        &[OsStr::new("--import"), source.as_os_str()],
    );
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("active HTML"));

    let exported = export_to(&data_directory, &destination);
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    assert_eq!(
        fs::read(&destination).expect("read export"),
        REVISED.as_bytes()
    );
}

#[test]
fn inbox_sorts_regular_markdown_files_continues_after_errors_and_ignores_other_files() {
    let temporary = TestDirectory::new();
    let data_directory = temporary.path().join("data");
    let inbox = temporary.path().join("inbox");
    fs::create_dir_all(&inbox).expect("create inbox");

    fs::write(inbox.join("z-zeta.md"), ZETA.as_bytes()).expect("write zeta edition");
    fs::write(inbox.join("b-alpha.md"), ALPHA.as_bytes()).expect("write alpha edition");
    fs::write(inbox.join("a-invalid.md"), "not a valid edition\n").expect("write invalid edition");
    fs::write(inbox.join("zz-ignored.txt"), IGNORED.as_bytes()).expect("write ignored file");
    fs::create_dir(inbox.join("y-folder.md")).expect("create markdown-named directory");

    let result = run_cli(&data_directory, &[OsStr::new("--inbox"), inbox.as_os_str()]);
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("a-invalid.md"), "{error}");
    assert!(error.contains("invalid edition"), "{error}");

    let destination = temporary.path().join("latest.md");
    let exported = export_to(&data_directory, &destination);
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    assert_eq!(
        fs::read(&destination).expect("read export"),
        ZETA.as_bytes()
    );
}

#[test]
fn empty_inbox_is_a_success_without_implicitly_importing_content() {
    let temporary = TestDirectory::new();
    let data_directory = temporary.path().join("data");
    let inbox = temporary.path().join("empty-inbox");
    let destination = temporary.path().join("exported.md");
    fs::create_dir(&inbox).expect("create empty inbox");

    let result = run_cli(&data_directory, &[OsStr::new("--inbox"), inbox.as_os_str()]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("No regular Markdown files"));

    let exported = export_to(&data_directory, &destination);
    assert!(!exported.status.success());
    assert!(!destination.exists());
}

#[test]
fn help_is_handled_without_starting_the_desktop() {
    let temporary = TestDirectory::new();
    let result = run_cli(temporary.path(), &[OsStr::new("--help")]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("--inbox DIR"));
}

#[test]
fn storage_directory_uses_the_desktop_environment_precedence() {
    let temporary = TestDirectory::new();
    let source = temporary.path().join("edition.md");
    fs::write(&source, ORIGINAL.as_bytes()).expect("write source edition");
    let override_directory = temporary.path().join("override");
    let xdg_directory = temporary.path().join("xdg");
    let home_directory = temporary.path().join("home");
    let arguments = [OsStr::new("--import"), source.as_os_str()];

    let override_result = run_cli_with_storage(
        Some(&override_directory),
        Some(&xdg_directory),
        Some(&home_directory),
        &arguments,
    );
    assert!(
        override_result.status.success(),
        "{}",
        String::from_utf8_lossy(&override_result.stderr)
    );
    assert!(override_directory.join("reader.sqlite3").is_file());
    assert!(!xdg_directory.join("skullfeed/reader.sqlite3").exists());

    let xdg_result = run_cli_with_storage(
        None,
        Some(&xdg_directory),
        Some(&home_directory),
        &arguments,
    );
    assert!(
        xdg_result.status.success(),
        "{}",
        String::from_utf8_lossy(&xdg_result.stderr)
    );
    assert!(xdg_directory.join("skullfeed/reader.sqlite3").is_file());
    assert!(!home_directory
        .join(".local/share/skullfeed/reader.sqlite3")
        .exists());

    let home_result = run_cli_with_storage(None, None, Some(&home_directory), &arguments);
    assert!(
        home_result.status.success(),
        "{}",
        String::from_utf8_lossy(&home_result.stderr)
    );
    assert!(home_directory
        .join(".local/share/skullfeed/reader.sqlite3")
        .is_file());
}
