use clap::Parser;

#[derive(Parser, Debug)]
#[command(author, version, about = "Grunt demo CLI")]
struct Cli {}

fn main() {
    let _ = Cli::parse();
}
