//! Signs a Lead's commit outside the sandbox, which can't reach gpg-agent or ssh-agent. The Git
//! that signs reads no config file: it gets only the signing settings, each vetted, so neither the
//! repository nor the Lead chooses what runs. A program that signs must be set outside the
//! repository and live outside everything the Lead can write.

use std::path::{Path, PathBuf};

use super::commit_sandbox::Worktree;
use super::denied;
use super::lead_worktrees::{config_entries, TrustedGit};
use crate::error::Result;
use crate::process::Exec;

/// The only settings the signing Git sees.
const PASSED: [&str; 8] = [
    "gpg.format",
    "gpg.program",
    "gpg.openpgp.program",
    "gpg.ssh.program",
    "gpg.x509.program",
    "gpg.ssh.defaultkeycommand",
    "user.signingkey",
    "i18n.commitencoding",
];

/// Git runs these as a program path, whole.
const PROGRAMS: [&str; 4] = [
    "gpg.program",
    "gpg.openpgp.program",
    "gpg.ssh.program",
    "gpg.x509.program",
];

/// The setting and program Git falls back on for a signature format.
fn default_program(format: &str) -> Option<(&'static str, &'static str)> {
    match format {
        "openpgp" => Some(("gpg.program", "gpg")),
        "ssh" => Some(("gpg.ssh.program", "ssh-keygen")),
        "x509" => Some(("gpg.x509.program", "gpgsm")),
        _ => None,
    }
}

/// Git splits this one on whitespace into a program and its arguments.
const KEY_COMMAND: &str = "gpg.ssh.defaultkeycommand";

pub(super) struct Signing {
    /// `key=value`, for `-c`.
    settings: Vec<String>,
}

impl Signing {
    /// What signs this worktree's commits, from `git config --show-origin --null --list`; `None`
    /// when its config doesn't sign them.
    pub fn vetted(listing: &str, trusted: &TrustedGit) -> Result<Option<Self>> {
        let last = |key: &str| {
            config_entries(listing)
                .filter(|(_, entry, _)| *entry == key)
                .last()
                .map(|(origin, _, value)| (origin, value.unwrap_or_default()))
        };
        if !last("commit.gpgsign").is_some_and(|(_, value)| is_true(value)) {
            return Ok(None);
        }
        let format = last("gpg.format").map_or("openpgp", |(_, format)| format);
        let ssh = format == "ssh";
        // Unset, Git would look the format's program up on PATH itself, unvetted.
        let default = default_program(format)
            .filter(|(key, _)| {
                last(key).is_none()
                    && (*key != "gpg.program" || last("gpg.openpgp.program").is_none())
            })
            .map(|(key, program)| {
                Ok::<_, crate::error::CoreError>(format!(
                    "{key}={}",
                    trusted.program(program)?.display()
                ))
            })
            .transpose()?;
        let settings = PASSED
            .iter()
            .filter_map(|key| last(key).map(|(origin, value)| (*key, origin, value)))
            .map(|(key, origin, value)| {
                let value = match key {
                    _ if PROGRAMS.contains(&key) => {
                        set_outside_the_repository(trusted, key, origin)?;
                        trusted.program(value)?.display().to_string()
                    }
                    KEY_COMMAND => {
                        set_outside_the_repository(trusted, key, origin)?;
                        key_command(trusted, value)?
                    }
                    "user.signingkey" if trusted.set_in_a_checkout(origin) => {
                        return Err(denied(
                            "`user.signingkey` comes from a config file in a checkout, which a \
                             merged change can rewrite; set it in .git/config or ~/.gitconfig",
                        ));
                    }
                    "user.signingkey" if ssh && is_key_file(value) => {
                        trusted.absolute(value)?.display().to_string()
                    }
                    _ => value.to_string(),
                };
                Ok(format!("{key}={value}"))
            })
            .chain(default.map(Ok))
            .collect::<Result<_>>()?;
        Ok(Some(Self { settings }))
    }

