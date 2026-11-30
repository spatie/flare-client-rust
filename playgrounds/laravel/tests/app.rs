//! Builds the playground app from `app::configure()`, as the tests of a real
//! Laravel app do, and checks the API routes on an in-memory SQLite database.

use laravel::testing::MakesHttpRequests;

#[tokio::test]
async fn the_api_routes_read_the_seeded_database() {
    let app = app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        // `for_testing` reads `.env` of the playground first, which can set another
        // environment. In the `testing` environment, the Flare provider does nothing.
        .with_env("APP_ENV", "testing")
        .with_env("DB_CONNECTION", "sqlite")
        .with_env("DATABASE_URL", "sqlite::memory:")
        .refresh_database()
        .seed(app::seeders::database)
        .create();

    app.get("/api/users")
        .await
        .assert_ok()
        .assert_see("Ada Lovelace, Grace Hopper");
    app.get("/api/users/2/orders")
        .await
        .assert_ok()
        .assert_see("Grace Hopper has 1 orders");
    app.get("/api/users/99").await.assert_status(404);
}
