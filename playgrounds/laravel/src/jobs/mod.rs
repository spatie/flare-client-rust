//! The queued jobs of the shop. The checkout dispatches the jobs, and
//! `queue:work` runs them. Laravel stores the trace of the checkout in each job, so
//! each attempt of a job is a span in the trace of the checkout.

mod refresh_top_products;
mod resize_image;
mod send_newsletter;
mod send_order_confirmation;
mod sync_inventory;

pub use refresh_top_products::RefreshTopProducts;
pub use resize_image::ResizeImage;
pub use send_newsletter::SendNewsletter;
pub use send_order_confirmation::SendOrderConfirmation;
pub use sync_inventory::SyncInventory;
