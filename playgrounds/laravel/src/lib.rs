//! A small Laravel for Rust app to try the Flare client by hand. The app is laid
//! out like a real Laravel app, and `README.md` explains how to run the app.

#![allow(
    missing_docs,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::impl_trait_in_params,
    clippy::unused_async_trait_impl,
    unused_qualifications,
    unreachable_pub,
    missing_debug_implementations,
    clippy::return_self_not_must_use,
    reason = "the layout comes from `laravel new`, and the Laravel macros generate public items"
)]

mod app;
pub mod config;
mod console;
pub mod events;
pub mod http;
pub mod jobs;
pub mod listeners;
pub mod models;
pub mod routes;
#[path = "../database/seeders/mod.rs"]
pub mod seeders;
pub mod shop;
pub mod testing;

pub use app::{configure, create};
