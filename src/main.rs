// SPDX-License-Identifier: GPL-3.0-or-later
use std::{path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use niri_bridge::{bridge, capture_probe, doctor, geometry::Layout, identity, net_probe};

#[derive(Parser)]
#[command(
    version,
    about = "Development tools for Niri keyboard and pointer sharing"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Select the only USB phone. ADB is opt-in for phones without accessory HID.
    PhonePair {
        #[arg(long)]
        config: PathBuf,
        #[arg(long, conflicts_with = "lan")]
        adb: bool,
        #[arg(long, requires = "fingerprint")]
        lan: Option<std::net::Ipv4Addr>,
        #[arg(long, requires = "lan")]
        fingerprint: Option<String>,
    },
    /// Verify a phone connection. Exercise only the companion app's test surface.
    PhoneProbe {
        #[arg(long)]
        config: PathBuf,
        #[arg(long, default_value_t=12, value_parser=clap::value_parser!(u16).range(1..=120))]
        seconds: u16,
        #[arg(long)]
        exercise: bool,
    },
    /// Structured configuration operations used by the desktop application.
    Manage {
        #[command(subcommand)]
        action: niri_bridge::manager::Command,
    },
    /// Verify actual uinput delivery inside a bounded capture owned by this application.
    VerifyInput(niri_bridge::verify_input::Options),
    #[command(hide = true)]
    VerifyInputWorker(niri_bridge::verify_input::Options),
    /// Validate a bridge configuration and its identities without opening input devices.
    CheckConfig {
        #[arg(long)]
        config: PathBuf,
    },
    /// Read the active graphical session's lock state without changing it.
    CheckSession,
    /// Restore selected physical touchpads after a stopped legacy backend. Changes input state.
    RestoreInput {
        #[arg(long)]
        config: PathBuf,
    },
    /// Run the paired keyboard and pointer bridge in the current graphical session.
    Run {
        #[arg(long)]
        config: PathBuf,
    },
    /// Create a new application identity (never overwrites existing credentials).
    IdentityInit {
        #[arg(long)]
        directory: PathBuf,
        #[arg(long)]
        name: String,
    },
    /// Verify a paired TLS connection without capturing or injecting input.
    NetTest {
        #[command(subcommand)]
        mode: net_probe::Mode,
    },
    /// Opt-in desktop experiment: captures input on an edge, Escape or timeout returns control.
    CaptureTest(capture_probe::Options),
    #[command(hide = true)]
    ProbeCapture(capture_probe::Options),
    #[command(hide = true)]
    ProbeWayland,
    /// Read active output metadata without opening input devices.
    Outputs,
    /// Inspect interfaces and permissions without capturing or injecting input.
    Doctor {
        /// Print a structured report suitable for sharing (no device serials or hostnames).
        #[arg(long)]
        json: bool,
    },
    /// Validate a proposed logical screen boundary map. Does not apply configuration.
    CheckLayout { path: PathBuf },
}

fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::PhonePair {
            config,
            adb,
            lan,
            fingerprint,
        } => niri_bridge::phone::pair(&config, adb, lan, fingerprint)?,
        Command::PhoneProbe {
            config,
            seconds,
            exercise,
        } => niri_bridge::phone::probe(&config, seconds, exercise)?,
        Command::Manage { action } => niri_bridge::manager::run(action),
        Command::VerifyInput(options) => println!(
            "{}",
            serde_json::to_string_pretty(&niri_bridge::verify_input::run(options)?)?
        ),
        Command::VerifyInputWorker(options) => println!(
            "{}",
            serde_json::to_string(&niri_bridge::verify_input::worker(options)?)?
        ),
        Command::CheckConfig { config } => {
            let config = bridge::Config::load(&config)?;
            if let bridge::Connection::Connect { address } = &config.connection {
                niri_bridge::transport::validate_peer_address(address)?;
            }
            let identity =
                niri_bridge::transport::Identity::load(&config.certificate, &config.private_key)?;
            let peer = niri_bridge::pairing::selected_certificate(&config)?;
            niri_bridge::transport::client_config(&identity, peer.clone())?;
            niri_bridge::transport::server_config(&identity, peer)?;
            println!(
                "Configuration and paired identities are valid. No input devices were opened."
            );
        }
        Command::CheckSession => println!(
            "Session state: {:?}",
            niri_bridge::session::check_current()?
        ),
        Command::RestoreInput { config } => {
            let config = bridge::Config::load(&config)?;
            if let Ok(path) = niri_bridge::control::socket_path() {
                anyhow::ensure!(
                    std::os::unix::net::UnixStream::connect(path).is_err(),
                    "Stop NiriBridge before restoring local touchpad input"
                );
            }
            let restored = if config.native_touchpads {
                niri_bridge::touchpad::restore_local_inputs(&config.activity_devices)?
            } else {
                0
            };
            println!("Restored {restored} selected physical touchpad(s).");
        }
        Command::Run { config } => bridge::run(bridge::Config::load(&config)?)?,
        Command::IdentityInit { directory, name } => {
            identity::create(&directory, &name)?;
            println!(
                "Local identity created. Keep the private key on this device; share only identity.pem with the paired device."
            );
        }
        Command::NetTest { mode } => net_probe::run(mode)?,
        Command::CaptureTest(options) => println!(
            "{}",
            serde_json::to_string_pretty(&capture_probe::run(options)?)?
        ),
        Command::ProbeCapture(options) => println!(
            "{}",
            serde_json::to_string(&capture_probe::worker(options)?)?
        ),
        Command::Outputs => println!(
            "{}",
            serde_json::to_string(&niri_bridge::desktop::outputs()?)?
        ),
        Command::ProbeWayland => doctor::print_wayland_probe()?,
        Command::Doctor { json } => {
            let report = doctor::inspect();
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("{}", report.summary());
            }
        }
        Command::CheckLayout { path } => {
            let text = std::fs::read_to_string(path)?;
            let layout: Layout = toml::from_str(&text)?;
            layout.validate()?;
            println!("Layout is valid; no desktop settings were changed.");
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("niri-bridge: {error}");
            ExitCode::FAILURE
        }
    }
}
