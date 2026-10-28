fn config() -> flareapp::Config {
    flareapp::config!().before_send(|_| true)
}

#[flareapp::main(config = config, traces_sample_rate = 1)]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::SUCCESS
}
