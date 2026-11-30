//! Rebuilds the app when a migration is added or removed. `db::migrations!` only
//! sees the migrations that existed at the last build, as the migrations guide of
//! Laravel explains.

fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
}