    /// The signed twin of `commit`, written to the real repository's objects. Fails rather than
    /// return a commit that differs from `commit` in anything but its signature.
    pub async fn sign(
        &self,
        worktree: &Worktree,
        staging: &Path,
        commit: &str,
        agents: &[(String, String)],
    ) -> Result<String> {
        let cat = |sha: String| async move {
            let out = worktree
                .git()
                .args(["cat-file", "commit", &sha])
                .run()
                .await?;
            Ok::<_, crate::error::CoreError>(out.stdout)
        };
        let unsigned = cat(commit.to_string()).await?;
        // Read back lossily, so the check below could pass a commit whose bytes changed.
        if unsigned.contains(char::REPLACEMENT_CHARACTER) {
            return Err(denied(
                "the commit is not valid UTF-8, so the server can't sign it safely",
            ));
        }
        let parsed = Parsed::from(&unsigned)
            .ok_or_else(|| denied("the commit could not be read back to sign it"))?;
        let format = worktree
            .git()
            .args(["rev-parse", "--show-object-format"])
            .run()
            .await?;
        let (dir, empty) = (staging.join("signing"), staging.join("signing.config"));
        let (fresh, blank) = (dir.clone(), empty.clone());
        super::blocking(move || {
            match std::fs::remove_dir_all(&fresh) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
            std::fs::write(blank, "")?;
            Ok(())
        })
        .await?;
        let bare = |git: Exec| {
            git.cwd(staging)
                .env("PATH", &worktree.search)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &empty)
                .env("GIT_CONFIG_COUNT", "0")
                .env("GIT_CONFIG_PARAMETERS", "")
        };
        bare(Exec::new(&worktree.git))
            .args(["init", "--bare", "--quiet", "--template="])
            .arg(format!("--object-format={}", format.stdout.trim()))
            .arg(&dir)
            .run()
            .await?;
        let parents = parsed.parents.iter().flat_map(|parent| ["-p", parent]);
        let signed = bare(Exec::new(&worktree.git).envs(agents.iter().cloned()))
            .env("GIT_DIR", &dir)
            .env("GIT_OBJECT_DIRECTORY", worktree.common.join("objects"))
            .envs(ident("AUTHOR", parsed.author)?)
            .envs(ident("COMMITTER", parsed.committer)?)
            .args(self.settings.iter().flat_map(|pair| ["-c", pair]))
            .args(["commit-tree", parsed.tree])
            .args(parents)
            .arg("-S")
            .stdin(parsed.message.as_bytes().to_vec())
            .run_unchecked()
            .await?;
        if signed.exit_code != Some(0) {
            return Err(denied(&format!(
                "the server could not sign the commit: {}",
                signed.stderr.trim()
            )));
        }
        let signed = signed.stdout.trim().to_string();
        match without_signature(&cat(signed.clone()).await?) == unsigned {
            true => Ok(signed),
            false => Err(denied(
                "the signed commit differs from the one the sandbox made, so nothing was published",
            )),
        }
    }
}

fn set_outside_the_repository(trusted: &TrustedGit, key: &str, origin: &str) -> Result<()> {
    match trusted.in_repository(origin) {
        false => Ok(()),
        true => Err(denied(&format!(
            "`{key}` is set in this repository's own config; a Lead commit is signed only by a \
             program set outside it, such as in ~/.gitconfig"
        ))),
    }
}

/// `program args…`, with the program resolved and every word that names a path checked.
fn key_command(trusted: &TrustedGit, value: &str) -> Result<String> {
    trusted.command(value)?;
    let mut words = value.split_whitespace();
    let program = words.next().map(|word| trusted.program(word)).transpose()?;
    Ok(program
        .map(|path| path.display().to_string())
        .into_iter()
        .chain(words.map(str::to_string))
        .collect::<Vec<_>>()
        .join(" "))
}

/// Git reads an ssh signing key that is neither literal nor `key::` from a file.
fn is_key_file(value: &str) -> bool {
    !value.starts_with("key::") && !value.starts_with("ssh-")
}

/// Git's boolean: a word, or any integer but zero.
fn is_true(value: &str) -> bool {
    match value.to_ascii_lowercase().as_str() {
        "" | "true" | "yes" | "on" => true,
        number => number.parse::<i64>().is_ok_and(|n| n != 0),
    }
}

/// The parts of a commit object `commit-tree` takes.
struct Parsed<'a> {
    tree: &'a str,
    parents: Vec<&'a str>,
    author: &'a str,
    committer: &'a str,
    message: &'a str,
}

impl<'a> Parsed<'a> {
    fn from(object: &'a str) -> Option<Self> {
        let (headers, message) = object.split_once("\n\n")?;
        let field = |name: &'static str| {
            headers
                .lines()
                .filter_map(move |line| line.strip_prefix(name)?.strip_prefix(' '))
        };
        Some(Self {
            tree: field("tree").next()?,
            parents: field("parent").collect(),
            author: field("author").next()?,
            committer: field("committer").next()?,
            message,
        })
    }
}

