use prelude::*;

declare_host_fns! {
    fn next_ticket() -> Result<u64, String>;
}

#[main]
fn execute() -> Result<String, String> {
    let _x: String = next_ticket()?;
    Ok("never".to_owned())
}
