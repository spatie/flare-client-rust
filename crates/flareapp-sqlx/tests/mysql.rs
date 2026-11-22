//! Checks the query spans against a real MySQL server. Ignored by default: see
//! `support` for how to run them.

#![cfg(feature = "mysql")]
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a panic is a clear failure in a test"
)]

mod support;

use std::str::FromStr;

use serde_json::json;
use sqlx::MySql;
use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions};

use flareapp_core::test_support::{json_attribute, string_value};

use support::{assert_failed_with, only_span};

const URL: &str = "FLARE_TEST_MYSQL_URL";

/// Connects with one connection, so temporary tables stay visible.
async fn connect() -> sqlx::Pool<MySql> {
    MySqlPoolOptions::new()
        .max_connections(1)
        .connect(&support::url(URL))
        .await
        .unwrap()
}

#[test]
#[ignore = "needs a MySQL server in FLARE_TEST_MYSQL_URL"]
fn queries_name_the_database_and_the_server() {
    let spans = support::run(connect(), async |pool| {
        sqlx::query("SELECT ? UNION ALL SELECT ?")
            .bind(1)
            .bind(2)
            .fetch_all(&pool)
            .await
            .unwrap();
    });

    let options = MySqlConnectOptions::from_str(&support::url(URL)).unwrap();
    let query = only_span(&spans, "SELECT ? UNION ALL SELECT ?");
    assert_eq!(
        json_attribute(query, "db.system.name"),
        Some(&string_value("mysql"))
    );
    assert_eq!(
        json_attribute(query, "db.namespace"),
        options.get_database().map(string_value).as_ref()
    );
    assert_eq!(
        json_attribute(query, "server.address"),
        Some(&string_value(options.get_host()))
    );
    assert_eq!(
        json_attribute(query, "server.port"),
        Some(&json!({ "intValue": options.get_port() }))
    );
    assert_eq!(
        json_attribute(query, "db.response.returned_rows"),
        Some(&json!({ "intValue": 2 }))
    );
    assert_eq!(query["status"]["code"], 0);
}

#[test]
#[ignore = "needs a MySQL server in FLARE_TEST_MYSQL_URL"]
fn failed_queries_get_the_sqlstate() {
    let spans = support::run(connect(), async |pool| {
        let result = sqlx::query("SELECT * FROM missing").fetch_all(&pool).await;
        assert!(result.is_err());
    });

    // 42S02 is "base table or view not found".
    assert_failed_with(only_span(&spans, "SELECT * FROM missing"), "42S02");
}

#[test]
#[ignore = "needs a MySQL server in FLARE_TEST_MYSQL_URL"]
fn queries_in_a_transaction_are_traced() {
    let spans = support::run(connect(), async |pool| {
        sqlx::query("CREATE TEMPORARY TABLE users (id INTEGER PRIMARY KEY, name TEXT)")
            .execute(&pool)
            .await
            .unwrap();

        let mut transaction = pool.begin().await.unwrap();
        sqlx::query("INSERT INTO users VALUES (?, ?)")
            .bind(7)
            .bind("Ada")
            .execute(&mut transaction)
            .await
            .unwrap();
        let duplicate = sqlx::query("INSERT INTO users VALUES (?, ?)")
            .bind(7)
            .bind("Grace")
            .execute(&mut transaction)
            .await;
        assert!(duplicate.is_err());
        transaction.rollback().await.unwrap();
    });

    let inserts: Vec<_> = spans
        .iter()
        .filter(|span| span["name"] == "INSERT INTO users VALUES (?, ?)")
        .collect();
    assert_eq!(inserts.len(), 2, "{spans:#?}");
    assert_eq!(inserts[0]["status"]["code"], 0);
    assert_eq!(
        json_attribute(inserts[0], "db.system.name"),
        Some(&string_value("mysql"))
    );
    // 23000 is "integrity constraint violation", which MySQL uses for duplicates.
    assert_failed_with(inserts[1], "23000");
}
