use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, Metadata, OpenOptions};
use cap_tempfile::TempFile;

use crate::error::{McpError, Result};

const DIRECTORY: &str = ".amp";
const JSON: &str = "settings.json";
const JSONC: &str = "settings.jsonc";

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

    pub(super) fn read(&self) -> Result<Option<String>> {
        match &self.directory {
            Some(directory) => self.read_in(directory),
            None => Ok(None),
        }
    }

    fn read_in(&self, directory: &Dir) -> Result<Option<String>> {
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
        let Some(mut file) = present(directory.open_with(JSON, &opts), &self.path)? else {
            return Ok(None);
        };
        let mut raw = String::new();
        file.read_to_string(&mut raw).map_err(|err| self.io(err))?;
        Ok(Some(raw))
    }

    pub(super) fn save(&self, snapshot: Option<&str>, rendered: &str) -> Result<()> {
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

        let mut temp = TempFile::new(directory).map_err(|err| self.io(err))?;
        #[cfg(unix)]
        {
            use cap_std::fs::{Permissions, PermissionsExt};
            temp.as_file()
                .set_permissions(Permissions::from_mode(0o600))
                .map_err(|err| self.io(err))?;
        }
        temp.write_all(rendered.as_bytes())
            .map_err(|err| self.io(err))?;
        if self.read_in(directory)?.as_deref() != snapshot {
            return Err(self.changed());
        }
        // Detect a directory exchange where possible. Even if the name changes after this
        // comparison, the rename below still refers to the original directory handle.
        let current =
            Self::open_directory(&self.workspace, &self.path)?.ok_or_else(|| self.changed())?;
        let original = directory.dir_metadata().map_err(|err| self.io(err))?;
        let current = current.dir_metadata().map_err(|err| self.io(err))?;
        if (original.dev(), original.ino()) != (current.dev(), current.ino()) {
            return Err(self.changed());
        }
        temp.replace(JSON).map_err(|err| self.io(err))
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

fn present<T>(result: io::Result<T>, path: &Path) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(McpError::io(path.display().to_string(), err)),
    }
}
