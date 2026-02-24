//! trybuild suite for guest macro diagnostics.

#[test]
fn compile_fail_cases() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/compile_fail/wrong_return_type.rs");
    t.compile_fail("tests/compile_fail/unknown_arg_count.rs");
}
