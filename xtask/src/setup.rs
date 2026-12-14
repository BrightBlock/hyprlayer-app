//! `cargo xtask setup-mac-signing`: the one-time setup of headless signing on a Mac. It makes the release
//! keychain, imports the Developer ID identity into it, lets codesign use its key without a prompt, and writes
//! the config dir. Running it again changes nothing that is already in place.
//!
//! The login keychain is only read (one export, when no --p12 is given), and no existing keychain or
//! certificate is changed or deleted: --recreate deletes the release keychain alone.

use crate::cleanup;
use crate::cmd::{Cmd, dry_run};
use crate::config::{Config, env};
use crate::keychain;
use crate::ui;
use anyhow::{Context, Result, anyhow, bail};
use std::collections::BTreeMap;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Options {
    /// The identity as a .p12, exported from Keychain Access; without it the login keychain's one identity.
    pub p12: Option<PathBuf>,
    /// The App Store Connect API key file, AuthKey_<id>.p8, copied into the config dir.
    pub notary_key: Option<PathBuf>,
    pub issuer: Option<String>,
    pub website_repo: Option<String>,
    /// The gh account whose token goes in gh-token.
    pub gh_account: Option<String>,
    /// The identity's name, when it is not a Developer ID Application one (a test certificate).
    pub identity: Option<String>,
    pub recreate: bool,
}

pub const HELP: &str = "\
cargo xtask setup-mac-signing [--p12 <file>] [--notary-key <AuthKey_<id>.p8>] [--issuer <uuid>]
                              [--website-repo <owner/name>] [--gh-account <user>] [--identity <name>] [--recreate]

One-time setup on the Mac that releases, so codesign and notarytool work from ssh or a CI runner:
  1. makes the config dir (HYPRLAYER_RELEASE_CONFIG, default ~/.config/hyprlayer-release), mode 700
  2. writes a random keychain-password there, mode 600
  3. makes the release keychain (HYPRLAYER_RELEASE_KEYCHAIN, default
     ~/Library/Keychains/hyprlayer-release.keychain-db), off the search list, locking after 6 hours idle
  4. imports the identity: --p12 (its password from HYPRLAYER_P12_PASSWORD, else asked on the terminal), or
     the login keychain's only identity, exported read-only (macOS asks once to allow the export)
  5. lets codesign use its key without a prompt (set-key-partition-list -S apple-tool:,apple:,codesign:)
  6. adds Apple's Developer ID G2 intermediate to it if no keychain has it
  7. copies --notary-key into the config dir, mode 600
  8. writes release.env (mode 600): APPLE_SIGNING_IDENTITY, APPLE_API_KEY, APPLE_API_ISSUER,
     HYPRLAYER_WEBSITE_REPO, keeping every value already there
  9. writes gh-token from `gh auth token --user <gh-account>`, mode 600
 10. signs a copy of /usr/bin/true with the keychain, to prove it works
It never changes or deletes the login keychain or any certificate in it. --recreate deletes and remakes the
release keychain alone.";

const G2_URL: &str = "https://www.apple.com/certificateauthority/DeveloperIDG2CA.cer";
const G2_NAME: &str = "Developer ID Certification Authority";

