use prelude::*;

#[grunt_guest::main]
fn execute() -> Result<String, String> {
    let _x: String = 42;
    Ok("never".to_owned())
}
