#[main]
fn execute() -> Result<String, String> {
    let _x: String = next_ticket()?;
    Ok("never".to_owned())
}
