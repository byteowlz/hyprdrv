use std::process::ExitCode;

fn main() -> ExitCode {
    if let Err(message) = hyprdrv::run(Default::default()) {
        eprintln!("hyprdrv: {message}");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
