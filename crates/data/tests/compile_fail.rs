// The expected compiler output lists implementations that depend on the enabled features,
// so it is recorded with all of them (as CI runs).
#![cfg(all(
    feature = "sqlite",
    feature = "postgres",
    feature = "mysql",
    feature = "uuid",
    feature = "chrono",
    feature = "time",
    feature = "decimal",
    feature = "json"
))]

#[test]
fn derive_entity_reports_configuration_errors() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/compile_fail/*.rs");
}
