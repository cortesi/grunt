use prelude::*;

#[grunt_guest::main]
fn execute() -> Result<String, String> {
    panic!("deliberate panic");
}
