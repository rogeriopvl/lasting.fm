mod auth;
mod clock;
mod daemon;
mod keychain;
mod lastfm;
mod listener;
mod log;
mod paths;
mod queue;
mod scrobble;
mod submit;
mod worker;

use std::process::ExitCode;

use objc2::MainThreadMarker;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
Scrobbles Apple Music plays to Last.fm.

Usage: lastingfm <command> [options]

Commands:
  run [-v] [--dump-events]   Run the daemon in the foreground
  auth                       Log in to Last.fm
  install                    Install and start the LaunchAgent
  uninstall [--purge]        Stop and remove the LaunchAgent
  status                     Show daemon, auth and queue status

Options:
  -h, --help                 Show this help
  -V, --version              Show the version";

enum Command {
    Run { verbose: bool, dump_events: bool },
    Auth,
    Help,
    Version,
    NotImplemented(&'static str),
}

fn parse(args: &[String]) -> Result<Command, String> {
    let Some((cmd, rest)) = args.split_first() else {
        return Err("missing command".into());
    };
    let no_options = |name: &'static str| match rest.first() {
        None => Ok(Command::NotImplemented(name)),
        Some(arg) => Err(format!("unexpected argument '{arg}' for '{name}'")),
    };
    match cmd.as_str() {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "-V" | "--version" => Ok(Command::Version),
        "run" => {
            let (mut verbose, mut dump_events) = (false, false);
            for arg in rest {
                match arg.as_str() {
                    "-v" | "--verbose" => verbose = true,
                    "--dump-events" => dump_events = true,
                    _ => return Err(format!("unexpected argument '{arg}' for 'run'")),
                }
            }
            Ok(Command::Run {
                verbose,
                dump_events,
            })
        }
        "auth" => match rest.first() {
            None => Ok(Command::Auth),
            Some(arg) => Err(format!("unexpected argument '{arg}' for 'auth'")),
        },
        "install" => no_options("install"),
        "status" => no_options("status"),
        "uninstall" => match rest {
            [] => Ok(Command::NotImplemented("uninstall")),
            [flag] if flag == "--purge" => Ok(Command::NotImplemented("uninstall")),
            [arg, ..] => Err(format!("unexpected argument '{arg}' for 'uninstall'")),
        },
        other => Err(format!("unknown command '{other}'")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse(&args) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("lastingfm: {msg} (see 'lastingfm --help')");
            return ExitCode::from(2);
        }
    };
    match command {
        Command::Auth => auth::run(),
        Command::Help => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Command::Version => {
            println!("lastingfm {VERSION}");
            ExitCode::SUCCESS
        }
        Command::NotImplemented(name) => {
            eprintln!("lastingfm: '{name}' is not implemented yet");
            ExitCode::from(1)
        }
        Command::Run {
            verbose,
            dump_events,
        } => {
            if verbose {
                log::set_level(log::Level::Debug);
            }
            let Some(mtm) = MainThreadMarker::new() else {
                eprintln!("lastingfm: must run on the main thread");
                return ExitCode::from(1);
            };
            daemon::run(mtm, dump_events)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Command, String> {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn parses_run_flags() {
        assert!(matches!(
            p(&["run", "-v", "--dump-events"]),
            Ok(Command::Run {
                verbose: true,
                dump_events: true
            })
        ));
        assert!(matches!(
            p(&["run"]),
            Ok(Command::Run {
                verbose: false,
                dump_events: false
            })
        ));
    }

    #[test]
    fn rejects_bad_usage() {
        assert!(p(&[]).is_err());
        assert!(p(&["nope"]).is_err());
        assert!(p(&["run", "--bogus"]).is_err());
        assert!(p(&["status", "x"]).is_err());
        assert!(p(&["uninstall", "--purge", "x"]).is_err());
    }
}
