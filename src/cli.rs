use clap::Parser;
use std::path::PathBuf;

#[derive(Parser, Debug, Clone)]
#[command(
    name = "grav-aria2-tui",
    author = "Antigravity",
    version,
    about = "BitTorrent TUI management interface for aria2c"
)]
pub struct Cli {
    /// Root directory for torrent downloads and .torrent/ metadata
    #[arg(short = 'd', long = "dir", value_name = "PATH", default_value = ".")]
    pub dir: PathBuf,

    /// Optional aria2c JSON-RPC endpoint URL (auto-selects a free local port if omitted)
    #[arg(long = "rpc-url", value_name = "URL")]
    pub rpc_url: Option<String>,

    /// Optional aria2c RPC secret token
    #[arg(long = "rpc-secret", value_name = "TOKEN")]
    pub rpc_secret: Option<String>,

    /// Path to aria2c binary executable
    #[arg(long = "aria2-bin", default_value = "aria2c")]
    pub aria2_bin: String,
}
