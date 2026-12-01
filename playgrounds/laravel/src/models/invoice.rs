use laravel::model::model;
use laravel::time::Timestamp;

/// An invoice of the shop.
///
/// The app has no migration for the `invoices` table, so each query of this model fails.
#[model]
pub struct Invoice {
    pub id: i64,
    pub order_id: i64,
    pub paid: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
