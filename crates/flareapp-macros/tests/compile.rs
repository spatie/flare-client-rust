//! Checks that correct uses of `#[flareapp::main]` compile and run, and that
//! mistakes give clear error messages.

#[test]
fn compiles() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui/pass/*.rs");
    cases.compile_fail("tests/ui/fail/*.rs");
}
