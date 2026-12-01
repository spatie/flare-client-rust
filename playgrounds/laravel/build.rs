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

fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
    println!("cargo::rerun-if-changed=database/schema");
}
