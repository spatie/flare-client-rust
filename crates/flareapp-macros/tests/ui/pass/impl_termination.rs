use std::process::ExitCode;

#[flareapp::main(debug = false)]
fn main() -> impl std::process::Termination {
    ExitCode::SUCCESS
}
