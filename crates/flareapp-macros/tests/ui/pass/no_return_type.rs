#[flareapp::main]
fn main() {
    flareapp::glow("started", flareapp::Level::Info, serde_json::Value::Null);
}
