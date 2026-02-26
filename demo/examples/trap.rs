#[main]
fn execute(req: DemoRequest) -> Result<DemoResponse, String> {
    let ticket = next_ticket().expect("host next_ticket");
    panic!(
        "deliberate panic after ticket {ticket} for {}",
        req.caller.display_name
    );
}
