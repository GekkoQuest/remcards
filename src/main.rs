use clap::Parser;
use remcards::cli::{Cli, run};

fn main() {
    let cli = Cli::parse();
    if let Err(err) = run(cli) {
        eprintln!("remcards error: {err}");
        std::process::exit(1);
    }
}
