# Laravel playground

A small Laravel for Rust app to try the Flare client by hand. The app comes from `laravel new --rust`, and the Flare client is added on top. The Flare provider is registered in `src/app.rs`.

The app follows the conventions of Laravel for Rust: models with relationships, factories, the query builder, validated input and resource handlers. Some routes make mistakes on purpose, such as N+1 queries and a failing query, so that Flare has something to show.

## What each part tries

- `src/models` holds the models: `User` for the customers, `Product`, `Order` and `OrderItem`. Each model file also holds the factory of the model. `Invoice` has no table, so each query of `Invoice` fails.
- `src/routes/web.rs` holds the web routes. The welcome page comes from the template. The other routes try an error (`/error`), a reported error (`/report`), a panic (`/panic`) and logs (`/log`). The web routes need an `APP_KEY` for their cookies.
- `/login/{user}` logs in the user with that id, and `/logout` logs the user out. After a login, the reports of the web routes show the user in Flare. `src/app.rs` tells the Flare provider how to turn a `User` into the user that Flare shows. The handlers are in `src/http/handlers/sessions.rs`.
- `src/routes/api.rs` holds the API routes, which Laravel serves under `/api`. The handlers are in `src/http/handlers`, with one module for each resource.
- `users.rs` and `user_orders.rs` run one query, a query with a bound value and two queries in one request. `unpaid_invoices.rs` runs the failing query (`/api/query-error`).
- The shop handlers are under `/api/shop`: `dashboard.rs`, `products.rs`, `product_searches.rs`, `orders.rs`, `customer_histories.rs`, `sales_reports.rs` and `checkouts.rs`. The traces are big: many queries, concurrent queries, N+1 query patterns, the cache, queued jobs and background work.
- `charges.rs` is a fake payment provider. The checkout calls the provider with an outgoing HTTP request. The provider declines some charges and is down for others, so some checkouts fail.
- `queue.rs` dispatches jobs in each way that Laravel offers: one job, a failing job, a delayed job, a chain and a batch. The routes are under `/api/queue`.
- `src/jobs` holds the queued jobs. The confirmation mail fails for every seventh order, so Flare gets a report of a failed job.
- `src/console` holds the commands and the schedule. `shop:send-newsletter` dispatches a job for each customer. The schedule runs `shop:daily-report` every minute.
- `database/migrations` creates the tables with the schema builder. The users table comes from the template, and the shop adds `orders`, `products` and `order_items`.
- `database/seeders/mod.rs` uses the factories to add 24 customers, 30 products and 120 orders. The factories insert each row with its own query, so the trace of `migrate --seed` has hundreds of query spans.

## Set up

Run these commands from the root of the workspace:

1. Copy `playgrounds/laravel/.env.example` to `playgrounds/laravel/.env`, and set `FLARE_KEY`. With an empty `FLARE_KEY`, the client sends nothing.
2. Run `cargo run -p laravel-playground -- key:generate --show`, and set the key as `APP_KEY` in `.env`.
3. Run `cargo run -p laravel-playground -- migrate:fresh --seed`.

The database is the SQLite file `storage/app/database.sqlite`. Laravel creates the file when the app first connects.

## Run

Start each part in its own terminal:

- The server: `cargo run -p laravel-playground -- serve`
- The queue worker: `cargo run -p laravel-playground -- queue:work`
- The scheduler, optional: `cargo run -p laravel-playground -- schedule:work`

`traffic.sh` sends a mix of requests to the server, like the visitors of a shop do.

To see a logged-in user on a report, log in and then send an error with the same session cookie:

```sh
curl -c storage/app/cookies.txt http://localhost:8000/login/1
curl -b storage/app/cookies.txt http://localhost:8000/error
```

Only the web routes get the user. The API routes have no session.

You can also work from this folder with the `laravel` command line tool. Run `laravel dev` to start the server, the queue worker and Vite together.

## Frontend

The welcome page is an Inertia page with React. Run `npm install` once. Then run `npm run build` to build the assets into `public/build`, or `npm run dev` to start the Vite dev server.

## Tests

Run `cargo test -p laravel-playground`. The tests use an in-memory SQLite database and the `sync` queue connection, so no database server is needed. Each test makes its own rows with the factories. The tests fake the payment provider and the queue where they check what the app sends.

## Workspace notes

- The package is part of the workspace of the Flare client, so Cargo reads the profiles from the root `Cargo.toml`. A package in a workspace cannot set its own profiles.
- The package has its own lints in `Cargo.toml`, because the app is not a library. The app keeps the default lints of Rust and Clippy, as a new Laravel app does, and the workspace lints against panics and unsafe code.
- CI runs Clippy, the docs build and the tests of the package. The feature and MSRV checks of CI leave the package out.
