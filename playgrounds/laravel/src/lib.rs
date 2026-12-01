//! A small Laravel for Rust app to try the Flare client by hand. The app is laid
//! out like a real Laravel app, and `README.md` explains how to run the app.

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
