//! `normalizePreviewUrl` (`WebPreviewTab.tsx`). Its same-origin guard is dropped: there is no
//! in-app frame to reach the app's IPC, since the page opens in the system browser.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewUrl {
    pub href: String,
    /// `URL.host`: the port shows only when it isn't the scheme's default.
    pub host: String,
}

pub fn normalize(raw: &str) -> Option<PreviewUrl> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    match has_scheme(value) {
        true => parse(value),
        false if plain_http(value) => parse(&format!("http://{value}")),
        false => parse(&format!("https://{value}")),
    }
}

fn has_scheme(value: &str) -> bool {
    value.split_once("://").is_some_and(|(scheme, _)| {
        let mut chars = scheme.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    })
}

/// `PLAIN_HTTP_HOST`: localhost, an IP, or any host with a port.
fn plain_http(value: &str) -> bool {
    let (host, rest) = value.split_at(value.find(['/', ':']).unwrap_or(value.len()));
    let quad = host.split('.').count() == 4
        && host
            .split('.')
            .all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()));
    let v6 = value
        .strip_prefix('[')
        .and_then(|r| r.split_once(']'))
        .is_some_and(|(inner, _)| {
            !inner.is_empty() && inner.chars().all(|c| c.is_ascii_hexdigit() || c == ':')
        });
    let port = !host.is_empty()
        && rest.strip_prefix(':').is_some_and(|r| {
            let digits = r.bytes().take_while(u8::is_ascii_digit).count();
            digits > 0 && (r[digits..].is_empty() || r[digits..].starts_with('/'))
        });
    host.eq_ignore_ascii_case("localhost") || value.starts_with("127.") || quad || v6 || port
}

/// Normalizes user-entered URLs; only http and https pass.
fn parse(url: &str) -> Option<PreviewUrl> {
    let url = ::url::Url::parse(url).ok()?;
    let host = match (url.host_str(), url.port()) {
        (Some(name), Some(port)) => format!("{name}:{port}"),
        (Some(name), None) => name.to_string(),
        (None, _) => return None,
    };
    matches!(url.scheme(), "http" | "https").then(|| PreviewUrl {
        href: url.into(),
        host,
    })
}
