//! Server configuration: which directories the tools may read and write, and
//! how large an input may be.

use std::path::{Path, PathBuf};

use zavora_slide::PackageLimits;

/// Environment variable listing the directories the server may use, separated
/// like `PATH` (`:` on Unix, `;` on Windows).
pub const ALLOWED_DIRS_ENV: &str = "SLIDES_MCP_ALLOWED_DIRS";

/// Limits and file-system scope for one server.
///
/// ```
/// use slides_mcp_server::config::ServerConfig;
///
/// let dir = std::env::temp_dir();
/// let config = ServerConfig::with_allowed_dirs([dir.as_path()]);
/// assert_eq!(config.allowed_dirs().len(), 1);
/// ```
#[derive(Debug, Clone)]
pub struct ServerConfig {
    allowed_dirs: Vec<PathBuf>,
    /// Largest `.pptx` file `open_presentation` reads, in bytes.
    pub max_deck_bytes: u64,
    /// Largest image file `add_image` and `set_background` read, in bytes.
    pub max_image_bytes: u64,
    /// Largest decoded PNG `diff_slide_render` accepts for each side, in bytes.
    pub max_render_input_bytes: usize,
    /// Bounds on the decompressed package an opened deck may expand to.
    pub package_limits: PackageLimits,
}

impl ServerConfig {
    /// Scope the server to `dirs`. A directory that does not exist or cannot be
    /// resolved is skipped with a warning; with none left, every file tool fails.
    pub fn with_allowed_dirs<'a>(dirs: impl IntoIterator<Item = &'a Path>) -> Self {
        let allowed_dirs = dirs
            .into_iter()
            .filter_map(|dir| match std::fs::canonicalize(dir) {
                Ok(resolved) if resolved.is_dir() => Some(resolved),
                Ok(_) => {
                    tracing::warn!(dir = %dir.display(), "allowed path is not a directory; skipped");
                    None
                }
                Err(err) => {
                    tracing::warn!(dir = %dir.display(), error = %err, "allowed directory cannot be resolved; skipped");
                    None
                }
            })
            .collect();
        Self {
            allowed_dirs,
            max_deck_bytes: 256 * 1024 * 1024,
            max_image_bytes: 32 * 1024 * 1024,
            max_render_input_bytes: 32 * 1024 * 1024,
            package_limits: PackageLimits {
                max_entries: 20_000,
                max_part_size: 256 * 1024 * 1024,
                max_total_size: 1024 * 1024 * 1024,
            },
        }
    }

    /// The directories named by `SLIDES_MCP_ALLOWED_DIRS`, or else the current
    /// directory — unless that is the file-system root, which a client launching
    /// the server from `/` would otherwise expose whole. Then no directory is
    /// allowed until one is configured.
    pub fn from_env() -> Self {
        Self::from_env_and_args(&[])
    }

    /// Like [`ServerConfig::from_env`], with `extra` directories (from
    /// `--allow-dir`) taking the place of the default when given.
    pub fn from_env_and_args(extra: &[PathBuf]) -> Self {
        let mut dirs: Vec<PathBuf> = std::env::var_os(ALLOWED_DIRS_ENV)
            .map(|value| {
                std::env::split_paths(&value)
                    .filter(|p| !p.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        dirs.extend(extra.iter().cloned());
        if dirs.is_empty() {
            match std::env::current_dir() {
                Ok(cwd) if cwd.parent().is_some() => dirs.push(cwd),
                Ok(_) => tracing::warn!(
                    "the working directory is the file-system root; no directory is allowed \
                     until {ALLOWED_DIRS_ENV} or --allow-dir names one"
                ),
                Err(err) => {
                    tracing::warn!(error = %err, "no working directory; no directory is allowed")
                }
            }
        }
        Self::with_allowed_dirs(dirs.iter().map(PathBuf::as_path))
    }

    /// The resolved directories the tools may read and write.
    pub fn allowed_dirs(&self) -> &[PathBuf] {
        &self.allowed_dirs
    }
}
