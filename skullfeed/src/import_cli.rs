use reader_core::Store;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const USAGE: &str = "Usage:\n  skullfeed --import FILE\n  skullfeed --export FILE\n  skullfeed --inbox DIR\n  skullfeed --help";

pub(crate) fn run(arguments: &[OsString]) -> Result<(), Box<dyn Error>> {
    let Some(command) = arguments.first().and_then(|argument| argument.to_str()) else {
        return Err(usage_error());
    };
    if matches!(command, "--help" | "-h") && arguments.len() == 1 {
        println!("{USAGE}");
        return Ok(());
    }
    if arguments.len() != 2 || !matches!(command, "--import" | "--export" | "--inbox") {
        return Err(usage_error());
    }

    let path = Path::new(&arguments[1]);
    let mut store = open_store()?;
    match command {
        "--import" => import_file(&mut store, path),
        "--export" => export_file(&store, path),
        "--inbox" => import_inbox(&mut store, path),
        _ => Err(usage_error()),
    }
}

fn usage_error() -> Box<dyn Error> {
    Box::new(io::Error::new(io::ErrorKind::InvalidInput, USAGE))
}

fn open_store() -> Result<Store, Box<dyn Error>> {
    let directory = std::env::var_os("SKULLFEED_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_DATA_HOME").map(|path| Path::new(&path).join("skullfeed"))
        })
        .or_else(|| {
            std::env::var_os("HOME").map(|path| Path::new(&path).join(".local/share/skullfeed"))
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No local storage directory"))?;
    fs::create_dir_all(&directory)?;
    Ok(Store::open(&directory.join("reader.sqlite3"))?)
}

fn import_file(store: &mut Store, path: &Path) -> Result<(), Box<dyn Error>> {
    let bytes = fs::read(path).map_err(|error| contextual_io_error(path, &error))?;
    store
        .import(&bytes)
        .map_err(|error| invalid_input(path, error))?;
    println!("Imported {}", path.display());
    Ok(())
}

fn export_file(store: &Store, path: &Path) -> Result<(), Box<dyn Error>> {
    let bytes = store.export()?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| contextual_io_error(path, &error))?;
    if let Err(error) = output.write_all(&bytes) {
        drop(output);
        if let Err(cleanup_error) = fs::remove_file(path) {
            return Err(io::Error::other(format!(
                "{}: failed to write export ({error}) and remove partial file ({cleanup_error})",
                path.display()
            ))
            .into());
        }
        return Err(contextual_io_error(path, &error).into());
    }
    println!("Exported {}", path.display());
    Ok(())
}

fn import_inbox(store: &mut Store, directory: &Path) -> Result<(), Box<dyn Error>> {
    let entries =
        fs::read_dir(directory).map_err(|error| contextual_io_error(directory, &error))?;
    let mut files = Vec::new();
    let mut error_count = 0;
    for result in entries {
        let entry = match result {
            Ok(entry) => entry,
            Err(error) => {
                report_inbox_error(directory, &error);
                error_count += 1;
                continue;
            }
        };
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                report_inbox_error(&path, &error);
                error_count += 1;
                continue;
            }
        };
        if file_type.is_file() && is_markdown_file(&path) {
            files.push(path);
        }
    }

    let is_empty = files.is_empty();
    files.sort();
    for path in files {
        if let Err(error) = import_file(store, &path) {
            eprintln!("{error}");
            error_count += 1;
        }
    }
    if error_count > 0 {
        return Err(io::Error::other(format!(
            "inbox import completed with {error_count} error(s)"
        ))
        .into());
    }
    if is_empty {
        println!("No regular Markdown files in {}", directory.display());
    }
    Ok(())
}

fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

fn report_inbox_error(path: &Path, error: &io::Error) {
    eprintln!("{}: {error}", path.display());
}

fn contextual_io_error(path: &Path, error: &io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn invalid_input(path: &Path, error: impl Error) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {error}", path.display()),
    )
}
