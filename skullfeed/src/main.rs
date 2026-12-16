fn main() {
    if let Err(error) = skullfeed::run_desktop() {
        eprintln!("skullfeed: {error}");
        std::process::exit(1);
    }
}
