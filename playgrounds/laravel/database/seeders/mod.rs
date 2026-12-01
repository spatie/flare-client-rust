//! The seed data of the app. `migrate --seed` and `db:seed` run the default
//! seeder, which Laravel finds in the `app` crate.
//!
//! The data is the same on every run, so the routes and the tests can count on
//! it. The seeder inserts each row with its own query, as many real seeders do. So
//! the trace of `migrate --seed` has hundreds of query spans.

use laravel::db;

/// The number of customers that the seeder adds.
pub const CUSTOMERS: i64 = 24;

/// The number of products that the seeder adds.
pub const PRODUCTS: i64 = 30;

/// The number of orders that the seeder adds.
pub const ORDERS: i64 = 120;

const FIRST_NAMES: [&str; 6] = ["Ada", "Grace", "Alan", "Edsger", "Barbara", "Ken"];
const LAST_NAMES: [&str; 4] = ["Lovelace", "Hopper", "Turing", "Liskov"];
const MATERIALS: [&str; 6] = ["Oak", "Walnut", "Steel", "Linen", "Ceramic", "Copper"];
const THINGS: [&str; 5] = ["desk", "lamp", "chair", "shelf", "mug"];

/// Adds the customers, the products, and the orders with their items.
#[laravel::db::seeder(default)]
pub async fn database() -> laravel::Result<()> {
    db::transaction(async |tx| {
        for id in 1..=CUSTOMERS {
            let name = customer_name(id);
            let email = format!("customer{id}@example.com");
            // The customers cannot log in, because "!" is not a valid password hash.
            db::query!(
                tx,
                "INSERT INTO users (id, name, email, password) VALUES ({id}, {name}, {email}, '!')"
            )
                .insert()
                .await?;
        }

        for id in 1..=PRODUCTS {
            let name = product_name(id);
            let price = product_price(id);
            let stock = 40 + (id * 13) % 60;
            db::query!(tx, "INSERT INTO products (id, name, price, stock) VALUES ({id}, {name}, {price}, {stock})")
                .insert()
                .await?;
        }

        for id in 1..=ORDERS {
            let user_id = 1 + (id * 7) % CUSTOMERS;
            let mut total = 0;
            for line in 0..=id % 4 {
                let product_id = 1 + (id * 11 + line * 5) % PRODUCTS;
                let quantity = 1 + (id + line) % 3;
                let price = product_price(product_id);
                total += price * quantity;
                db::query!(
                    tx,
                    "INSERT INTO order_items (order_id, product_id, quantity, price) VALUES ({id}, {product_id}, {quantity}, {price})"
                )
                .insert()
                .await?;
            }
            db::query!(tx, "INSERT INTO orders (id, user_id, total) VALUES ({id}, {user_id}, {total})")
                .insert()
                .await?;
        }

        Ok(())
    })
    .await
}

/// Returns the name of customer `id`, like `Ada Lovelace`.
pub fn customer_name(id: i64) -> String {
    let first = pick(&FIRST_NAMES, id);
    let last = pick(&LAST_NAMES, id / 6);

    format!("{first} {last}")
}

/// Returns the name of product `id`, like `Walnut desk`.
fn product_name(id: i64) -> String {
    let material = pick(&MATERIALS, id);
    let thing = pick(&THINGS, id / 6);

    format!("{material} {thing}")
}

/// Returns the price of product `id` in cents, between 5 and 99 euros.
fn product_price(id: i64) -> i64 {
    500 + (id * 737) % 9_400
}

/// Returns name number `n` of `names`, and starts again at the first name after
/// the last name.
fn pick(names: &[&'static str], n: i64) -> &'static str {
    let index = usize::try_from(n).unwrap_or_default() % names.len();

    names.get(index).copied().unwrap_or_default()
}
