use laravel::console::{Console, command};
use laravel::queue;

use crate::jobs::SendNewsletter;
use crate::seeders::CUSTOMERS;

/// Dispatches the newsletter job for each customer at once, so the trace of the
/// command has a job span for each customer.
#[command("shop:send-newsletter")]
async fn send_newsletter(console: &mut Console) -> laravel::Result<()> {
    let jobs: Vec<SendNewsletter> = (1..=CUSTOMERS).map(|customer| SendNewsletter { customer }).collect();
    let ids = queue::bulk(jobs).await?;
    console.info(format!("Dispatched the newsletter for {} customers", ids.len()));

    Ok(())
}
