#[main]
fn execute(req: DemoRequest) -> Result<DemoResponse, String> {
    let host = canonicalize_label(&host_name()?);
    let caller = canonicalize_label(&req.caller.display_name);
    let ticket = next_ticket()?;
    let event = EventLine::new(format!("{host}-{caller}"), ticket);
    let line = format_event(&event);
    let records = record_line(format!("{line} | {}", req.message))?;

    let mut audit = vec![format!("caller_id={}", req.caller.user_id)];
    if !req.tags.is_empty() {
        audit.push(format!("tags={}", req.tags.join(",")));
    }

    Ok(DemoResponse {
        event,
        line,
        records,
        audit,
    })
}