/// `Name <email> seconds zone` as Git's identity variables.
fn ident(role: &str, line: &str) -> Result<[(String, String); 3]> {
    let unreadable = || denied("the commit's author or committer could not be read to sign it");
    let (who, when) = line.rsplit_once("> ").ok_or_else(unreadable)?;
    let (name, email) = who.split_once(" <").ok_or_else(unreadable)?;
    Ok([
        (format!("GIT_{role}_NAME"), name.to_string()),
        (format!("GIT_{role}_EMAIL"), email.to_string()),
        (format!("GIT_{role}_DATE"), format!("@{when}")),
    ])
}

/// A commit object with its `gpgsig` headers and their continuation lines taken out.
fn without_signature(object: &str) -> String {
    let Some((headers, message)) = object.split_once("\n\n") else {
        return object.to_string();
    };
    let kept = headers
        .split('\n')
        .scan(false, |in_signature, line| {
            *in_signature = match line.strip_prefix(' ') {
                Some(_) => *in_signature,
                None => line.starts_with("gpgsig ") || line.starts_with("gpgsig-sha256 "),
            };
            Some((!*in_signature).then_some(line))
        })
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
    format!("{kept}\n\n{message}")
}

impl TrustedGit<'_> {
    /// Whether a config entry's origin is one of this repository's own files: its git folder,
    /// or a file in a checkout.
    pub(super) fn in_repository(&self, origin: &str) -> bool {
        self.origin(origin)
            .is_some_and(|path| path.starts_with(self.common) || self.in_a_checkout(&path))
    }

    /// Whether a config entry comes from a file in the main checkout or this worktree, tracked
    /// or not, which a merged change can rewrite.
    pub(super) fn set_in_a_checkout(&self, origin: &str) -> bool {
        self.origin(origin)
            .is_some_and(|path| self.in_a_checkout(&path))
    }

    fn in_a_checkout(&self, path: &Path) -> bool {
        (path.starts_with(self.checkout) && !path.starts_with(self.common))
            || path.starts_with(self.worktree)
    }

    fn origin(&self, origin: &str) -> Option<PathBuf> {
        let path = self.worktree.join(origin.strip_prefix("file:")?);
        Some(dunce::canonicalize(&path).unwrap_or(path))
    }

    /// A program named in config, resolved as Git would but never relative to a working
    /// folder, and outside everything the Lead can write. The path keeps its symlinks, so a shim
    /// (mise, Homebrew) still sees the name it dispatches on.
    pub(super) fn program(&self, value: &str) -> Result<PathBuf> {
        let path = match value.contains(['/', '\\']) {
            true => self.absolute(value)?,
            false => which::which_in(value, Some(self.search), self.home)
                .map_err(|_| denied(&format!("the signing program `{value}` was not found")))?,
        };
        self.outside(&path).map(|_| path)
    }

    /// `~/…` or an absolute path, outside everything the Lead can write.
    pub(super) fn absolute(&self, value: &str) -> Result<PathBuf> {
        let path = match value.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => PathBuf::from(value),
        };
        match path.is_absolute() {
            true => self.outside(&path).map(|_| path),
            false => Err(denied(&format!(
                "`{value}` in the signing config is a relative path, which a Lead commit does not \
                 follow"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    const GLOBAL: &str = "file:/lead-test/home/.gitconfig";
    const REPO: &str = "file:/lead-test/main/.git/config";
    /// A file tracked in the main checkout, reached through `include.path`.
    const TRACKED: &str = "file:/lead-test/main/.gitconfig.shared";

    fn vetted(listing: &str) -> Result<Option<Vec<String>>> {
        let root = Path::new("/lead-test/worktree");
        let trusted = TrustedGit {
            worktree: root,
            common: Path::new("/lead-test/main/.git"),
            checkout: Path::new("/lead-test/main"),
            writable: &[root.to_path_buf()],
            search: OsStr::new(""),
            home: Path::new("/lead-test/home"),
        };
        Ok(Signing::vetted(listing, &trusted)?.map(|signing| signing.settings))
    }

    fn entries(entries: &[(&str, &str, &str)]) -> String {
        entries
            .iter()
            .map(|(origin, key, value)| format!("{origin}\0{key}\n{value}\0"))
            .collect()
    }

    #[test]
    fn unsigned_config_signs_nothing() {
        assert_eq!(vetted("").unwrap(), None);
        for off in ["false", "0", "no"] {
            let listing = entries(&[(GLOBAL, "commit.gpgsign", off)]);
            assert_eq!(vetted(&listing).unwrap(), None, "{off}");
        }
        let on = entries(&[
            (GLOBAL, "commit.gpgsign", "2"),
            (GLOBAL, "gpg.format", "x509"),
        ]);
        assert!(
            vetted(&on).is_err(),
            "gpgsm is not on this test's empty PATH"
        );
    }

    #[test]
    fn programs_set_outside_the_repository_are_passed_resolved() {
        let listing = entries(&[
            (GLOBAL, "commit.gpgsign", "true"),
            (GLOBAL, "gpg.format", "ssh"),
            (GLOBAL, "gpg.ssh.program", "/opt/ssh/ssh-keygen"),
            (REPO, "user.signingkey", "~/.ssh/id_ed25519.pub"),
            (REPO, "user.name", "Never passed"),
        ]);

        assert_eq!(
            vetted(&listing).unwrap().unwrap(),
            [
                "gpg.format=ssh",
                "gpg.ssh.program=/opt/ssh/ssh-keygen",
                "user.signingkey=/lead-test/home/.ssh/id_ed25519.pub",
            ]
        );
    }

    #[test]
    fn a_program_from_the_repositorys_own_config_or_the_leads_reach_is_refused() {
        let sign = (GLOBAL, "commit.gpgsign", "true");
        for refused in [
            entries(&[sign, (REPO, "gpg.program", "/usr/bin/gpg")]),
            entries(&[sign, (REPO, "gpg.ssh.program", "/usr/bin/ssh-keygen")]),
            entries(&[
                sign,
                (REPO, "gpg.ssh.defaultkeycommand", "/usr/bin/ssh-add -L"),
            ]),
            entries(&[sign, (GLOBAL, "gpg.program", "/lead-test/worktree/gpg")]),
            entries(&[sign, (GLOBAL, "gpg.program", "./gpg")]),
            entries(&[
                sign,
                (GLOBAL, "gpg.ssh.defaultkeycommand", "sh -c 'cat key'"),
            ]),
            entries(&[
                sign,
                (GLOBAL, "gpg.format", "ssh"),
                (REPO, "user.signingkey", "/lead-test/worktree/key.pub"),
            ]),
            entries(&[sign, (TRACKED, "gpg.program", "/usr/bin/gpg")]),
            entries(&[sign, (TRACKED, "user.signingkey", "ABCD")]),
            entries(&[
                sign,
                (
                    "file:/lead-test/main/tools/x.config",
                    "gpg.program",
                    "/usr/bin/gpg",
                ),
            ]),
        ] {
            assert!(vetted(&refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn literal_ssh_keys_pass_as_they_are() {
        let listing = entries(&[
            (GLOBAL, "commit.gpgsign", "true"),
            (GLOBAL, "gpg.format", "ssh"),
            (GLOBAL, "gpg.ssh.program", "/opt/ssh/ssh-keygen"),
            (REPO, "user.signingkey", "key::ssh-ed25519 AAAA lead"),
        ]);
        assert_eq!(
            vetted(&listing).unwrap().unwrap(),
            [
                "gpg.format=ssh",
                "gpg.ssh.program=/opt/ssh/ssh-keygen",
                "user.signingkey=key::ssh-ed25519 AAAA lead"
            ]
        );
    }

    #[test]
    fn the_signature_is_all_that_is_taken_out() {
        let signed = "tree t\nparent p\nauthor A <a> 1 +0000\ncommitter C <c> 1 +0000\ngpgsig -----BEGIN-----\n line\n -----END-----\n\nsubject\n\n gpgsig body\n";
        assert_eq!(
            without_signature(signed),
            "tree t\nparent p\nauthor A <a> 1 +0000\ncommitter C <c> 1 +0000\n\nsubject\n\n gpgsig body\n"
        );
        let parsed = Parsed::from(signed).unwrap();
        assert_eq!((parsed.tree, parsed.parents), ("t", vec!["p"]));
        assert_eq!(
            ident("AUTHOR", parsed.author).unwrap()[2],
            ("GIT_AUTHOR_DATE".into(), "@1 +0000".into())
        );
    }
}
