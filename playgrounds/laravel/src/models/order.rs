use laravel::model::{BelongsTo, Faker, HasMany, IntoCreate, create, factory, model, update};
use laravel::time::Timestamp;

use crate::models::{OrderItem, User};

/// An order of a customer, with the total in cents.
#[model]
pub struct Order {
    pub id: i64,
    pub user_id: i64,
    pub total: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub user: BelongsTo<User>,
    #[has_many]
    pub items: HasMany<OrderItem>,
}

#[factory(Order)]
pub struct OrderFactory;

impl OrderFactory {
    fn definition(_fake: &mut Faker) -> impl IntoCreate<Order> {
        create!(Order {
            user: User::factory(),
            total: 0
        })
    }

    /// Sets the total of each order to the sum of the items that the factory creates for the
    /// order.
    pub fn totaled(self) -> Self {
        self.after_creating(|mut order| async move {
            let total: i64 = order.items.iter().map(OrderItem::subtotal).sum();
            update!(order { total }).await?;

            Ok(())
        })
    }
}
