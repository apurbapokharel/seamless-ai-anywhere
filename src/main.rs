use sai::claude_store;
use sai::machine::{LocalMachine, Machine};
use sai::ui::App;
use std::process::ExitCode;

fn main() -> ExitCode {
    let Some(home) = std::env::var_os("HOME") else {
        eprintln!("sai: HOME is not set");
        return ExitCode::FAILURE;
    };
    let machine = LocalMachine::new(home);
    let sessions = match claude_store::list_sessions(&machine) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("sai: cannot read Claude conversations: {e}");
            return ExitCode::FAILURE;
        }
    };
    let app = App::new(machine.name().to_string(), sessions);
    let result = ratatui::run(|terminal| app.run(terminal));
    if let Err(e) = result {
        eprintln!("sai: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