pub fn run(config: &Config, opts: &Options) -> Result<()> {
    if !cfg!(target_os = "macos") && !dry_run() {
        bail!("setup-mac-signing runs on the Mac that releases");
    }
    let dir = &config.dir;
    let kc = &config.keychain;
    ui::say(format!("config dir {}", dir.display()));
    make_private_dir(dir)?;

    let pw_file = dir.join("keychain-password");
    if !pw_file.exists() {
        write_secret(&pw_file, &random_password()?)?;
        ui::ok("wrote a new keychain-password");
    }
    let password = match (dry_run(), pw_file.exists()) {
        (true, false) => String::from("<new keychain-password>"),
        _ => config.keychain_password()?,
    };

    // Locked again when setup ends, however it ends: registered before the keychain is made or unlocked.
    let _relock = (!dry_run()).then(|| keychain::relock_after(config));
    if kc.exists() && opts.recreate {
        refuse_foreign_keychain(kc)?;
        Cmd::new("security").arg("delete-keychain").arg(kc).run()?;
    }
    if kc.exists() && !opts.recreate {
        ui::ok(format!("release keychain {} is there", kc.display()));
    } else {
        let before = if dry_run() {
            Vec::new()
        } else {
            keychain::search_list()?
        };
        if !dry_run() {
            refuse_foreign_keychain(kc)?;
        }
        // Some macOS versions add a new keychain to the search list; it goes back as it was once the keychain is
        // made, or when a failure or a signal stops the setup first.
        let restore = (!dry_run()).then(|| keychain::restore_search_list_after(before));
        secure(
            &["create-keychain", "-p", &password, &kc.to_string_lossy()],
            &password,
        )?;
        drop(restore);
        ui::ok(format!("made {}", kc.display()));
    }
    if !dry_run() {
        keychain::unlock(kc, &password)?;
    }

    let identity = match find_identity(kc, opts.identity.as_deref())? {
        Some(name) => {
            ui::ok(format!("{name} is in the release keychain"));
            name
        }
        None => import_identity(config, opts, &password)?,
    };

    if !dry_run() && !has_intermediate(kc) {
        let cer = dir.join("DeveloperIDG2CA.cer");
        let _removes = remove_after(&cer);
        Cmd::new("curl")
            .args(["-fsSL", "--max-time", "60", "-o"])
            .arg(&cer)
            .arg(G2_URL)
            .read()?;
        Cmd::new("security")
            .args(["import"])
            .arg(&cer)
            .arg("-k")
            .arg(kc)
            .read()?;
        ui::ok(format!("added {G2_NAME} (G2)"));
    }

    let key_id = opts
        .notary_key
        .as_deref()
        .map(|key| copy_notary_key(dir, key))
        .transpose()?;
    let mut values = BTreeMap::new();
    values.insert("APPLE_SIGNING_IDENTITY", Some(identity.clone()));
    values.insert("APPLE_API_KEY", key_id);
    values.insert("APPLE_API_ISSUER", opts.issuer.clone());
    values.insert("HYPRLAYER_WEBSITE_REPO", opts.website_repo.clone());
    write_release_env(&dir.join("release.env"), &values)?;

    if let Some(account) = &opts.gh_account {
        let token = Cmd::new("gh")
            .args(["auth", "token", "--user", account])
            .read()?;
        write_secret(&dir.join("gh-token"), &token)?;
        ui::ok(format!("wrote gh-token for {account}"));
    }

    probe(kc, &identity)?;
    ui::ok("headless signing is set up. Check the rest with `cargo xtask preflight`");
    Ok(())
}

/// `security <args>` with a secret among them, on stdin (`security -i`), so `ps` never shows it.
fn secure(args: &[&str], secret: &str) -> Result<()> {
    if dry_run() {
        let shown: Vec<String> = args
            .iter()
            .map(|a| {
                if *a == secret {
                    "***".into()
                } else {
                    a.to_string()
                }
            })
            .collect();
        println!(
            "  \x1b[2mwould run on security -i's stdin: {}\x1b[0m",
            shown.join(" ")
        );
        return Ok(());
    }
    keychain::interactive(args, secret)
}

fn make_private_dir(dir: &Path) -> Result<()> {
    if dry_run() {
        println!(
            "  \x1b[2mwould run: mkdir -m 700 -p {}\x1b[0m",
            dir.display()
        );
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    set_mode(dir, 0o700)
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("chmod {}", path.display()))
}

#[cfg(not(unix))]
fn set_mode(_: &Path, _: u32) -> Result<()> {
    Ok(())
}

