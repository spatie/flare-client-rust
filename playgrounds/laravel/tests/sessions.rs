use laravel::model::create;
use laravel::testing::prelude::*;

use app::http::handlers::sessions;
use app::models::User;

#[laravel::test]
async fn a_user_logs_in(app: Application) -> laravel::Result<()> {
    let user = create!(User::factory() {
        name: "Ada Lovelace",
        email: "ada@example.com",
    })
    .await?;

    app.get(route!(sessions::store, &user)?)
        .await
        .assert_ok()
        .assert_see("Logged in as Ada Lovelace <ada@example.com>")
        .assert_authenticated_as(&user);

    Ok(())
}

#[laravel::test]
async fn a_user_logs_out(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let login = app.get(route!(sessions::store, &user)?).await;

    app.get("/logout")
        .with_cookies_from(&login)
        .await
        .assert_ok()
        .assert_guest();

    Ok(())
}

#[laravel::test]
async fn an_unknown_user_cannot_log_in(app: Application) {
    app.get("/login/999999").await.assert_status(404);
}
