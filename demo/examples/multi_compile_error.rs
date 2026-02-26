#[main]
fn execute(_req: DemoRequest) -> Result<DemoResponse, String> {
    let _ticket_text: String = next_ticket()?;
    let _host_number: u64 = host_name()?;
    let _recorded_as_bool: bool = record_line("line".to_owned())?;
    unreachable!()
}
