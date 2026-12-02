//! Runs the `flare:test` command against a fake transport.
//!
//! The Flare client is global to the process. So this file is its own test
//! binary, with one test that runs the app without a key first, and then with a
//! key.

use laravel::Application;
use laravel::config::Env;
use laravel::testing::MakesConsoleRequests;

use flareapp_core::Config;
use flareapp_core::test_support::FakeTransport;
use flareapp_laravel::FlareServiceProvider;

/// Creates an app with the Flare provider and the environment variables in `env`.
fn app(env: &[(&str, &str)], transport: &FakeTransport) -> Application {
    let config = Config::new().transport(transport.clone());

    Application::configure()
        .replace_env(Env::from_iter(env.iter().copied()))
        .with_providers(|providers| {
            providers.add(FlareServiceProvider::new(config));
        })
        .create()
}

#[tokio::test]
async fn tells_whether_flare_is_set_up_and_sends_a_test_report() {
    let transport = FakeTransport::default();

    app(&[("APP_ENV", "local")], &transport)
        .command("flare:test")
        .await
        .assert_exit_code(1)
        .assert_output_contains("Flare key: not set")
        .assert_error_output_contains("no Flare key is set")
        .assert_error_output_contains("FLARE_KEY");
    assert!(transport.requests().is_empty());

    app(
        &[("APP_ENV", "local"), ("FLARE_KEY", "secret-key")],
        &transport,
    )
    .command("flare:test")
    .await
    .assert_successful()
    .assert_output_contains("Flare key: set")
    .assert_output_contains("Environment: local")
    .assert_output_missing("secret-key")
    .assert_error_output_contains("sent the test report");

    let reports = transport.bodies("/v1/errors");
    assert_eq!(reports.len(), 1, "{reports:#?}");
    assert_eq!(
        reports[0]["message"],
        "This is a test report from the Flare client for Laravel for Rust"
    );
}
