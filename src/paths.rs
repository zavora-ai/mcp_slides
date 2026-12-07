//! Path confinement: every path a tool reads or writes resolves, symbolic links
//! and `..` included, to a location inside one of the allowed directories.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::config::ServerConfig;

/// Why a path was refused.
#[derive(Debug, Error)]
pub enum PathError {
    #[error(
        "no directory is allowed: set SLIDES_MCP_ALLOWED_DIRS or pass --allow-dir to name the \
         directories this server may use"
    )]
    NoAllowedDirectory,
    #[error(
        "'{path}' is outside the allowed directories ({allowed}); the user can allow another \
         directory with SLIDES_MCP_ALLOWED_DIRS or --allow-dir"
    )]
    OutsideAllowed { path: String, allowed: String },
    #[error("'{0}' does not exist")]
    NotFound(String),
    #[error("'{0}' is not a regular file")]
    NotAFile(String),
    #[error("'{0}' is a symbolic link; write to the file it points at directly")]
    Symlink(String),
    #[error(
        "'{0}' already exists and this deck did not open or write it; pass overwrite: true to \
         replace it, or choose another path"
    )]
    AlreadyExists(String),
    #[error("'{path}' must end in {expected}")]
    WrongExtension { path: String, expected: String },
    #[error("'{path}' is {size} bytes; the limit is {limit}")]
    TooLarge { path: String, size: u64, limit: u64 },
    #[error("'{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// Resolves and checks paths against a [`ServerConfig`]'s allowed directories.
pub struct PathPolicy<'a> {
    config: &'a ServerConfig,
}

impl<'a> PathPolicy<'a> {
    pub fn new(config: &'a ServerConfig) -> Self {
        Self { config }
    }

    /// A relative path is taken from the first allowed directory.
    fn absolute(&self, raw: &str) -> Result<PathBuf, PathError> {
        let first = self
            .config
            .allowed_dirs()
            .first()
            .ok_or(PathError::NoAllowedDirectory)?;
        let path = Path::new(raw);
        Ok(if path.is_absolute() {
            path.to_path_buf()
        } else {
            first.join(path)
        })
    }

    fn check_inside(&self, resolved: &Path, raw: &str) -> Result<(), PathError> {
        if self
            .config
            .allowed_dirs()
            .iter()
            .any(|dir| resolved.starts_with(dir))
        {
            Ok(())
        } else {
            Err(PathError::OutsideAllowed {
                path: raw.to_string(),
                allowed: self
                    .config
                    .allowed_dirs()
                    .iter()
                    .map(|d| d.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            })
        }
    }

    /// Resolve an existing regular file to read.
    pub fn resolve_read(&self, raw: &str) -> Result<PathBuf, PathError> {
        let path = self.absolute(raw)?;
        let resolved = std::fs::canonicalize(&path).map_err(|source| match source.kind() {
            std::io::ErrorKind::NotFound => PathError::NotFound(raw.to_string()),
            _ => PathError::Io {
                path: raw.to_string(),
                source,
            },
        })?;
        self.check_inside(&resolved, raw)?;
        let meta = std::fs::metadata(&resolved).map_err(|source| PathError::Io {
            path: raw.to_string(),
            source,
        })?;
        if !meta.is_file() {
            return Err(PathError::NotAFile(raw.to_string()));
        }
        Ok(resolved)
    }

    /// Resolve a file to create or, with `overwrite`, replace. The name must end
    /// in one of `extensions`, its folder must exist inside an allowed directory,
    /// and the file itself may not be a symbolic link.
    pub fn resolve_write(
        &self,
        raw: &str,
        extensions: &[&str],
        overwrite: bool,
    ) -> Result<PathBuf, PathError> {
        self.resolve_write_owned(raw, extensions, overwrite, &|_| false)
            .map(|(target, _)| target)
    }

    /// Like [`PathPolicy::resolve_write`], where an existing file for which `owned` is true —
    /// the file a deck was opened from, or one its handle wrote — may be replaced without
    /// `overwrite`. Returns the target and whether it replaces an existing file.
    pub fn resolve_write_owned(
        &self,
        raw: &str,
        extensions: &[&str],
        overwrite: bool,
        owned: &dyn Fn(&Path) -> bool,
    ) -> Result<(PathBuf, bool), PathError> {
        let path = self.absolute(raw)?;
        let extension_ok = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| extensions.iter().any(|x| e.eq_ignore_ascii_case(x)));
        if !extension_ok {
            return Err(PathError::WrongExtension {
                path: raw.to_string(),
                expected: extensions
                    .iter()
                    .map(|e| format!(".{e}"))
                    .collect::<Vec<_>>()
                    .join(" or "),
            });
        }
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(PathError::NotAFile(raw.to_string()));
        };
        let parent = std::fs::canonicalize(parent).map_err(|source| match source.kind() {
            std::io::ErrorKind::NotFound => PathError::NotFound(parent.display().to_string()),
            _ => PathError::Io {
                path: raw.to_string(),
                source,
            },
        })?;
        let target = parent.join(name);
        self.check_inside(&target, raw)?;
        match std::fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() => Err(PathError::Symlink(raw.to_string())),
            Ok(meta) if !meta.is_file() => Err(PathError::NotAFile(raw.to_string())),
            Ok(_) if !overwrite && !owned(&target) => {
                Err(PathError::AlreadyExists(raw.to_string()))
            }
            Ok(_) => Ok((target, true)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok((target, false)),
            Err(source) => Err(PathError::Io {
                path: raw.to_string(),
                source,
            }),
        }
    }
}

