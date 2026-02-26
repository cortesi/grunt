#[main]
fn execute(req: DemoRequest) -> Result<DemoResponse, String> {
    let label = canonicalize_label(&host_name()?);
    Err(format!(
        "deliberate guest error from {label} for {}",
        req.caller.display_name
    ))
}
