use std::{error::Error, io, path::PathBuf};

fn main() {
    if let Err(error) = run() {
        eprintln!("verify_offscreen: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args_os();
    let _program = arguments.next();
    let flag = arguments.next();
    let output = arguments.next();
    if flag.as_deref() != Some(std::ffi::OsStr::new("--output")) || arguments.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Usage: cargo run --offline -p skullfeed --example verify_offscreen -- --output NEW_DIR",
        )
        .into());
    }
    let output = output.map(PathBuf::from).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Usage: cargo run --offline -p skullfeed --example verify_offscreen -- --output NEW_DIR",
        )
    })?;
    skullfeed::verify_offscreen(output)
}
