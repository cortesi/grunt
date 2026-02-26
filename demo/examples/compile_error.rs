#[main]
fn execute(_req: DemoRequest) -> Result<DemoResponse, String> {
    let _x: String = next_ticket()?;
    unreachable!()
}
