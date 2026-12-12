use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, File, Metadata, OpenOptions};
use cap_tempfile::TempFile;

use crate::error::{McpError, Result};

const DIRECTORY: &str = ".amp";
const JSON: &str = "settings.json";
const JSONC: &str = "settings.jsonc";

#[derive(PartialEq, Eq)]
pub(super) struct Snapshot {
    pub(super) raw: String,
    pub(super) identity: String,
}

fn file_identity(file: &File, path: &Path) -> Result<String> {
    let io = |err| McpError::io(path.display().to_string(), err);
    let meta = file.metadata().map_err(io)?;
    // Birth time distinguishes recycled inode numbers without invalidating normal in-place edits.
    let generation = match meta.created() {
        Ok(created) => {
            let nanos = match created.into_std().duration_since(std::time::UNIX_EPOCH) {
                Ok(duration) => duration.as_nanos() as i128,
                Err(error) => -(error.duration().as_nanos() as i128),
            };
            format!("birth:{nanos}")
        }
        #[cfg(unix)]
        Err(_) => {
            use cap_std::fs::MetadataExt as _;
            // On filesystems without birth time, conservatively invalidate ownership on edits.
            format!("change:{}:{}", meta.ctime(), meta.ctime_nsec())
        }
        #[cfg(not(unix))]
        Err(error) => return Err(io(error)),
    };
    Ok(format!("{}:{}:{generation}", meta.dev(), meta.ino()))
}

fn read_file(mut file: File, path: &Path) -> Result<Snapshot> {
    let identity = file_identity(&file, path)?;
    let mut raw = String::new();
    file.read_to_string(&mut raw)
        .map_err(|err| McpError::io(path.display().to_string(), err))?;
    Ok(Snapshot { raw, identity })
}

/// Keep both the workspace and the loaded .amp directory open. Publishing uses
/// only names relative to that directory handle, never the ambient path.
pub(super) struct ProjectAmpSettings {
    path: PathBuf,
    workspace: Dir,
    directory: Option<Dir>,
}

impl ProjectAmpSettings {
    pub(super) fn open(workspace: &Path) -> Result<Self> {
        let path = workspace.join(DIRECTORY).join(JSON);
        let workspace = Dir::open_ambient_dir(workspace, ambient_authority())
            .map_err(|err| McpError::io(workspace.display().to_string(), err))?;
        let directory = Self::open_directory(&workspace, &path)?;
        Ok(Self {
            path,
            workspace,
            directory,
        })
    }

    fn open_directory(workspace: &Dir, path: &Path) -> Result<Option<Dir>> {
        let directory_path = path.with_file_name("");
        if present(workspace.symlink_metadata(DIRECTORY), &directory_path)?
            .is_some_and(|meta| meta.is_symlink())
        {
            return Err(McpError::AmpProjectSymlink {
                path: directory_path,
            });
        }
        present(workspace.open_dir_nofollow(DIRECTORY), &directory_path)
    }

    pub(super) fn read(&self) -> Result<Option<Snapshot>> {
        match &self.directory {
            Some(directory) => self.read_in(directory),
            None => Ok(None),
        }
    }

    fn read_in(&self, directory: &Dir) -> Result<Option<Snapshot>> {
        let json = present(directory.symlink_metadata(JSON), &self.path)?;
        if json.as_ref().is_some_and(Metadata::is_symlink) {
            return Err(McpError::AmpProjectSymlink {
                path: self.path.clone(),
            });
        }
        let jsonc = self.path.with_extension("jsonc");
        if present(directory.symlink_metadata(JSONC), &jsonc)?.is_some() {
            return Err(if json.is_some() {
                McpError::AmbiguousAmpSettings {
                    json: self.path.clone(),
                    jsonc,
                }
            } else {
                McpError::AmpJsoncSettings { path: jsonc }
            });
        }
        let mut opts = OpenOptions::new();
        opts.read(true).follow(FollowSymlinks::No);
        present(directory.open_with(JSON, &opts), &self.path)?
            .map(|file| read_file(file, &self.path))
            .transpose()
    }

    pub(super) fn save(&self, snapshot: Option<&Snapshot>, rendered: &str) -> Result<String> {
        let created;
        let directory = if let Some(directory) = &self.directory {
            directory
        } else {
            match self.workspace.create_dir(DIRECTORY) {
                Ok(()) => (),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(self.changed());
                }
                Err(err) => return Err(self.io(err)),
            }
            created =
                Self::open_directory(&self.workspace, &self.path)?.ok_or_else(|| self.changed())?;
            &created
        };

        let temp = stage(directory, &self.path, rendered)?;
        if self.read_in(directory)?.as_ref() != snapshot {
            return Err(self.changed());
        }
        // Detect a directory exchange where possible. Even if the name changes after this
        // comparison, the rename below still refers to the original directory handle.
        self.verify_directory(directory)?;
        let identity = publish(temp, Path::new(JSON), &self.path)?;
        self.verify_directory(directory)?;
        Ok(identity)
    }

    fn verify_directory(&self, directory: &Dir) -> Result<()> {
        let current =
            Self::open_directory(&self.workspace, &self.path)?.ok_or_else(|| self.changed())?;
        verify_directory_identity(&self.path, directory, &current)
    }

    fn changed(&self) -> McpError {
        McpError::AmpSettingsChanged {
            path: self.path.clone(),
        }
    }

    fn io(&self, err: io::Error) -> McpError {
        McpError::io(self.path.display().to_string(), err)
    }
}

