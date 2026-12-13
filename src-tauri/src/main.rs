// Console subsystem ALWAYS (Step 13 fix): the old
// `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` made
// release builds GUI-subsystem binaries, so `katana start` in a terminal
// returned the prompt instantly with no output (the shell never waits for a
// GUI-subsystem process) while the gateway silently ran in the background.
// The CLI is the primary interface; GUI launches simply drop the inherited
// console below so Explorer launches don't leave a stray black window.

fn main() {
    // Dual-mode entry point: no args -> GUI desktop app; any subcommand -> headless CLI.
    if std::env::args().count() > 1 {
        katana_lib::cli::attach_parent_console();
        std::process::exit(katana_lib::cli::run_cli());
    }
    // GUI mode: release the console the console-subsystem binary inherited.
    // Launched from Explorer this closes the auto-created black window;
    // launched from a terminal the shell's window stays (it owns its console).
    #[cfg(windows)]
    {
        extern "system" {
            fn FreeConsole() -> i32;
        }
        unsafe {
            FreeConsole();
        }
    }
    katana_lib::run()
}


