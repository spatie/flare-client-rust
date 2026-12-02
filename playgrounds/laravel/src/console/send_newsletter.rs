use laravel::console::{Console, command};
use laravel::queue;

use crate::jobs::SendNewsletter;
use crate::models::User;

/// Dispatches the newsletter job for each customer at once, so the trace of the command has a job
/// span for each customer.
#[command("shop:send-newsletter")]
async fn send_newsletter(console: &mut Console) -> laravel::Result<()> {
    let customers = User::all().await?;
    let ids = queue::bulk(customers.into_iter().map(|customer| SendNewsletter { customer })).await?;
    console.info(format!("Dispatched the newsletter for {} customers", ids.len()));

    Ok(())
}
