//! Easy MCP: the TUI that decides what an agent may do, and the MCP endpoint it serves.
//!
//! `easy-mcp` (or `easy-mcp tui`) opens the terminal interface. While it runs it serves the MCP
//! endpoint on localhost - one path per part (`github`, `draw_image`, `3dmodel`) - so the agent talks
//! to the TUI directly and no `serve` process piles up. `connect [part]` registers those parts
//! in OpenCode's config, `disconnect [part]` removes them.

mod audit;
mod config;
mod github;
mod git;
mod http;
mod mcp;
mod media;
mod opencode;
mod otp;
mod paths;
mod providers;
mod totp;
mod tools_guide;
mod tui;

const USAGE: &str = "\
usage: easy-mcp [tui|connect|disconnect] [part] [--project]

  tui          open the terminal UI (the default), which also serves the MCP endpoint
  connect      register the parts in OpenCode's config
  disconnect   remove the parts from OpenCode's config
  part         github, draw_image, 3dmodel (default: every part)
  --project    use the project config instead of the global one

  -h, --help     show this help
  -V, --version  show the version
";

/// One run of the program, parsed from its arguments.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Tui,
    Connect(Option<config::Part>, opencode::Target),
    Disconnect(Option<config::Part>, opencode::Target),
    Help,
    Version,
}

fn main() {
    let command = match parse_args(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    match command {
        Command::Tui => run_tui(),
        Command::Help => print!("{}", USAGE),
        Command::Version => println!("easy-mcp {}", env!("CARGO_PKG_VERSION")),
        Command::Connect(part, target) => connect_or_disconnect(true, part, target),
        Command::Disconnect(part, target) => connect_or_disconnect(false, part, target),
    }
}

/// Every argument is accounted for: an extra one is a mistake, not something to ignore.
fn parse_args(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<Command, String> {
    let Some(command) = args.next() else {
        return Ok(Command::Tui);
    };
    let command = command.to_string_lossy().into_owned();
    match command.as_str() {
        "tui" => {
            no_extra(&mut args)?;
            Ok(Command::Tui)
        }
        "-h" | "--help" => {
            no_extra(&mut args)?;
            Ok(Command::Help)
        }
        "-V" | "--version" => {
            no_extra(&mut args)?;
            Ok(Command::Version)
        }
        "connect" | "disconnect" => {
            // No part named: every part, which is what a first setup wants.
            let mut part = None;
            let mut target = opencode::Target::Auto;
            for argument in args {
                let text = argument.to_string_lossy();
                match text.as_ref() {
                    "--project" => target = opencode::Target::Project,
                    "--global" => target = opencode::Target::Auto,
                    id if part.is_some() => return Err(format!("unexpected argument: {id}\n{}", USAGE.trim_end())),
                    id => match config::Part::from_id(id) {
                        Some(named) => part = Some(named),
                        None => return Err(format!("unknown part: {id}\nusage: easy-mcp {command} [{}]", part_ids())),
                    },
                }
            }
            if command == "connect" {
                Ok(Command::Connect(part, target))
            } else {
                Ok(Command::Disconnect(part, target))
            }
        }
        _ => Err(format!("unknown command: {command}\nusage: easy-mcp [tui|connect|disconnect] (no argument opens the TUI)")),
    }
}

fn no_extra(args: &mut impl Iterator<Item = std::ffi::OsString>) -> Result<(), String> {
    match args.next() {
        Some(extra) => Err(format!("unexpected argument: {}\n{}", extra.to_string_lossy(), USAGE.trim_end())),
        None => Ok(()),
    }
}

fn connect_or_disconnect(connect: bool, part: Option<config::Part>, target: opencode::Target) {
    let port = config::load().port;
    let result = if connect { opencode::connect(port, part, target) } else { opencode::disconnect(part, target) };
    match result {
        Ok(message) => println!("{message}"),
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
}

fn run_tui() {
    if let Err(message) = tui::run() {
        eprintln!("{message}");
        std::process::exit(1);
    }
}

fn part_ids() -> String {
    config::Part::ALL.iter().map(|part| part.id()).collect::<Vec<_>>().join("|")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn parse(args: &[&str]) -> Result<Command, String> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn the_command_line_parses() {
        assert_eq!(parse(&[]), Ok(Command::Tui));
        assert_eq!(parse(&["tui"]), Ok(Command::Tui));
        assert_eq!(parse(&["--help"]), Ok(Command::Help));
        assert_eq!(parse(&["-V"]), Ok(Command::Version));
        assert_eq!(parse(&["connect"]), Ok(Command::Connect(None, opencode::Target::Auto)));
        assert_eq!(parse(&["connect", "github"]), Ok(Command::Connect(Some(config::Part::GitHub), opencode::Target::Auto)));
        assert_eq!(parse(&["disconnect", "draw_image"]), Ok(Command::Disconnect(Some(config::Part::Draw), opencode::Target::Auto)));
        // --project picks the project config; --global (the default) the global one.
        assert_eq!(parse(&["connect", "--project"]), Ok(Command::Connect(None, opencode::Target::Project)));
        assert_eq!(parse(&["connect", "github", "--project"]), Ok(Command::Connect(Some(config::Part::GitHub), opencode::Target::Project)));
        assert_eq!(parse(&["disconnect", "--project", "3dmodel", "--global"]), Ok(Command::Disconnect(Some(config::Part::Models), opencode::Target::Auto)));
        assert!(parse(&["connect", "nope"]).is_err());
        assert!(parse(&["nope"]).is_err());
    }

    #[test]
    fn arguments_after_the_command_are_refused() {
        for args in [&["tui", "extra"][..], &["connect", "github", "extra"], &["disconnect", "github", "extra"], &["--help", "extra"]] {
            let error = parse(args).expect_err("extra argument");
            assert!(error.contains("unexpected argument"), "{args:?}: {error}");
        }
    }
}
