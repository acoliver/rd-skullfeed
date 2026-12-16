mod import_cli;

fn main() {
    let mut arguments = std::env::args_os();
    let _program = arguments.next();
    let arguments = arguments.collect::<Vec<_>>();
    let result = if arguments.is_empty() {
        skullfeed::run_desktop()
    } else {
        import_cli::run(&arguments)
    };
    if let Err(error) = result {
        eprintln!("skullfeed: {error}");
        std::process::exit(1);
    }
}
