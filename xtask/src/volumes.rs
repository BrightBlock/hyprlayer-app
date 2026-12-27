use crate::cmd::{Cmd, have};
use anyhow::{Context, Result};
use std::collections::{BTreeSet, HashMap};
use std::process::Output;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LABEL: &str = "hyprlayer.per-checkout";
const ARCHIVED_AGE: Duration = Duration::from_secs(24 * 3600);
const AGE: Duration = Duration::from_secs(7 * 24 * 3600);
const PREFIXES: [&str; 3] = [
    "hyprlayer-builder-windows-target-",
    "hyprlayer-e2e-target-amd64-",
    "hyprlayer-e2e-target-",
];

pub struct Volume {
    pub name: String,
    pub size: String,
    pub why: String,
}

// WHY: these may name another machine, and a sweep is only about this one.
pub fn docker(args: &[&str], seconds: u64) -> Result<Output> {
    Cmd::new("docker")
        .args(args)
        .env_remove("DOCKER_HOST")
        .env_remove("DOCKER_CONTEXT")
        .timeout(seconds)
        .output()
}

pub fn finished(archived: &BTreeSet<String>) -> Result<Vec<Volume>> {
    if !have("docker") {
        return Ok(Vec::new());
    }
    let filter = format!("label={LABEL}=1");
    let listed = docker(&["volume", "ls", "--quiet", "--filter", &filter], 20)
        .context("could not ask Docker for its volumes")?;
    let names = String::from_utf8_lossy(&listed.stdout).into_owned();
    let names: Vec<&str> = names.split_whitespace().collect();
    if !listed.status.success() || names.is_empty() {
        return Ok(Vec::new());
    }
    let archived: BTreeSet<String> = archived.iter().map(|name| key(name)).collect();
    let seen = docker(&[&["volume", "inspect"], &names[..]].concat(), 60)
        .context("could not ask Docker how old its volumes are")?;
    let old: Vec<(String, String)> = serde_json::from_slice::<Vec<serde_json::Value>>(&seen.stdout)
        .unwrap_or_default()
        .iter()
        .filter_map(|volume| {
            let name = volume["Name"].as_str()?;
            let age = SystemTime::now()
                .duration_since(created(volume["CreatedAt"].as_str()?)?)
                .ok()?;
            let days = age.as_secs() / 86_400;
            let checkout = PREFIXES.iter().find_map(|p| name.strip_prefix(p))?;
            match archived.contains(checkout) {
                true if age > ARCHIVED_AGE => {
                    Some(format!("made {days} days ago, its worktree is archived"))
                }
                false if age > AGE => Some(format!("made {days} days ago")),
                _ => None,
            }
            .map(|why| (name.to_string(), why))
        })
        .collect();
    if old.is_empty() {
        return Ok(Vec::new());
    }
    let sizes = sizes();
    Ok(old
        .into_iter()
        .map(|(name, why)| Volume {
            size: sizes
                .get(&name)
                .cloned()
                .unwrap_or_else(|| "size unknown".to_string()),
            name,
            why,
        })
        .collect())
}

pub fn remove(volume: &Volume) -> Result<(), String> {
    // WHY: Docker refuses a volume that any container, running or stopped, still has.
    match docker(&["volume", "rm", &volume.name], 60) {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        Err(e) => Err(format!("{e:#}")),
    }
}

fn sizes() -> HashMap<String, String> {
    let format = "{{range .Volumes}}{{println .Name .Size}}{{end}}";
    docker(&["system", "df", "--verbose", "--format", format], 60)
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| l.split_once(' '))
                .map(|(name, size)| (name.to_string(), size.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn key(checkout: &str) -> String {
    checkout
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '.' | '-' => c,
            _ => '-',
        })
        .collect()
}

fn created(at: &str) -> Option<SystemTime> {
    let number = |from: usize, to: usize| at.get(from..to)?.parse::<i64>().ok();
    let (month, day) = (number(5, 7)?, number(8, 10)?);
    let year = number(0, 4)? - i64::from(month <= 2);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = year * 365 + year / 4 - year / 100 + year / 400 + day_of_year - 719_468;
    let seconds = number(11, 13)? * 3600 + number(14, 16)? * 60 + number(17, 19)?;
    let zone = at
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match (zone.get(..1)?, zone.get(1..3), zone.get(4..6)) {
        ("Z", _, _) => 0,
        (sign, Some(hours), Some(minutes)) => {
            let ahead = hours.parse::<i64>().ok()? * 3600 + minutes.parse::<i64>().ok()? * 60;
            match sign {
                "-" => -ahead,
                _ => ahead,
            }
        }
        _ => return None,
    };
    let since = u64::try_from(days * 86_400 + seconds - offset).ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(since))
}
