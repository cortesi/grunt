use prelude::*;

#[grunt_guest::main]
fn execute() -> Result<String, String> {
    loop {
        std::hint::spin_loop();
    }
}
