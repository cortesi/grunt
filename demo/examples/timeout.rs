#[main]
fn execute() -> Result<String, String> {
    let _ = canonicalize_label(&host_name()?);
    loop {
        std::hint::spin_loop();
    }
}
