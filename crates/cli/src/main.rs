//! `tvlink`, the command line client.

use anyhow::{Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use tvlink_core::ipc::{Request, Response, call};

/// Control an LG TV through the tvlink service
#[derive(Parser)]
#[command(version = tvlink_core::update::VERSION)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum Switch {
    On,
    Off,
}

#[derive(Subcommand)]
enum Command {
    /// Look for LG TVs on the network
    Discover,
    /// Pair with a TV; accept the prompt it shows
    Pair { host: String },
    /// Forget the paired TV
    Forget,
    /// Show the TV's state as JSON
    Status,
    /// Turn the TV on and wait until it is
    On,
    /// Turn the TV off
    Off,
    /// Blank or restore the panel, leaving the TV on
    Screen { state: Switch },
    /// Switch input, for example HDMI_1
    Input {
        id: String,
        /// Do not switch back by itself
        #[arg(short, long)]
        keep: bool,
    },
    Volume {
        #[arg(value_parser = clap::value_parser!(u8).range(0..=100))]
        level: u8,
    },
    Mute { state: Switch },
    /// Change settings, for example: set backlight=40 gamma=high2
    Set {
        /// Settings group on the TV: picture, sound, other, option, network
        #[arg(short, long, default_value = "picture")]
        category: String,
        /// Do not undo a change that could hide the screen
        #[arg(short, long)]
        keep: bool,
        #[arg(required = true, value_name = "KEY=VALUE")]
        values: Vec<String>,
    },
    /// Confirm a change that is about to be undone
    Keep,
    /// Undo unconfirmed changes now
    Undo,
    /// Set the addresses to wake, if pairing did not find them
    Mac {
        #[arg(required = true)]
        macs: Vec<String>,
    },
}

fn main() -> Result<()> {
    let request = match Cli::parse().command {
        Command::Discover => Request::Discover,
        Command::Pair { host } => {
            eprintln!("Accept the prompt on the TV with its remote...");
            Request::Pair { host }
        }
        Command::Forget => Request::Forget,
        Command::Status => Request::Status,
        Command::On => Request::PowerOn,
        Command::Off => Request::PowerOff,
        Command::Screen { state } => Request::Screen { on: matches!(state, Switch::On) },
        Command::Input { id, keep } => Request::SetInput { id, keep },
        Command::Volume { level } => Request::SetVolume { volume: level },
        Command::Mute { state } => Request::SetMute { mute: matches!(state, Switch::On) },
        Command::Set { category, keep, values } => {
            let mut parsed = tvlink_core::transport::SettingValues::new();
            for pair in values {
                let Some((key, value)) = pair.split_once('=') else {
                    bail!("expected KEY=VALUE, got {pair:?}");
                };
                let value = value.parse::<i64>().map_or_else(|_| value.into(), Into::into);
                parsed.insert(key.to_owned(), value);
            }
            Request::SetSettings { category, values: parsed, keep }
        }
        Command::Keep => Request::Keep,
        Command::Undo => Request::Undo,
        Command::Mac { macs } => Request::SetMacs { macs },
    };
    let guarded = matches!(request, Request::SetInput { .. } | Request::SetSettings { .. });
    match call(&request)? {
        Response::Done => {
            println!("ok");
            if let (true, Response::Status(status)) = (guarded, call(&Request::Status)?)
                && let Some(seconds) = status.undo_in
            {
                println!("This will be undone in {seconds} s unless you run: tvlink keep");
            }
        }
        Response::Status(status) => println!("{}", serde_json::to_string_pretty(&status)?),
        Response::Discovered(found) if found.is_empty() => {
            println!("No LG TV answered. It must be on and on the same network.");
        }
        Response::Discovered(found) => {
            for tv in found {
                println!("{}\t{}", tv.host, tv.name);
            }
        }
        Response::Error(e) => bail!(e),
    }
    Ok(())
}
