use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::process::Exec;

const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

const SIGNED_OUT_MARKERS: &[&str] = &[
    "please sign in",
    "not signed in",
    "authentication required",
    "login required",
    "agy login",
];

const EFFORT_ORDER: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

const EFFORT_VARIANTS: &[(&str, &str, &str)] = &[
    ("-none", " (None)", "none"),
    ("-low", " (Low)", "low"),
    ("-medium", " (Medium)", "medium"),
    ("-high", " (High)", "high"),
    ("-xhigh", " (XHigh)", "xhigh"),
    ("-xhigh", " (Extra)", "xhigh"),
    ("-max", " (Max)", "max"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityModel {
    pub id: String,
    pub display_name: String,
    pub supported_efforts: Vec<String>,
    pub default_effort: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityProbe {
    pub signed_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub models: Vec<AntigravityModel>,
}

pub async fn probe(bin: &Path, path_env: &OsString) -> Result<AntigravityProbe> {
    let models_cmd = Exec::new(bin)
        .arg("models")
        .env("PATH", path_env)
        .timeout(PROBE_TIMEOUT);
    let status_cmd = Exec::new(bin)
        .arg("login")
        .arg("--status")
        .stdin(Vec::new())
        .env("PATH", path_env)
        .timeout(PROBE_TIMEOUT);
    let (models_res, status_res) =
        tokio::join!(models_cmd.run_unchecked(), status_cmd.run_unchecked());
    let output = models_res.map_err(|e| match e {
        CoreError::BinaryMissing { .. } => CoreError::BinaryMissing { name: "agy".into() },
        e => e,
    })?;
    if output.exit_code != Some(0) {
        if is_signed_out_output(&output.stdout, &output.stderr) {
            return Ok(AntigravityProbe::default());
        }
        let message = [output.stderr.trim(), output.stdout.trim()]
            .into_iter()
            .find(|s| !s.is_empty());
        let detail = match (output.exit_code, message) {
            (_, Some(msg)) => msg.to_string(),
            (Some(code), None) => format!("`agy models` exited with status {code}"),
            (None, None) => "`agy models` terminated unexpectedly".to_string(),
        };
        return Err(CoreError::OutputParse {
            program: "agy".into(),
            detail,
        });
    }
    let (account, method) = status_res
        .ok()
        .filter(|out| out.exit_code == Some(0))
        .map(|out| parse_login_status(&out.stdout))
        .unwrap_or((None, None));
    Ok(AntigravityProbe {
        signed_in: true,
        method,
        account,
        models: parse_models(&output.stdout),
    })
}

pub fn parse_login_status(stdout: &str) -> (Option<String>, Option<String>) {
    let Some(rest) = stdout
        .lines()
        .find_map(|line| {
            let cleaned = line.rsplit('\r').next().unwrap_or(line).trim();
            cleaned.strip_prefix("Signed in as ")
        })
        .map(|raw| {
            raw.trim_end_matches(|c: char| c == '.' || c.is_whitespace())
                .trim()
        })
        .filter(|rest| !rest.is_empty())
    else {
        return (None, None);
    };
    match rest
        .strip_suffix(')')
        .and_then(|inner| inner.rsplit_once(" ("))
    {
        Some((account, method)) => {
            let account = account.trim();
            let method = method.trim();
            (
                (!account.is_empty()).then(|| account.to_string()),
                (!method.is_empty()).then(|| method.to_string()),
            )
        }
        None => (Some(rest.to_string()), None),
    }
}

pub fn parse_models(stdout: &str) -> Vec<AntigravityModel> {
    let mut models = stdout.lines().filter_map(split_model_line).fold(
        Vec::<AntigravityModel>::new(),
        |mut models, (raw_id, raw_display)| {
            if let Some((base_id, base_display, effort)) = split_effort_variant(raw_id, raw_display)
            {
                if let Some(existing) = models.iter_mut().find(|m| m.id == base_id) {
                    if !existing.supported_efforts.iter().any(|e| e == effort) {
                        existing.supported_efforts.push(effort.to_string());
                    }
                } else {
                    models.push(AntigravityModel {
                        id: base_id.to_string(),
                        display_name: base_display.to_string(),
                        supported_efforts: vec![effort.to_string()],
                        default_effort: None,
                    });
                }
            } else if !models.iter().any(|m| m.id == raw_id) {
                models.push(AntigravityModel {
                    id: raw_id.to_string(),
                    display_name: raw_display.to_string(),
                    supported_efforts: Vec::new(),
                    default_effort: None,
                });
            }
            models
        },
    );
    for model in &mut models {
        model
            .supported_efforts
            .sort_by_key(|effort| effort_rank(effort));
    }
    models
}

fn split_model_line(line: &str) -> Option<(&str, &str)> {
    let cleaned = line.rsplit('\r').next().unwrap_or(line).trim();
    if cleaned.is_empty() {
        return None;
    }
    let (raw_id, raw_display) = cleaned
        .split_once('\t')
        .or_else(|| cleaned.split_once("  "))?;
    let raw_id = raw_id.trim();
    let raw_display = raw_display.trim();
    let valid_id = !raw_id.is_empty()
        && raw_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    (valid_id && !raw_display.is_empty()).then_some((raw_id, raw_display))
}

fn split_effort_variant<'a>(
    raw_id: &'a str,
    raw_display: &'a str,
) -> Option<(&'a str, &'a str, &'static str)> {
    EFFORT_VARIANTS
        .iter()
        .find_map(|&(id_suffix, display_suffix, effort)| {
            let base_id = raw_id.strip_suffix(id_suffix)?;
            let base_display = raw_display.strip_suffix(display_suffix)?;
            (!base_id.is_empty() && !base_display.is_empty()).then_some((
                base_id,
                base_display,
                effort,
            ))
        })
}

fn effort_rank(effort: &str) -> usize {
    EFFORT_ORDER
        .iter()
        .position(|&candidate| candidate == effort)
        .unwrap_or(EFFORT_ORDER.len())
}

fn is_signed_out_output(stdout: &str, stderr: &str) -> bool {
    let combined = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    SIGNED_OUT_MARKERS
        .iter()
        .any(|marker| combined.contains(marker))
}