pub(super) fn global_destination(path: &Path) -> Result<PathBuf> {
    let destination = canonicalize_allow_missing(path, &mut 40)?;
    // Project and global sync have independent ledgers and must not replace the same file.
    if destination
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(JSON))
        && destination
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name.eq_ignore_ascii_case(DIRECTORY))
    {
        return Err(McpError::AmpGlobalProjectDestination { path: destination });
    }
    Ok(destination)
}

fn canonicalize_allow_missing(path: &Path, links: &mut u32) -> Result<PathBuf> {
    if let Some(canonical) = present(path.canonicalize(), path)? {
        return Ok(canonical);
    }
    let Some((parent, name)) = path.parent().zip(path.file_name()) else {
        return Ok(path.to_path_buf());
    };
    let parent = canonicalize_allow_missing(parent, links)?;
    let candidate = parent.join(name);
    if present(candidate.symlink_metadata(), &candidate)?.is_some_and(|meta| meta.is_symlink()) {
        *links = links.checked_sub(1).ok_or_else(|| {
            McpError::io(
                path.display().to_string(),
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "too many Amp settings symlinks",
                ),
            )
        })?;
        let target = candidate
            .read_link()
            .map_err(|err| McpError::io(candidate.display().to_string(), err))?;
        return canonicalize_allow_missing(&parent.join(target), links);
    }
    Ok(candidate)
}

pub(super) fn read_global(path: &Path, destination: &Path) -> Result<Option<Snapshot>> {
    let jsonc = path.with_extension("jsonc");
    if present(jsonc.symlink_metadata(), &jsonc)?.is_some() {
        return Err(if present(path.symlink_metadata(), path)?.is_some() {
            McpError::AmbiguousAmpSettings {
                json: path.to_path_buf(),
                jsonc,
            }
        } else {
            McpError::AmpJsoncSettings { path: jsonc }
        });
    }
    present(std::fs::File::open(destination), destination)?
        .map(|file| read_file(File::from_std(file), destination))
        .transpose()
}

pub(super) fn save_global(
    path: &Path,
    destination: &Path,
    snapshot: Option<&Snapshot>,
    rendered: &str,
) -> Result<String> {
    let io = |err| McpError::io(path.display().to_string(), err);
    let Some((parent, name)) = destination.parent().zip(destination.file_name()) else {
        return Err(io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an Amp settings file",
        )));
    };
    xx::file::mkdirp(parent)?;
    let directory = Dir::open_ambient_dir(parent, ambient_authority()).map_err(io)?;
    let temp = stage(&directory, path, rendered)?;
    if global_destination(path)? != destination
        || read_global(path, destination)?.as_ref() != snapshot
    {
        return Err(McpError::AmpSettingsChanged {
            path: path.to_path_buf(),
        });
    }
    let verify = || {
        if global_destination(path)? != destination {
            return Err(McpError::AmpSettingsChanged {
                path: path.to_path_buf(),
            });
        }
        let current = Dir::open_ambient_dir(parent, ambient_authority()).map_err(io)?;
        verify_directory_identity(path, &directory, &current)
    };
    verify()?;
    let identity = publish(temp, Path::new(name), path)?;
    verify()?;
    Ok(identity)
}

fn publish(temp: TempFile<'_>, name: &Path, path: &Path) -> Result<String> {
    let io = |err| McpError::io(path.display().to_string(), err);
    // Read identity from the file we published, not whatever is at the pathname afterward.
    let file = temp.as_file().try_clone().map_err(io)?;
    temp.replace(name).map_err(io)?;
    file_identity(&file, path)
}

fn verify_directory_identity(path: &Path, original: &Dir, current: &Dir) -> Result<()> {
    let io = |err| McpError::io(path.display().to_string(), err);
    let original = original.dir_metadata().map_err(io)?;
    let current = current.dir_metadata().map_err(io)?;
    if (original.dev(), original.ino()) != (current.dev(), current.ino()) {
        return Err(McpError::AmpSettingsChanged {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

fn stage<'a>(directory: &'a Dir, path: &Path, rendered: &str) -> Result<TempFile<'a>> {
    let io = |err| McpError::io(path.display().to_string(), err);
    let mut temp = TempFile::new(directory).map_err(io)?;
    #[cfg(unix)]
    {
        use cap_std::fs::{Permissions, PermissionsExt};
        temp.as_file()
            .set_permissions(Permissions::from_mode(0o600))
            .map_err(io)?;
    }
    temp.write_all(rendered.as_bytes()).map_err(io)?;
    Ok(temp)
}

fn present<T>(result: io::Result<T>, path: &Path) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(McpError::io(path.display().to_string(), err)),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn global_publish_replaces_the_target_without_truncating_existing_readers_or_unlinking_settings()
     {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dotfiles.json");
        let path = dir.path().join(JSON);
        fs::write(&dest, "{}\n").unwrap();
        std::os::unix::fs::symlink(&dest, &path).unwrap();
        let mut old = fs::File::open(&path).unwrap();
        let new_settings = "{\"amp.showCosts\":false}\n";
        let destination = global_destination(&path).unwrap();
        let snapshot = read_global(&path, &destination).unwrap();
        let published = save_global(&path, &destination, snapshot.as_ref(), new_settings).unwrap();
        assert_eq!(
            read_global(&path, &destination).unwrap().unwrap().identity,
            published
        );
        assert!(path.is_symlink());
        assert_eq!(fs::read_to_string(&dest).unwrap(), new_settings);
        let mut old_text = String::new();
        old.read_to_string(&mut old_text).unwrap();
        assert_eq!(old_text, "{}\n");

        assert!(matches!(
            save_global(&path, &destination, snapshot.as_ref(), "not published"),
            Err(McpError::AmpSettingsChanged { .. })
        ));
        assert_eq!(fs::read_to_string(dest).unwrap(), new_settings);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
