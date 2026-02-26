#[main]
fn execute() -> Result<String, String> {
    let ticket = next_ticket().expect("host next_ticket");
    panic!("deliberate panic after ticket {ticket}");
}