/// Writes a file readable by its owner alone; it is never created readable by others, even for a moment.
fn write_secret(path: &Path, text: &str) -> Result<()> {
    if dry_run() {
        println!("  \x1b[2mwould write {} (mode 600)\x1b[0m", path.display());
        return Ok(());
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .with_context(|| format!("write {}", path.display()))?;
    std::io::Write::write_all(&mut file, format!("{text}\n").as_bytes())?;
    set_mode(path, 0o600)
}

fn random_password() -> Result<String> {
    let mut bytes = [0u8; 24];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The keychain's signing identity: `wanted` if given, else its one Developer ID Application identity.
fn find_identity(kc: &Path, wanted: Option<&str>) -> Result<Option<String>> {
    if dry_run() && !kc.exists() {
        return Ok(None);
    }
    // Without -v: a self-signed test certificate is not "valid" to the policy, but codesign signs with it.
    let listing = Cmd::new("security")
        .args(["find-identity", "-p", "codesigning"])
        .arg(kc)
        .read()?;
    let names: Vec<String> = listing
        .lines()
        .filter_map(|l| l.split('"').nth(1).map(str::to_string))
        .collect();
    Ok(match wanted {
        Some(name) => names.into_iter().find(|n| n == name),
        None => names
            .into_iter()
            .find(|n| n.starts_with("Developer ID Application:")),
    })
}

fn import_identity(config: &Config, opts: &Options, kc_password: &str) -> Result<String> {
    let kc = &config.keychain;
    // The export is a private key on disk: removed once imported, or when a failure or a signal stops this.
    let (p12, p12_password, export_removed) = match &opts.p12 {
        Some(p12) => (p12.clone(), p12_password()?, None),
        None => export_login_identity(config)?,
    };
    let imported = secure(
        &[
            "import",
            &p12.to_string_lossy(),
            "-k",
            &kc.to_string_lossy(),
            "-f",
            "pkcs12",
            "-P",
            &p12_password,
            "-T",
            "/usr/bin/codesign",
            "-T",
            "/usr/bin/security",
        ],
        &p12_password,
    );
    drop(export_removed);
    imported?;
    ui::ok(format!("imported the identity into {}", kc.display()));
    secure(
        &[
            "set-key-partition-list",
            "-S",
            "apple-tool:,apple:,codesign:",
            "-s",
            "-k",
            kc_password,
            &kc.to_string_lossy(),
        ],
        kc_password,
    )?;
    if dry_run() {
        return Ok(opts
            .identity
            .clone()
            .unwrap_or_else(|| "Developer ID Application: <from the .p12>".into()));
    }
    find_identity(kc, opts.identity.as_deref())?
        .context("the import added no Developer ID Application identity: pass --identity <name> for another kind")
}

fn p12_password() -> Result<String> {
    if let Some(pw) = env("HYPRLAYER_P12_PASSWORD") {
        return Ok(pw);
    }
    if dry_run() {
        return Ok(String::new());
    }
    if !std::io::stdin().is_terminal() {
        bail!("set HYPRLAYER_P12_PASSWORD to the .p12's password, or run this on a terminal");
    }
    eprint!("The .p12's password: ");
    // Registered first: a Ctrl-C at the prompt must not leave the terminal without echo.
    let echo = cleanup::on_exit("the terminal echoes again", || {
        let _ = Cmd::new("stty").arg("echo").status();
    });
    let _ = Cmd::new("stty").arg("-echo").status();
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    drop(echo);
    eprintln!();
    read?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// Removes `file` when the returned step drops or a signal stops the process.
fn remove_after(file: &Path) -> cleanup::OnExit {
    let file = file.to_path_buf();
    cleanup::on_exit(format!("{} is removed", file.display()), move || {
        let _ = std::fs::remove_file(&file);
    })
}

/// macOS answers an export it cannot ask the user about (a shell outside the desktop session, such as ssh or a
/// tmux started over ssh, or a locked login keychain) with "User interaction is not allowed".
const NO_EXPORT_PROMPT: &str = "macOS could not ask to allow exporting the login keychain's identity \
(\"User interaction is not allowed\"): this shell is outside the desktop session (ssh, or a tmux started over \
ssh), or the login keychain is locked. Either run this again in Terminal.app on the Mac after \
`security unlock-keychain ~/Library/Keychains/login.keychain-db`, and allow the export when asked; or export the \
Developer ID Application identity from Keychain Access (login, My Certificates, Export…) as a .p12, run this \
again with --p12 <file>, and delete the file afterwards. Running it again reuses the release keychain made so far.";

/// The login keychain's one identity, exported read-only to a .p12 in the config dir, with the step that removes
/// it, registered before the export writes it.
fn export_login_identity(config: &Config) -> Result<(PathBuf, String, Option<cleanup::OnExit>)> {
    let login = home_login_keychain();
    if !dry_run() {
        let listing = Cmd::new("security")
            .args(["find-identity", "-v"])
            .arg(&login)
            .read()?;
        let count = listing.lines().filter(|l| l.contains('"')).count();
        if count != 1 {
            bail!(
                "the login keychain has {count} identities, and an export takes them all: export the Developer ID Application one from Keychain Access as a .p12 and pass --p12 <file>"
            );
        }
    }
    let p12 = config.dir.join(".export.p12");
    let removed = (!dry_run()).then(|| remove_after(&p12));
    let password = random_password()?;
    ui::say("exporting the login keychain's identity: macOS asks once to allow it");
    secure(
        &[
            "export",
            "-k",
            &login.to_string_lossy(),
            "-t",
            "identities",
            "-f",
            "pkcs12",
            "-P",
            &password,
            "-o",
            &p12.to_string_lossy(),
        ],
        &password,
    )
    .map_err(
        |e| match format!("{e:#}").contains("User interaction is not allowed") {
            true => anyhow!(NO_EXPORT_PROMPT),
            false => e,
        },
    )?;
    if !dry_run() {
        set_mode(&p12, 0o600)?;
    }
    Ok((p12, password, removed))
}

/// Refuses to make or delete a keychain this setup does not own: the login keychain, the default one, any
/// keychain on the search list, or one outside the user's own directories.
///
/// Compared as canonical paths, so a symlink to the login keychain is the login keychain: `security
/// delete-keychain` through a link deletes its target.
fn refuse_foreign_keychain(kc: &Path) -> Result<()> {
    let real = canonical(kc);
    let name = real
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let path = real.to_string_lossy().to_string();
    let default = Cmd::new("security")
        .args(["default-keychain", "-d", "user"])
        .read()
        .unwrap_or_default();
    let listed: Vec<PathBuf> = keychain::search_list()
        .unwrap_or_default()
        .iter()
        .map(|k| canonical(Path::new(k)))
        .collect();
    let home = canonical(Path::new(&env("HOME").unwrap_or_default()))
        .to_string_lossy()
        .to_string();
    if name.starts_with("login.keychain")
        || real == canonical(Path::new(default.trim().trim_matches('"')))
        || real == canonical(&home_login_keychain())
        || listed.contains(&real)
        || path.starts_with("/Library/")
        || path.starts_with("/System/")
        || home.is_empty()
        || !path.starts_with(&home)
    {
        bail!(
            "{path} is not a keychain of this release's own (the login, default or a listed keychain, or one outside your home): set HYPRLAYER_RELEASE_KEYCHAIN to a new path"
        );
    }
    Ok(())
}

/// `path` with every symlink resolved; for a path not there yet, its parent's, with its own name.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        match (
            path.parent().and_then(|p| std::fs::canonicalize(p).ok()),
            path.file_name(),
        ) {
            (Some(dir), Some(name)) => dir.join(name),
            _ => path.to_path_buf(),
        }
    })
}

