//! One item of a worktree, reached and used through directory handles.
//!
//! [`Item::open`] opens the worktree root and then every directory of a path
//! from the handle of the one before it, following no symbolic link (on
//! Windows no junction either). What is then read or removed is the item of
//! that name in the directory that was opened, so a directory swapped for a
//! link in the meantime does not lead out of the worktree. A path behind a link
//! is missing, as it is for git, which reports the files of a folder replaced
//! by a link as deleted.
//!
//! On Unix everything goes through the handles. On Windows the handles are
//! held without sharing deletion, which keeps their directories from being
//! renamed, removed or replaced: a path below them stays what it was.

use std::{
	ffi::OsString,
	fs::{Dir, File, Metadata, OpenOptions},
	io::{self, Read as _},
	path::{Component, Path, PathBuf},
};

use crate::{GitError, Repo};

/// An item of a worktree: its name in a directory that is held open.
#[derive(Debug)]
pub struct Item {
	/// The directories from the worktree root down to the item's own.
	dirs:   Vec<Dir>,
	/// The item in the last of `dirs`.
	name:   OsString,
	/// Its absolute path, for what no handle can do on Windows.
	#[cfg(windows)]
	path:   PathBuf,
	/// Whether the given path can only name a directory (`dir/`, `dir/.`).
	is_dir: bool,
}

impl Item {
	/// Opens the directory that repository-relative `path` is in. The item
	/// itself may be missing, and is not followed if it is a link.
	///
	/// # Errors
	/// [`GitError::Invalid`] when `path` names no item (`.`), is absolute or
	/// has a `..`; [`GitError::Io`] when a directory of it cannot be opened,
	/// [`io::ErrorKind::NotFound`] if it is a link.
	pub fn open(repo: &Repo, path: &str) -> Result<Self, GitError> {
		let refused = || GitError::Invalid(format!("path {path} is not inside the repository"));
		let mut names = Vec::new();
		for part in Path::new(path).components() {
			match part {
				Component::Normal(name) => names.push(name),
				Component::CurDir => {},
				_ => return Err(refused()),
			}
		}
		let name = names.pop().ok_or_else(refused)?;

		let options = directory();
		let mut dirs =
			vec![Dir::open_with(&repo.root, OpenOptions::clone(&options).nofollow(false))?];
		for &folder in &names {
			let dir = &dirs[dirs.len() - 1];
			let next = dir.open_dir_with(folder, &options).map_err(|error| {
				if dir
					.symlink_metadata(folder)
					.is_ok_and(|meta| meta.is_symlink())
				{
					io::Error::new(
						io::ErrorKind::NotFound,
						format!("path {path} is beyond a symbolic link"),
					)
				} else {
					error
				}
			})?;
			dirs.push(next);
		}
		Ok(Self {
			dirs,
			name: name.to_owned(),
			#[cfg(windows)]
			path: names
				.iter()
				.fold(repo.root.clone(), |path, name| path.join(name))
				.join(name),
			is_dir: path.ends_with(std::path::is_separator)
				|| path
					.strip_suffix('.')
					.is_some_and(|path| path.ends_with(std::path::is_separator)),
		})
	}

	/// The directory the item is in.
	fn dir(&self) -> &Dir {
		&self.dirs[self.dirs.len() - 1]
	}

	/// [`Self::metadata`] of the item at `path`.
	///
	/// # Errors
	/// Those of [`Self::open`] and [`Self::metadata`].
	pub fn look(repo: &Repo, path: &str) -> Result<Metadata, GitError> {
		Ok(Self::open(repo, path)?.metadata()?)
	}

	/// What the item is, a link being a link.
	///
	/// # Errors
	/// When it is missing, or not a directory although the path given to
	/// [`Item::open`] ended as one.
	pub fn metadata(&self) -> io::Result<Metadata> {
		let meta = self.dir().symlink_metadata(&self.name)?;
		if self.is_dir && !meta.is_dir() {
			return Err(io::ErrorKind::NotADirectory.into());
		}
		Ok(meta)
	}

	/// Opens the file for reading.
	///
	/// # Errors
	/// When it cannot be opened, or is a link by now.
	pub fn open_file(&self) -> io::Result<File> {
		self
			.dir()
			.open_file_with(&self.name, OpenOptions::new().read(true).nofollow(true))
	}

	/// The content as git stores it: a file's bytes, a link's target path.
	///
	/// # Errors
	/// When it cannot be read, or is a directory.
	pub fn content(&self) -> io::Result<Vec<u8>> {
		if self.metadata()?.is_symlink() {
			return Ok(self.read_link()?.into_os_string().into_encoded_bytes());
		}
		let mut bytes = Vec::new();
		self.open_file()?.read_to_end(&mut bytes)?;
		Ok(bytes)
	}

