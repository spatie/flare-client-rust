use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("products", |table| {
            table.id();
            table.string("name");
            table.big_integer("price");
            table.big_integer("stock");
            table.timestamps();
        })
        .await
}
