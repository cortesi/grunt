use prelude::*;

declare_host_fns! {
    fn host_name() -> Result<String, String>;
}

#[main]
fn execute() -> Result<String, String> {
    let _ = canonicalize_label(&host_name()?);
    loop {
        std::hint::spin_loop();
    }
}
