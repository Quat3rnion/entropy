use clap::Parser;

#[derive(Parser)]
#[command(name = "entropy", about = "Entropy harness operator CLI")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(clap::Subcommand)]
enum Cmd {
    /// Show the harness version.
    Version,
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Cmd::Version => println!("entropy {}", env!("CARGO_PKG_VERSION")),
    }
}
