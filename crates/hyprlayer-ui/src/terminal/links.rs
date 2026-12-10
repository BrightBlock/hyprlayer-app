//! Link extraction over a `ghostty-vt` terminal viewport.

use std::ops::Range;

use ghostty_vt::{LinkTarget, Terminal};

use super::Highlight;

/// A link in a plain-text token: the URL around `at`, trailing punctuation dropped.
pub fn url_range(token: &str, at: usize) -> Option<Range<usize>> {
    let start = ["https://", "http://", "file://"]
        .iter()
        .filter_map(|scheme| token.find(scheme))
        .min()?;
    let mut end = token.len();
    while end > start && token[..end].ends_with(['.', ',', ';', ':', ')', ']', '>', '\'', '"']) {
        end -= 1;
    }
    (start..end).contains(&at).then_some(start..end)
}

/// Resolves an OSC-8 URI or plain-text URL under viewport cell `(col, row)`.
pub fn link_at(terminal: &Terminal, (col, row): (u16, u16)) -> Option<(String, Highlight)> {
    match terminal.viewport_link_target(col, u32::from(row)).ok()?? {
        LinkTarget::Uri(uri) => Some((
            uri,
            Highlight {
                row,
                start: col,
                end: col,
            },
        )),
        LinkTarget::Text { text, clicked_byte } => {
            let range = url_range(&text, clicked_byte)?;
            let region = terminal
                .viewport_link_regions(col, u32::from(row), url_range)
                .ok()?
                .into_iter()
                .find(|r| r.row == row)?;
            Some((
                text[range].to_string(),
                Highlight {
                    row,
                    start: region.start_col,
                    end: region.end_col,
                },
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_range_trims_trailing_punctuation() {
        let token = "(https://example.com/a/b.),";
        assert_eq!(url_range(token, 10), Some(1..24));
        assert_eq!(url_range(token, 0), None);
        assert_eq!(url_range(token, 25), None);
    }
}
