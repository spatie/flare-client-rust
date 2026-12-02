//! The unpaid invoices, under `/api/query-error`.

use laravel::prelude::*;

use crate::models::Invoice;

/// Lists the unpaid invoices. The `invoices` table does not exist, so the query fails, and the
/// request fails too.
pub async fn index() -> laravel::Result<Json<Vec<Invoice>>> {
    let invoices = Invoice::query().filter(Invoice::paid.eq(false)).get().await?;

    Ok(Json(invoices))
}
