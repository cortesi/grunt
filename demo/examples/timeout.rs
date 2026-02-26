#[main]
fn execute(_req: DemoRequest) -> Result<DemoResponse, String> {
    let _ = canonicalize_label(&host_name()?);
    loop {
        std::hint::spin_loop();
    }
}
