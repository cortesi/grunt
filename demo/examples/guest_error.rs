use prelude::*;

declare_host_fns! {
    fn host_name() -> Result<String, String>;
}

#[main]
fn execute() -> Result<String, String> {
    let label = canonicalize_label(&host_name()?);
    Err(format!("deliberate guest error from {label}"))
}
