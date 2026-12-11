//! What the app was started to do, from its command line.
//!
//! - `Petribox` opens the picker.
//! - `Petribox run <system> [options]` starts that system with the same
//!   options as `petri run`.
//! - `Petribox view <id>` shows a sandbox that is already running.

use clap::{Parser, Subcommand};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    Picker,
    Run(RunArgs),
    View { id: String },
}

/// The hardware and network options of `petri run`.
#[derive(clap::Args, Clone, Debug, Default, PartialEq, Eq)]
pub struct RunArgs {
    /// A system name such as ubuntu, or a config file
    pub target: String,
    /// How many CPUs the guest gets
    #[arg(long)]
    pub cpus: Option<u32>,
    /// Guest memory, for example 4G or 2048M
    #[arg(long)]
    pub memory: Option<String>,
    /// The CPU name the guest sees
    #[arg(long)]
    pub cpu_name: Option<String>,
    /// Screen size, for example 1920x1080
    #[arg(long)]
    pub display: Option<String>,
    /// Give the guest no network
    #[arg(long, conflicts_with = "net")]
    pub no_net: bool,
    /// internet (the default), none or host
    #[arg(long, value_parser = ["internet", "none", "host"])]
    pub net: Option<String>,
    /// Keep this sandbox's disk under this name
    #[arg(long)]
    pub keep: Option<String>,
}

#[derive(Parser)]
#[command(name = "Petribox", version)]
struct Cli {
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Start a sandbox and show it
    Run(RunArgs),
    /// Show a sandbox that is already running
    View {
        /// The sandbox's id, as `petri list` shows it
        id: String,
    },
}

/// The mode for the app's whole command line, program name first. The error
/// is the text to show the user.
pub fn parse(args: &[String]) -> Result<Mode, String> {
    let cli = Cli::try_parse_from(args).map_err(|e| e.to_string())?;
    Ok(match cli.action {
        None => Mode::Picker,
        Some(Action::Run(run)) => Mode::Run(run),
        Some(Action::View { id }) => Mode::View { id },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_of(args: &[&str]) -> Result<Mode, String> {
        let mut all = vec!["Petribox".to_string()];
        all.extend(args.iter().map(|a| a.to_string()));
        parse(&all)
    }

    #[test]
    fn no_arguments_open_the_picker() {
        assert_eq!(parse_of(&[]), Ok(Mode::Picker));
    }

    #[test]
    fn run_takes_the_same_options_as_petri_run() {
        let mode = parse_of(&[
            "run",
            "ubuntu",
            "--cpus",
            "4",
            "--memory",
            "4G",
            "--cpu-name",
            "Some CPU",
            "--display",
            "1280x720",
            "--net",
            "host",
            "--keep",
            "dev-box",
        ]);
        assert_eq!(
            mode,
            Ok(Mode::Run(RunArgs {
                target: "ubuntu".into(),
                cpus: Some(4),
                memory: Some("4G".into()),
                cpu_name: Some("Some CPU".into()),
                display: Some("1280x720".into()),
                no_net: false,
                net: Some("host".into()),
                keep: Some("dev-box".into()),
            }))
        );
        assert!(parse_of(&["run", "ubuntu", "--no-net", "--net", "host"]).is_err());
        assert!(parse_of(&["run", "ubuntu", "--net", "wifi"]).is_err());
    }

    #[test]
    fn view_needs_an_id() {
        assert_eq!(
            parse_of(&["view", "ab12cd34"]),
            Ok(Mode::View {
                id: "ab12cd34".into()
            })
        );
        let error = parse_of(&["view"]).unwrap_err();
        assert!(error.contains("<ID>"), "{error}");
    }
}
