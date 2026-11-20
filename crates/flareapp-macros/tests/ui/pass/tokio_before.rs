#[tokio::main(flavor = "current_thread")]
#[flareapp::main]
async fn main() -> Result<(), std::io::Error> {
    tokio::task::yield_now().await;

    Ok(())
}
