# Laravel playground

A small Laravel for Rust app to try the Flare client by hand. The app comes from `laravel new --rust`, and the Flare client is added on top. The Flare provider is registered in `src/app.rs`.

## What each part tries

- `src/routes/web.rs` holds the web routes. The welcome page comes from the template. The other routes try an error (`/error`), a reported error (`/report`), a panic (`/panic`) and logs (`/log`). The web routes need an `APP_KEY` for their cookies.
- `src/routes/api.rs` holds the API routes, which Laravel serves under `/api`. The handlers are in `src/http/handlers`.
- `src/http/handlers/users.rs` runs SQLite queries: one query, a query with a bound value, two queries in one request, and a failing query (`/api/query-error`).
- `src/http/handlers/shop.rs` holds the handlers of a small shop, under `/api/shop`. The traces are big: many queries, concurrent queries, N+1 query patterns, the cache, queued jobs and background work.
- `src/http/handlers/payments.rs` is a fake payment provider. The checkout calls the provider with an outgoing HTTP request. The provider declines some charges and is down for others, so some checkouts fail.
- `src/http/handlers/queue.rs` dispatches jobs in each way that Laravel offers: one job, a failing job, a delayed job, a chain and a batch. The routes are under `/api/queue`.
- `src/jobs` holds the queued jobs. The confirmation mail fails for every seventh order, so Flare gets a report of a failed job.
- `src/console` holds the commands and the schedule. `shop:send-newsletter` dispatches a job for each customer. The schedule runs `shop:daily-report` every minute.
- `database/migrations` creates the tables. The users table comes from the template, and the shop adds `orders`, `products` and `order_items`.
- `database/seeders/mod.rs` fills the tables with 24 customers, 30 products and 120 orders. The seeder inserts each row with its own query, so the trace of `migrate --seed` has hundreds of query spans.
- `src/shop.rs` holds the queries that the handlers, the jobs and the commands share.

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

You can also work from this folder with the `laravel` command line tool. Run `laravel dev` to start the server, the queue worker and Vite together.

## Frontend

The welcome page is an Inertia page with React. Run `npm install` once. Then run `npm run build` to build the assets into `public/build`, or `npm run dev` to start the Vite dev server.

## Tests

Run `cargo test -p laravel-playground`. The tests use an in-memory SQLite database and the `sync` queue connection, so no database server is needed. The checkout test fakes the payment provider.

## Workspace notes

- The package is part of the workspace of the Flare client, so Cargo reads the profiles from the root `Cargo.toml`. A package in a workspace cannot set its own profiles.
- CI does not build the package `laravel-playground`.
