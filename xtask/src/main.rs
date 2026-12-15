use std::env;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("xtask has no workspace parent")?;
    env::set_current_dir(root)?;
    let mut args = env::args().skip(1);
    let task = args.next().unwrap_or_else(|| "help".into());
    let rest: Vec<_> = args.collect();
    match task.as_str() {
        "help" | "--help" | "-h" => {
            println!(
                "cargo xtask <check|build|test|python-tests|offscreen|window|emulator|ci>\n\
                 check: format and strict Clippy\n\
                 build: all workspace targets\n\
                 test: all workspace targets\n\
                 offscreen: headless render acceptance (pass --output DIR); not implemented yet\n\
                 window: Xvfb window harness (pass --output DIR)\n\
                 emulator: headless Android emulator gate (pass --apk PATH --component PACKAGE/ACTIVITY --output DIR)\n\
                 ci: all gates; pass --output NEW_DIR\n\
                 python-tests: tools unittest suite\n\
                 Gates that need the un-built reader binary fail loudly; nothing is skipped."
            );
            Ok(())
        }
        "python-tests" => python_tests(),
        "check" => check(),
        "build" => cargo(&["build", "--workspace", "--all-targets", "--all-features"]),
        "test" => tests(),
        "offscreen" => unimplemented_gate(
            "offscreen",
            "the reader renders nothing until stage 1; wire the offscreen harness then",
        ),
        "window" => window(&rest),
        "emulator" => emulator(&rest),
        "ci" => ci(&rest),
        _ if !rest.is_empty() => Err(format!("unexpected arguments for {task}: {rest:?}").into()),
        _ => Err(format!("unknown task: {task}").into()),
    }
}

fn execute(mut command: Command) -> Result<()> {
    command.env("CARGO_BUILD_JOBS", "2");
    command.env("CARGO_INCREMENTAL", "0");
    eprintln!("+ {command:?}");
    let status = command.status()?;
    if !status.success() {
        return Err(format!("command exited with {status}: {command:?}").into());
    }
    Ok(())
}

fn cargo(args: &[&str]) -> Result<()> {
    let mut command = Command::new("cargo");
    command.args(args).args(["-j2"]);
    execute(command)
}

fn python(script: &str, args: &[String]) -> Result<()> {
    let mut command = Command::new("python3");
    command.arg(script).args(args);
    execute(command)
}

fn python_tests() -> Result<()> {
    let mut command = Command::new("python3");
    command.args([
        "-m",
        "unittest",
        "discover",
        "-s",
        "tools",
        "-p",
        "test_*.py",
        "-v",
    ]);
    execute(command)
}

fn check() -> Result<()> {
    let mut format = Command::new("cargo");
    format.args(["fmt", "-p", "skullfeed", "-p", "xtask", "--", "--check"]);
    execute(format)?;
    let mut clippy = Command::new("cargo");
    clippy.args([
        "clippy",
        "-j2",
        "--workspace",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ]);
    execute(clippy)
}

fn vulkan_icd() -> Result<PathBuf> {
    let path = PathBuf::from(env::var_os("VK_DRIVER_FILES").ok_or(
        "set VK_DRIVER_FILES to one explicit Vulkan ICD JSON; GPU tests must not be skipped",
    )?);
    if !path.is_file() {
        return Err(format!("Vulkan ICD is not a regular file: {}", path.display()).into());
    }
    Ok(path.canonicalize()?)
}

fn tests() -> Result<()> {
    let mut command = Command::new("cargo");
    command.args([
        "test",
        "-j2",
        "--workspace",
        "--all-targets",
        "--all-features",
        "--",
        "--test-threads=2",
        "--nocapture",
    ]);
    command.env("VK_DRIVER_FILES", vulkan_icd()?);
    execute(command)
}

fn unimplemented_gate(gate: &str, reason: &str) -> Result<()> {
    Err(format!(
        "{gate} gate is not implemented yet: {reason}. \
         The plan forbids counting disabled or unavailable checks as passing."
    )
    .into())
}

fn window(args: &[String]) -> Result<()> {
    vulkan_icd()?;
    python("tools/verify_window.py", args)
}

fn emulator(args: &[String]) -> Result<()> {
    python("tools/verify_emulator.py", args)
}

fn ci(args: &[String]) -> Result<()> {
    if args.len() != 2 || args[0] != "--output" {
        return Err("ci requires --output NEW_DIR".into());
    }
    vulkan_icd()?;
    let output = PathBuf::from(&args[1]);
    create_output(&output)?;
    python_tests()?;
    check()?;
    tests()?;
    // Offscreen and window render the un-built reader and fail loudly on purpose.
    unimplemented_gate("offscreen", "no reader scene exists to render yet")?;
    let offscreen = output.join("offscreen").to_string_lossy().into_owned();
    python("tools/verify_offscreen.py", &["--output".into(), offscreen])?;
    let windows = output.join("window").to_string_lossy().into_owned();
    window(&["--output".into(), windows])
}

fn create_output(output: &Path) -> Result<()> {
    if let Some(parent) = output.parent().filter(|path| !path.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::create_dir(output)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_output_creates_missing_parents() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("artifacts/ci");
        create_output(&output).unwrap();
        assert!(output.is_dir());
        assert_eq!(std::fs::read_dir(output).unwrap().count(), 0);
    }

    #[test]
    fn existing_output_is_not_reused_or_changed() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("ci");
        std::fs::create_dir(&output).unwrap();
        let sentinel = output.join("report.json");
        std::fs::write(&sentinel, "previous evidence").unwrap();
        assert!(create_output(&output).is_err());
        assert_eq!(
            std::fs::read_to_string(sentinel).unwrap(),
            "previous evidence"
        );
    }

    #[test]
    fn ci_requires_an_explicit_output_before_starting_any_gate() {
        for args in [
            vec![],
            vec!["--output".into()],
            vec!["other".into(), "path".into()],
        ] {
            assert!(ci(&args)
                .unwrap_err()
                .to_string()
                .contains("--output NEW_DIR"));
        }
    }

    #[test]
    fn unimplemented_gates_fail_loudly_instead_of_skipping() {
        for gate in ["offscreen", "window", "emulator"] {
            let error = unimplemented_gate(gate, "reason").unwrap_err().to_string();
            assert!(error.starts_with(gate));
            assert!(error.contains("not implemented yet"));
        }
    }
}
