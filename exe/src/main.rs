use std::{net::SocketAddr, path::PathBuf};

use clap::{
    Parser,
    builder::{
        Styles,
        styling::{AnsiColor, Effects, Style},
    },
    value_parser,
};

use crate::game::GameState;

mod connection;
mod conversion;
mod game;
mod hud;
mod loadout;
mod lockstep_speed;
mod match_clock;
mod meshes;
mod mutators;
mod playback;
mod rendering;
mod state_setting;

/// The default port that we can use to talk to RLBot
const RLBOT_PORT: u16 = 23233;

pub const HEADER: Style = AnsiColor::BrightGreen.on_default().effects(Effects::BOLD);
pub const USAGE: Style = AnsiColor::BrightGreen.on_default().effects(Effects::BOLD);
pub const LITERAL: Style = AnsiColor::BrightCyan.on_default().effects(Effects::BOLD);
pub const PLACEHOLDER: Style = AnsiColor::Cyan.on_default();

pub const CLAP_STYLING: Styles = Styles::styled()
    .header(HEADER)
    .usage(USAGE)
    .literal(LITERAL)
    .placeholder(PLACEHOLDER);

#[derive(Parser, Debug)]
#[command(version, about, styles=CLAP_STYLING)]
struct CliArgs {
    #[arg(long)]
    /// Run without rendering the game
    headless: bool,
    #[arg(long, conflicts_with = "headless")]
    /// Connect to a viewer at this address without starting it
    viewer_addr: Option<SocketAddr>,
    #[arg(long)]
    /// Wait for bot inputs before each tick
    lockstep: bool,
    #[arg(long, value_parser = value_parser!(u16).range(1..), default_value_t = RLBOT_PORT)]
    /// The port to connect to RLBot on
    rlbot_port: u16,
    #[arg(short, long)]
    /// Load collision meshes from this directory instead of the embedded meshes
    meshes: Option<PathBuf>,
    #[arg(long)]
    /// Enable debug info when loading collision meshes
    debug_mesh_init: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args = CliArgs::parse();
    let silent = !args.debug_mesh_init;
    match &args.meshes {
        Some(folder) => {
            rocketsim::init(folder, silent).expect("Failed to load collision meshes");
        }
        None => meshes::init(silent).expect("Failed to load embedded collision meshes"),
    }

    GameState::new(args).await.run().await;
}
