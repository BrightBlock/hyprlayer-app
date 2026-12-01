//! `normalizePreviewUrl` (`WebPreviewTab.tsx`). Its same-origin guard is dropped: there is no
//! in-app frame to reach the app's IPC, since the page opens in the system browser.
//! A hand parse, not WHATWG: no IDNA, userinfo, IPv6 compression or dot segments.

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

fn parse(url: &str) -> Option<PreviewUrl> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let (name, port) = match authority.strip_prefix('[') {
        Some(v6) => {
            let (inner, after) = v6.split_once(']')?;
            let ok = !inner.is_empty()
                && inner
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
                && (after.is_empty() || after.starts_with(':'));
            ok.then(|| (format!("[{inner}]"), after.strip_prefix(':')))?
        }
        None => match authority.split_once(':') {
            Some((name, port)) => (name.to_string(), Some(port)),
            None => (authority.to_string(), None),
        },
    };
    let name_ok = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"#%/<>?@\\^|".contains(&b));
    let port = match port.filter(|p| !p.is_empty()) {
        Some(p) if p.bytes().all(|b| b.is_ascii_digit()) => Some(p.parse::<u16>().ok()?),
        Some(_) => return None,
        None => None,
    };
    if !name_ok {
        return None;
    }
    let host = match port.filter(|p| *p != default_port) {
        Some(p) => format!("{}:{p}", name.to_ascii_lowercase()),
        None => name.to_ascii_lowercase(),
    };
    let path = match tail.starts_with('/') {
        true => encode(tail),
        false => format!("/{}", encode(tail)),
    };
    Some(PreviewUrl {
        href: format!("{scheme}://{host}{path}"),
        host,
    })
}

/// Percent-encodes what a browser's address bar would: spaces, controls, quotes and non-ASCII.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            0x21..=0x7e if !b"\"<>`".contains(&b) => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every row is what Tauri's `normalizePreviewUrl` and `new URL(..).host` return.
    #[test]
    fn matches_tauri() {
        let cases: &[(&str, Option<(&str, &str)>)] = &[
            ("", None),
            ("   ", None),
            (
                "localhost:3000",
                Some(("http://localhost:3000/", "localhost:3000")),
            ),
            (
                " localhost:3000 ",
                Some(("http://localhost:3000/", "localhost:3000")),
            ),
            (
                "LOCALHOST:3000/path",
                Some(("http://localhost:3000/path", "localhost:3000")),
            ),
            ("localhost", Some(("http://localhost/", "localhost"))),
            (
                "localhostfoo.com",
                Some(("https://localhostfoo.com/", "localhostfoo.com")),
            ),
            ("localhost/app", Some(("http://localhost/app", "localhost"))),
            (
                "127.0.0.1:8080",
                Some(("http://127.0.0.1:8080/", "127.0.0.1:8080")),
            ),
            ("127.foo", Some(("http://127.foo/", "127.foo"))),
            ("192.168.1.5", Some(("http://192.168.1.5/", "192.168.1.5"))),
            (
                "192.168.1.5:3000/x",
                Some(("http://192.168.1.5:3000/x", "192.168.1.5:3000")),
            ),
            ("[::1]:5173", Some(("http://[::1]:5173/", "[::1]:5173"))),
            ("[::1]", Some(("http://[::1]/", "[::1]"))),
            ("example.com", Some(("https://example.com/", "example.com"))),
            (
                "example.com:8080",
                Some(("http://example.com:8080/", "example.com:8080")),
            ),
            (
                "example.com:8080/a",
                Some(("http://example.com:8080/a", "example.com:8080")),
            ),
            ("example.com:8080x", None),
            (
                "https://example.com/a?b#c",
                Some(("https://example.com/a?b#c", "example.com")),
            ),
            ("ftp://x", None),
            ("javascript:alert(1)", None),
            (
                "http://Example.COM",
                Some(("http://example.com/", "example.com")),
            ),
            (
                "http://example.com:80/",
                Some(("http://example.com/", "example.com")),
            ),
            (
                "https://example.com:443",
                Some(("https://example.com/", "example.com")),
            ),
            (
                "https://example.com:8443",
                Some(("https://example.com:8443/", "example.com:8443")),
            ),
            ("HTTP://x.dev", Some(("http://x.dev/", "x.dev"))),
            (
                "localhost:3000?x=1",
                Some(("http://localhost:3000/?x=1", "localhost:3000")),
            ),
            (
                "localhost:3000#h",
                Some(("http://localhost:3000/#h", "localhost:3000")),
            ),
            (
                "example.com?q",
                Some(("https://example.com/?q", "example.com")),
            ),
            ("http://", None),
            ("http://:3000", None),
            ("localhost:99999", None),
            (
                "Example.com/Path",
                Some(("https://example.com/Path", "example.com")),
            ),
            ("file:///etc/passwd", None),
            ("http://a b.com", None),
        ];
        let got: Vec<_> = cases
            .iter()
            .map(|(raw, _)| {
                let url = normalize(raw);
                let pair = url.as_ref().map(|u| (u.href.as_str(), u.host.as_str()));
                (*raw, pair.map(|(h, o)| (h.to_string(), o.to_string())))
            })
            .collect();
        let want: Vec<_> = cases
            .iter()
            .map(|(raw, want)| (*raw, want.map(|(h, o)| (h.to_string(), o.to_string()))))
            .collect();
        assert_eq!(got, want);
    }
}
