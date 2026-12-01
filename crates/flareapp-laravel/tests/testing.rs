//! Checks the testing environment in a separate process from the tests that
//! start the global Flare client.

use laravel::testing::prelude::*;

use flareapp_core::Config;
use flareapp_core::test_support::FakeTransport;
use flareapp_laravel::FlareServiceProvider;

#[laravel::test]
async fn the_testing_environment_keeps_native_error_assertions_without_starting_flare() {
    let transport = FakeTransport::default();
    let config = Config::new().transport(transport.clone());
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("APP_ENV", "testing")
        .with_env("FLARE_KEY", "test-project-key")
        .with_providers(|providers| {
            providers.add(FlareServiceProvider::new(config));
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/fail", async || {
                    Err::<String, _>(laravel::Error::from(std::io::Error::other("test failure")))
                });
            });
        })
        .create();

    app.get("/fail")
        .await
        .assert_status(500)
        .assert_reported::<std::io::Error>();

    assert!(flareapp_core::active_client().is_none());
    assert!(transport.requests().is_empty());
}