fn home_login_keychain() -> PathBuf {
    PathBuf::from(env("HOME").unwrap_or_default()).join("Library/Keychains/login.keychain-db")
}

fn has_intermediate(kc: &Path) -> bool {
    let found = |keychain: &Path| {
        Cmd::new("security")
            .args(["find-certificate", "-c", G2_NAME])
            .arg(keychain)
            .status()
    };
    found(kc)
        || found(Path::new("/Library/Keychains/System.keychain"))
        || found(&home_login_keychain())
}

/// Copies AuthKey_<id>.p8 into the config dir and returns the id.
fn copy_notary_key(dir: &Path, key: &Path) -> Result<String> {
    let name = key.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let id = name
        .strip_prefix("AuthKey_")
        .and_then(|n| n.strip_suffix(".p8"))
        .filter(|id| !id.is_empty())
        .with_context(|| {
            format!(
                "{} is not named AuthKey_<id>.p8, as App Store Connect names it",
                key.display()
            )
        })?
        .to_string();
    let text = if dry_run() {
        String::new()
    } else {
        std::fs::read_to_string(key)?
    };
    write_secret(&dir.join(name), text.trim_end())?;
    ui::ok(format!("copied the notary key {name}"));
    Ok(id)
}

/// Adds each value to release.env, keeping every line already there.
fn write_release_env(path: &Path, values: &BTreeMap<&str, Option<String>>) -> Result<()> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let have = crate::names::parse_env(&existing);
    let added: Vec<String> = values
        .iter()
        .filter(|(k, _)| !have.contains_key(**k))
        .filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}={}", quote(v))))
        .collect();
    if added.is_empty() {
        ui::ok("release.env has every value given");
        return Ok(());
    }
    let text = [existing.trim_end().to_string(), added.join("\n")]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    write_secret(path, &text)?;
    ui::ok(format!(
        "release.env: added {}",
        values
            .keys()
            .filter(|k| values[*k].is_some() && !have.contains_key(**k))
            .copied()
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let unset: Vec<&str> = values
        .iter()
        .filter(|(k, v)| v.is_none() && !have.contains_key(**k))
        .map(|(k, _)| *k)
        .collect();
    if !unset.is_empty() {
        ui::warn(format!(
            "still unset: {} (add them to {}, or pass their flags)",
            unset.join(", "),
            path.display()
        ));
    }
    Ok(())
}

fn quote(value: &str) -> String {
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./:@".contains(c))
    {
        value.to_string()
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// Signs a copy of /usr/bin/true with the keychain, the way a release does: hardened runtime, Apple's timestamp.
fn probe(kc: &Path, identity: &str) -> Result<()> {
    if dry_run() {
        println!("  \x1b[2mwould sign a copy of /usr/bin/true with {identity}\x1b[0m");
        return Ok(());
    }
    let probe = std::env::temp_dir().join(format!("hl-sign-probe-{}", std::process::id()));
    let _removes = remove_after(&probe);
    std::fs::copy("/usr/bin/true", &probe)?;
    let signed = Cmd::new("codesign")
        .args([
            "--force",
            "--options",
            "runtime",
            "--timestamp",
            "--keychain",
        ])
        .arg(kc)
        .args(["--sign", identity])
        .arg(&probe)
        .read()
        .and_then(|_| {
            Cmd::new("codesign")
                .args(["--verify", "--strict"])
                .arg(&probe)
                .read()
        });
    signed.map(drop).context(
        "codesign could not use the release keychain, or reach Apple's timestamp server",
    )?;
    ui::ok(format!(
        "codesign signs with {identity} from the release keychain, no prompt"
    ));
    Ok(())
}
