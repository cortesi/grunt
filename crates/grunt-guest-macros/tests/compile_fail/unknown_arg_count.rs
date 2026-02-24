#[grunt_guest_macros::main]
fn execute(a: u32, b: u32) -> Result<u32, String> {
    Ok(a + b)
}

fn main() {}
