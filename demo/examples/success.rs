use prelude::*;

#[grunt_guest::main]
fn execute() -> Result<String, String> {
    Ok("hello from grunt".to_owned())
}
