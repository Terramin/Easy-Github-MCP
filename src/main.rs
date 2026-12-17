//! github-mcp: a stdio MCP server for GitHub work, and the TUI that says what it may do.
//!
//! `github-mcp` (or `github-mcp serve`) speaks MCP on stdin/stdout for an agent; `github-mcp tui`
//! opens the terminal interface that manages the sign-in, permissions, allowlist and limits the
//! server reads on every call.

mod audit;
mod config;
mod github;
mod mcp;
mod opencode;
mod otp;
mod processes;
mod totp;
mod tray;
mod tui;

fn main() {
    match std::env::args().nth(1).as_deref() {
        // The TUI is what a person opening the app expects; the MCP server is what a client
        // starts explicitly - see connect() in opencode.rs, which registers it with `serve`.
        None | Some("tui") => {
            if let Err(message) = tui::run() {
                eprintln!("{message}");
                std::process::exit(1);
            }
        }
        Some("serve") => mcp::serve(),
        Some("tray") => {
            if let Err(message) = tray::run() {
                eprintln!("{message}");
                std::process::exit(1);
            }
        }
        Some(command @ ("connect" | "disconnect")) => {
            let result = if command == "connect" {
                opencode::connect(&std::env::current_exe().unwrap_or_default())
            } else {
                opencode::disconnect()
            };
            match result {
                Ok(message) => println!("{message}"),
                Err(message) => {
                    eprintln!("{message}");
                    std::process::exit(1);
                }
            }
        }
        Some(other) => {
            eprintln!("unknown command: {other}\nusage: github-mcp [tui|serve|tray|connect|disconnect] (no argument opens the TUI)");
            std::process::exit(2);
        }
    }
}