	/// The target of the link.
	///
	/// # Errors
	/// When it cannot be read, or is no link by now.
	pub fn read_link(&self) -> io::Result<PathBuf> {
		#[cfg(unix)]
		return unix::read_link(self.dir(), &self.name);
		#[cfg(windows)]
		return std::fs::read_link(&self.path);
	}

	/// Removes the file or link.
	///
	/// # Errors
	/// When it is missing or a directory.
	pub fn remove_file(&self) -> io::Result<()> {
		self.metadata()?;
		self.dir().remove_file(&self.name)
	}

	/// Removes the file or link, or the directory with everything in it.
	///
	/// # Errors
	/// When something of it cannot be removed.
	pub fn remove(&self) -> io::Result<()> {
		if !self.metadata()?.is_dir() {
			return self.dir().remove_file(&self.name);
		}
		#[cfg(unix)]
		return unix::remove_dir_all(self.dir(), &self.name);
		#[cfg(windows)]
		return std::fs::remove_dir_all(&self.path);
	}
}

/// How a directory is opened: listable, and not through a link.
fn directory() -> OpenOptions {
	let mut options = OpenOptions::new();
	options.read(true).nofollow(true);
	#[cfg(windows)]
	{
		use std::os::windows::fs::OpenOptionsExt as _;
		/// `FILE_SHARE_READ | FILE_SHARE_WRITE`: no `FILE_SHARE_DELETE`.
		const KEEP: u32 = 1 | 2;
		options.share_mode(KEEP);
	}
	options
}

/// What [`Dir`] has no method for.
#[cfg(unix)]
mod unix {
	use std::{
		ffi::{CStr, CString, OsStr, OsString},
		fs::Dir,
		io,
		os::{
			fd::{AsRawFd as _, IntoRawFd as _, OwnedFd},
			unix::ffi::{OsStrExt as _, OsStringExt as _},
		},
		path::PathBuf,
	};

	/// The target of link `name` in `dir`.
	pub fn read_link(dir: &Dir, name: &OsStr) -> io::Result<PathBuf> {
		let name = CString::new(name.as_bytes())?;
		let mut target = vec![0_u8; 256];
		loop {
			// SAFETY: `dir` is open, `name` is NUL-terminated and `target` is
			// writable for the length given.
			let length = unsafe {
				libc::readlinkat(
					dir.as_raw_fd(),
					name.as_ptr(),
					target.as_mut_ptr().cast(),
					target.len(),
				)
			};
			let length = usize::try_from(length).map_err(|_| io::Error::last_os_error())?;
			if length < target.len() {
				target.truncate(length);
				return Ok(OsString::from_vec(target).into());
			}
			// It may have been cut off.
			target.resize(target.len() * 2, 0);
		}
	}

	/// Removes directory `name` of `dir` with everything in it, links as links.
	pub fn remove_dir_all(dir: &Dir, name: &OsStr) -> io::Result<()> {
		let inner = dir.open_dir_with(name, &super::directory())?;
		for entry in entries(&inner)? {
			let removed = inner.symlink_metadata(&entry).and_then(|meta| {
				if meta.is_dir() {
					remove_dir_all(&inner, &entry)
				} else {
					inner.remove_file(&entry)
				}
			});
			match removed {
				Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
				_ => {},
			}
		}
		dir.remove_dir(name)
	}

	/// The names in `dir`, which must not have been listed before.
	fn entries(dir: &Dir) -> io::Result<Vec<OsString>> {
		let fd = OwnedFd::from(dir.try_clone()?);
		// SAFETY: `fd` is an open directory.
		let stream = unsafe { libc::fdopendir(fd.as_raw_fd()) };
		if stream.is_null() {
			return Err(io::Error::last_os_error());
		}
		// The stream owns the descriptor now.
		let _ = fd.into_raw_fd();
		let mut names = Vec::new();
		loop {
			// SAFETY: `stream` is open and used by this thread only.
			let entry = unsafe { libc::readdir(stream) };
			if entry.is_null() {
				break;
			}
			// SAFETY: `d_name` is NUL-terminated and valid until the next
			// `readdir`.
			let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
			if name != b"." && name != b".." {
				names.push(OsString::from_vec(name.to_vec()));
			}
		}
		// SAFETY: `stream` is open and not used again.
		unsafe { libc::closedir(stream) };
		Ok(names)
	}
}
