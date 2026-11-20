#[flareapp::main]
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), std::io::Error> {
    tokio::task::yield_now().await;

    Ok(())
}
