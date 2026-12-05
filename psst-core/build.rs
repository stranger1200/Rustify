use gix_config::File;
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};
use time::OffsetDateTime;

fn main() {
    let outdir = env::var("OUT_DIR").unwrap();
    let outfile = format!("{outdir}/build-time.txt");

    let mut fh = fs::File::create(outfile).unwrap();
    let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
    write!(fh, r#""{now}""#).ok();

    let git_config =
        File::from_git_dir(git_common_dir(Path::new("../.git"))).expect("Git Config not found!");
    // Get Git's 'Origin' URL
    let mut remote_url = git_config
        .raw_value("remote.origin.url")
        .expect("Couldn't extract origin url!")
        .to_string();

    // Check whether origin is accessed via ssh
    if remote_url.contains('@') {
        // If yes, strip the `git@` prefix and split the domain and path
        let mut split = remote_url
            .strip_prefix("git@")
            .unwrap_or(&remote_url)
            .split(':');
        let domain = split
            .next()
            .expect("Couldn't extract domain from ssh-style origin");
        let path = split
            .next()
            .expect("Couldn't expect path from ssh-style origin");

        // And construct the http-style url
        remote_url = format!("https://{domain}/{path}");
    }
    let trimmed_url = remote_url.trim_end_matches(".git");
    remote_url.clone_from(&String::from(trimmed_url));

    let outfile = format!("{outdir}/remote-url.txt");
    let mut file = fs::File::create(outfile).unwrap();
    write!(file, r#""{remote_url}""#).ok();
}

/// Resolve the directory holding the repository's `config` file. In a linked
/// worktree `.git` is a file pointing at `<repo>/.git/worktrees/<name>`, whose
/// `commondir` file in turn points back at the main `.git` directory.
fn git_common_dir(dot_git: &Path) -> PathBuf {
    if dot_git.is_dir() {
        return dot_git.to_path_buf();
    }
    let git_dir = fs::read_to_string(dot_git).ok().and_then(|contents| {
        let path = contents.trim().strip_prefix("gitdir:")?.trim().to_owned();
        Some(dot_git.parent().unwrap_or(Path::new(".")).join(path))
    });
    let Some(git_dir) = git_dir else {
        return dot_git.to_path_buf();
    };
    match fs::read_to_string(git_dir.join("commondir")) {
        Ok(common) => git_dir.join(common.trim()),
        Err(_) => git_dir,
    }
}
