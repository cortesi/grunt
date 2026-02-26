#[main]
fn execute() -> Result<String, String> {
    let label = canonicalize_label(&host_name()?);
    let ticket = next_ticket()?;
    let event = EventLine::new(label, ticket);
    let line = format_event(&event);
    let records = record_line(line.clone())?;
    Ok(format!("{line} (records={records})"))
}
