use std::{
    env,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};

use crate::ingest::Sources;

#[derive(Debug, Parser)]
#[command(version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Serve the browser dashboard on this machine and index new replay exports.
    Serve(ServeArgs),
    /// Import existing replay exports and optionally watch for new ones.
    Import(ImportArgs),
    /// Print a JSON report for one replay.
    Analyze(AnalyzeArgs),
    /// Manage optional launch at login for the current account.
    Startup {
        #[command(subcommand)]
        action: crate::startup::StartupAction,
    },
}

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Loopback address on which to serve the dashboard.
    #[arg(long, env = "OSUDASH_BIND", default_value = "127.0.0.1:3000")]
    pub bind: SocketAddr,
    /// Use a Nuxt static build from this directory.
    #[arg(long, env = "OSUDASH_FRONTEND_DIR")]
    pub frontend_dir: Option<PathBuf>,
    /// Make this precomputed report available to the dashboard.
    #[arg(long, env = "OSUDASH_REPLAY_REPORT")]
    pub replay_report: Option<PathBuf>,
    #[command(flatten)]
    pub storage: StorageArgs,
    #[command(flatten)]
    pub maps: MapArgs,
    /// Analyze pending replay exports after the osu! process exits.
    #[arg(long, env = "OSUDASH_ANALYZE_AFTER_EXIT")]
    pub analyze_after_exit: bool,
    /// Also treat this process name as osu! for deferred analysis.
    #[arg(long, env = "OSUDASH_OSU_PROCESS", requires = "analyze_after_exit")]
    pub osu_process: Option<String>,
}

impl ServeArgs {
    pub fn from_environment() -> Result<Self> {
        #[derive(Parser)]
        struct Defaults {
            #[command(flatten)]
            args: ServeArgs,
        }
        Ok(Defaults::try_parse_from(["osudash"])?.args)
    }

    pub fn validate_bind(&self) -> Result<()> {
        ensure!(
            self.bind.ip().is_loopback(),
            "bind address must be loopback"
        );
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct ImportArgs {
    #[command(flatten)]
    pub storage: StorageArgs,
    /// Index the existing exports, then exit.
    #[arg(long)]
    pub once: bool,
}

#[derive(Debug, Args)]
pub struct AnalyzeArgs {
    /// Replay export in .osr format.
    pub replay: PathBuf,
    #[command(flatten)]
    pub maps: MapArgs,
    /// Include raw cursor frames and button states.
    #[arg(long)]
    pub frames: bool,
}

#[derive(Debug, Args)]
pub struct MapArgs {
    /// Exact .osu difficulty matched by checksum.
    #[arg(long, env = "OSUDASH_BEATMAP")]
    pub beatmap: Option<PathBuf>,
    /// Read-only osu!stable Songs directory to search for exact beatmaps.
    #[arg(long, env = "OSUDASH_SONGS")]
    pub songs: Option<PathBuf>,
    /// Read-only osu!lazer files directory to search for exact beatmaps.
    #[arg(long, env = "OSUDASH_LAZER_FILES")]
    pub lazer_files: Option<PathBuf>,
    /// Skip automatic discovery of the conventional lazer beatmap store in serve mode.
    #[arg(long, env = "OSUDASH_NO_LAZER_FILES", conflicts_with = "lazer_files")]
    pub no_lazer_files: bool,
}

impl MapArgs {
    pub fn with_default_lazer_files(mut self, sources: &Sources) -> Self {
        if self.no_lazer_files || self.lazer_files.is_some() {
            return self;
        }
        if let Some(default) = default_lazer_root().and_then(|path| path.canonicalize().ok())
            && sources
                .exports
                .as_deref()
                .is_some_and(|exports| exports.starts_with(&default))
        {
            let files = default.join("files");
            self.lazer_files = files.is_dir().then_some(files);
        }
        self
    }

    pub fn validated(mut self) -> Result<Self> {
        self.beatmap = self
            .beatmap
            .map(|path| validate_path(path, "beatmap", Path::is_file))
            .transpose()?;
        self.songs = self
            .songs
            .map(|path| validate_path(path, "Songs directory", Path::is_dir))
            .transpose()?;
        self.lazer_files = self
            .lazer_files
            .map(|path| validate_path(path, "lazer files directory", Path::is_dir))
            .transpose()?;
        Ok(self)
    }
}

#[derive(Debug, Args)]
pub struct StorageArgs {
    /// osu!lazer replay exports directory.
    #[arg(long, env = "OSU_REPLAY_PATH")]
    pub exports: Option<PathBuf>,
    /// Optional osu!stable Data/r replay directory.
    #[arg(long, env = "OSUDASH_STABLE_REPLAYS")]
    pub stable_replays: Option<PathBuf>,
    /// Local SQLite database file.
    #[arg(long, env = "OSUDASH_DB")]
    pub db: Option<PathBuf>,
    /// Import an existing osu!dash score-history.json into local history.
    #[arg(long, env = "OSUDASH_LEGACY_SCORES")]
    pub legacy_scores: Option<PathBuf>,
}

impl StorageArgs {
    pub fn replay_sources(&self) -> Result<Sources> {
        let exports = self
            .exports
            .clone()
            .or_else(|| env_path("NUXT_OSU_REPLAY_PATH"))
            .map(|path| validate_path(path, "replay exports directory", Path::is_dir))
            .transpose()?
            .or_else(default_exports);
        let stable_replays = self
            .stable_replays
            .clone()
            .map(|path| validate_path(path, "stable replay directory", Path::is_dir))
            .transpose()?;
        Ok(Sources {
            exports,
            stable_replays,
        })
    }

    pub fn database_path(&self) -> Result<PathBuf> {
        if let Some(path) = self.db.clone() {
            return Ok(path);
        }
        let config = match env::consts::OS {
            "macos" => home().map(|path| path.join("Library/Application Support")),
            "windows" => env_path("APPDATA"),
            _ => env_path("XDG_CONFIG_HOME").or_else(|| home().map(|path| path.join(".config"))),
        };
        Ok(config
            .context("cannot determine the local configuration directory, pass --db")?
            .join("osu-dash/replays.sqlite"))
    }
}

pub fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn home() -> Option<PathBuf> {
    env_path(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
}

fn default_exports() -> Option<PathBuf> {
    let root = default_lazer_root()?.canonicalize().ok()?;
    let exports = root.join("exports");
    match exports.canonicalize() {
        Ok(exports) if exports.is_dir() => Some(exports),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(exports),
        _ => None,
    }
}

fn default_lazer_root() -> Option<PathBuf> {
    match env::consts::OS {
        "macos" => home().map(|path| path.join("Library/Application Support/osu")),
        "windows" => env_path("APPDATA").map(|path| path.join("osu")),
        _ => env_path("XDG_DATA_HOME")
            .or_else(|| home().map(|path| path.join(".local/share")))
            .map(|path| path.join("osu")),
    }
}

fn validate_path(path: PathBuf, description: &str, check: fn(&Path) -> bool) -> Result<PathBuf> {
    let path = path
        .canonicalize()
        .with_context(|| format!("open the {description} at {}", path.display()))?;
    ensure!(check(&path), "invalid {description}: {}", path.display());
    Ok(path)
}
