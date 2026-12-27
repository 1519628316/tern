//! Worktree paths that name something outside the repository are refused:
//! `..` and absolute paths, and a path that goes through a symlink out of it.

use std::{
	fs,
	path::PathBuf,
	sync::atomic::{AtomicUsize, Ordering},
};

use stencil_git::{
	GitConfig, GitError, Repo, diff,
	model::Rev,
	ops::{self, Op},
};

/// Distinguishes the directories one test process creates.
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A repository at `<dir>/repo` with `<dir>` around it for files outside;
/// removed on drop.
struct Sandbox {
	dir:  PathBuf,
	repo: Repo,
}

impl Sandbox {
	fn new() -> Self {
		let dir = std::env::temp_dir().join(format!(
			"git-containment-{}-{}",
			std::process::id(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		let _ = fs::remove_dir_all(&dir);
		let root = ops::init(&GitConfig::default(), &dir.join("repo"), "main").unwrap();
		Self { repo: Repo { root, config: GitConfig::default() }, dir }
	}

	/// Writes `<dir>/<name>`, outside the repository.
	fn outside(&self, name: &str, content: &str) -> PathBuf {
		let file = self.dir.join(name);
		fs::create_dir_all(file.parent().unwrap()).unwrap();
		fs::write(&file, content).unwrap();
		file
	}
}

impl Drop for Sandbox {
	fn drop(&mut self) {
		let _ = fs::remove_dir_all(&self.dir);
	}
}

fn refused<T: std::fmt::Debug>(result: Result<T, GitError>) {
	assert!(matches!(result, Err(GitError::Invalid(_))), "{result:?}");
}

#[test]
fn worktree_read_stays_inside() {
	let t = Sandbox::new();
	let outside = t.outside("outside.txt", "secret\n");
	refused(diff::file(&t.repo, "../outside.txt", &Rev::Worktree));
	refused(diff::file(&t.repo, outside.to_str().unwrap(), &Rev::Worktree));
}

#[test]
fn delete_file_stays_inside() {
	let t = Sandbox::new();
	let outside = t.outside("outside.txt", "keep\n");
	refused(ops::execute(&t.repo, &Op::DeleteFile("../outside.txt".into())));
	refused(ops::execute(&t.repo, &Op::DeleteFile(outside.to_str().unwrap().into())));
	assert!(outside.exists());
}

#[cfg(unix)]
#[test]
fn symlink_does_not_lead_out() {
	let t = Sandbox::new();
	let victim = t.outside("target/victim/keep.txt", "keep\n");
	std::os::unix::fs::symlink(t.dir.join("target"), t.repo.root.join("link")).unwrap();
	refused(ops::execute(&t.repo, &Op::Discard(vec!["link/victim".into()])));
	refused(ops::execute(&t.repo, &Op::DeleteFile("link/victim/keep.txt".into())));
	refused(diff::file(&t.repo, "link/victim/keep.txt", &Rev::Worktree));
	assert!(victim.exists());
}

#[test]
fn paths_inside_still_work() {
	let t = Sandbox::new();
	let file = |name: &str| t.repo.root.join(name);
	fs::create_dir_all(file("sub")).unwrap();
	fs::write(file("sub/a.txt"), "a\n").unwrap();
	fs::write(file("b.txt"), "b\n").unwrap();
	fs::write(file("c.txt"), "c\n").unwrap();

	assert_eq!(
		diff::file(&t.repo, "sub/a.txt", &Rev::Worktree)
			.unwrap()
			.text
			.to_string(),
		"a\n"
	);
	// The same file with a `.` component.
	assert_eq!(
		diff::file(&t.repo, "./sub/a.txt", &Rev::Worktree)
			.unwrap()
			.text
			.to_string(),
		"a\n"
	);
	ops::execute(&t.repo, &Op::DeleteFile("b.txt".into())).unwrap();
	ops::execute(&t.repo, &Op::Discard(vec!["sub/".into(), "c.txt".into()])).unwrap();
	assert!(!file("b.txt").exists() && !file("sub").exists() && !file("c.txt").exists());
	// A path nothing is at (a deleted file) is still a path inside.
	assert!(
		diff::file(&t.repo, "gone/none.txt", &Rev::Worktree)
			.is_err_and(|e| !matches!(e, GitError::Invalid(_)))
	);
}
