use prelude::*;

#[grunt_guest::main]
fn execute() -> Result<String, String> {
    Err("deliberate guest error".to_owned())
}