/// Read a resolved file, refusing one larger than `limit` bytes — counted as the
/// bytes arrive, so a file that grows after the size check is still bounded.
pub fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, PathError> {
    let display = path.display().to_string();
    let io = |source| PathError::Io {
        path: display.clone(),
        source,
    };
    let file = std::fs::File::open(path).map_err(io)?;
    let size = file.metadata().map_err(io)?.len();
    if size > limit {
        return Err(PathError::TooLarge {
            path: display,
            size,
            limit,
        });
    }
    let mut data = Vec::with_capacity(size as usize);
    file.take(limit.saturating_add(1))
        .read_to_end(&mut data)
        .map_err(io)?;
    if data.len() as u64 > limit {
        return Err(PathError::TooLarge {
            path: display,
            size: data.len() as u64,
            limit,
        });
    }
    Ok(data)
}

/// Write `bytes` to `target` through a temporary file in the same folder and a
/// rename, so a failed write never leaves a truncated file where a good one was.
pub fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), PathError> {
    let display = target.display().to_string();
    let parent = target.parent().unwrap_or(Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temp, target)
    })();
    result.map_err(|source| {
        let _ = std::fs::remove_file(&temp);
        PathError::Io {
            path: display,
            source,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "slides-paths-{tag}-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(std::fs::canonicalize(dir).unwrap())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn reads_and_writes_stay_inside_the_allowed_directory() {
        let allowed = Scratch::new("allowed");
        let outside = Scratch::new("outside");
        std::fs::write(allowed.0.join("deck.pptx"), b"x").unwrap();
        std::fs::write(outside.0.join("secret.pptx"), b"x").unwrap();
        let config = ServerConfig::with_allowed_dirs([allowed.0.as_path()]);
        let policy = PathPolicy::new(&config);

        assert!(
            policy.resolve_read("deck.pptx").is_ok(),
            "relative to the allowed dir"
        );
        let escape = format!(
            "{}/../{}/secret.pptx",
            allowed.0.display(),
            outside.0.file_name().unwrap().to_string_lossy()
        );
        assert!(matches!(
            policy.resolve_read(&escape),
            Err(PathError::OutsideAllowed { .. })
        ));
        assert!(matches!(
            policy.resolve_read(&outside.0.join("secret.pptx").display().to_string()),
            Err(PathError::OutsideAllowed { .. })
        ));
        assert!(matches!(
            policy.resolve_write("../escape.pptx", &["pptx"], false),
            Err(PathError::OutsideAllowed { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_cannot_lead_outside_or_be_written_through() {
        let allowed = Scratch::new("links");
        let outside = Scratch::new("target");
        std::fs::write(outside.0.join("secret.pptx"), b"x").unwrap();
        std::os::unix::fs::symlink(outside.0.join("secret.pptx"), allowed.0.join("link.pptx"))
            .unwrap();
        std::os::unix::fs::symlink(&outside.0, allowed.0.join("dir")).unwrap();
        let config = ServerConfig::with_allowed_dirs([allowed.0.as_path()]);
        let policy = PathPolicy::new(&config);

        assert!(matches!(
            policy.resolve_read("link.pptx"),
            Err(PathError::OutsideAllowed { .. })
        ));
        assert!(matches!(
            policy.resolve_write("dir/new.pptx", &["pptx"], true),
            Err(PathError::OutsideAllowed { .. })
        ));
        // A link inside the allowed directory that points inside it is still not
        // written through.
        std::fs::write(allowed.0.join("real.pptx"), b"x").unwrap();
        std::os::unix::fs::symlink(allowed.0.join("real.pptx"), allowed.0.join("alias.pptx"))
            .unwrap();
        assert!(matches!(
            policy.resolve_write("alias.pptx", &["pptx"], true),
            Err(PathError::Symlink(_))
        ));
    }

    #[test]
    fn writes_need_the_right_extension_and_overwrite_for_existing_files() {
        let allowed = Scratch::new("writes");
        std::fs::write(allowed.0.join("deck.pptx"), b"old").unwrap();
        let config = ServerConfig::with_allowed_dirs([allowed.0.as_path()]);
        let policy = PathPolicy::new(&config);

        assert!(matches!(
            policy.resolve_write("notes.txt", &["pptx"], true),
            Err(PathError::WrongExtension { .. })
        ));
        assert!(matches!(
            policy.resolve_write("deck.pptx", &["pptx"], false),
            Err(PathError::AlreadyExists(_))
        ));
        let target = policy.resolve_write("deck.pptx", &["pptx"], true).unwrap();
        write_atomic(&target, b"new").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(
            std::fs::read_dir(&allowed.0).unwrap().count(),
            1,
            "no temporary file is left behind"
        );
    }

    #[test]
    fn a_file_the_deck_owns_is_replaced_without_overwrite() {
        let allowed = Scratch::new("owned");
        std::fs::write(allowed.0.join("mine.pptx"), b"old").unwrap();
        std::fs::write(allowed.0.join("other.pptx"), b"old").unwrap();
        let config = ServerConfig::with_allowed_dirs([allowed.0.as_path()]);
        let policy = PathPolicy::new(&config);
        let mine = allowed.0.join("mine.pptx");
        let owned = |p: &Path| p == mine.as_path();
        assert_eq!(
            policy
                .resolve_write_owned("mine.pptx", &["pptx"], false, &owned)
                .unwrap(),
            (mine.clone(), true)
        );
        assert!(matches!(
            policy.resolve_write_owned("other.pptx", &["pptx"], false, &owned),
            Err(PathError::AlreadyExists(_))
        ));
        let (_, replaces) = policy
            .resolve_write_owned("new.pptx", &["pptx"], false, &owned)
            .unwrap();
        assert!(!replaces, "a new file replaces nothing");
    }

    #[test]
    fn reads_are_bounded_and_need_a_regular_file() {
        let allowed = Scratch::new("bounded");
        std::fs::write(allowed.0.join("big.pptx"), vec![0u8; 2048]).unwrap();
        std::fs::create_dir(allowed.0.join("folder.pptx")).unwrap();
        let config = ServerConfig::with_allowed_dirs([allowed.0.as_path()]);
        let policy = PathPolicy::new(&config);

        let big = policy.resolve_read("big.pptx").unwrap();
        assert!(matches!(
            read_bounded(&big, 1024),
            Err(PathError::TooLarge { size: 2048, .. })
        ));
        assert_eq!(read_bounded(&big, 4096).unwrap().len(), 2048);
        assert!(matches!(
            policy.resolve_read("folder.pptx"),
            Err(PathError::NotAFile(_))
        ));
    }

    #[test]
    fn no_allowed_directory_refuses_everything() {
        let config =
            ServerConfig::with_allowed_dirs([Path::new("/definitely/not/a/real/dir/for/slides")]);
        let policy = PathPolicy::new(&config);
        assert!(matches!(
            policy.resolve_read("deck.pptx"),
            Err(PathError::NoAllowedDirectory)
        ));
        assert!(matches!(
            policy.resolve_write("deck.pptx", &["pptx"], false),
            Err(PathError::NoAllowedDirectory)
        ));
    }
}
