#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    if let Some(argument) = std::env::args().nth(1) {
        let outcome = match argument.as_str() {
            "--patch-cursor" => {
                cursor_server::local_app::cursor_patch::CursorInstall::detected().apply()
            }
            "--unpatch-cursor" => {
                cursor_server::local_app::cursor_patch::CursorInstall::detected().unpatch()
            }
            _ => return cursor_byok_desktop::run(),
        };
        return match outcome {
            Ok(status) => {
                println!("{}", serde_json::to_string(&status).unwrap_or_default());
                std::process::ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    cursor_byok_desktop::run()
}
