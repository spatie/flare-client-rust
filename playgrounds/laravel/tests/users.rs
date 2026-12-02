use laravel::model::create;
use laravel::testing::prelude::*;

use app::http::handlers::{user_orders, users};
use app::models::{Order, User};

#[laravel::test]
async fn the_users_are_listed_by_name(app: Application) -> laravel::Result<()> {
    create!([
        User::factory() { name: "Ada Lovelace" },
        User::factory() { name: "Grace Hopper" },
    ])
    .await?;

    app.get("/api/users")
        .await
        .assert_ok()
        .assert_see("Ada Lovelace, Grace Hopper");

    Ok(())
}

#[laravel::test]
async fn a_user_is_shown_with_the_email_address(app: Application) -> laravel::Result<()> {
    let user = create!(User::factory() {
        name: "Ada Lovelace",
        email: "ada@example.com",
    })
    .await?;

    app.get(route!(users::show, &user)?)
        .await
        .assert_ok()
        .assert_see("Ada Lovelace <ada@example.com>");

    Ok(())
}

#[laravel::test]
async fn an_unknown_user_is_not_found(app: Application) {
    app.get("/api/users/999999").await.assert_status(404);
}

#[laravel::test]
async fn the_order_totals_of_a_user_are_listed(app: Application) -> laravel::Result<()> {
    let user = create!(User::factory() { name: "Ada Lovelace" }).await?;
    create!([
        Order::factory() { user: &user, total: 1_000 },
        Order::factory() { user: &user, total: 2_500 },
    ])
    .await?;

    app.get(route!(user_orders::index, &user)?)
        .await
        .assert_ok()
        .assert_see("Ada Lovelace has 2 orders: [1000, 2500]");

    Ok(())
}

#[laravel::test]
async fn the_unpaid_invoices_fail_because_the_table_does_not_exist(app: Application) {
    app.get("/api/query-error").await.assert_server_error();
}
