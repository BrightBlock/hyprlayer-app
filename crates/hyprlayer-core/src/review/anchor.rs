const REACH: u32 = 50;

/// Where an anchor sits in `lines` now, 1-based; `None` means outdated.
pub fn reanchor(lines: &[&str], line: u32, anchor_text: &str) -> Option<u32> {
    let anchor = anchor_text.trim_end();
    if anchor.is_empty() {
        return (line >= 1 && line as usize <= lines.len()).then_some(line);
    }
    let matches = |n: u32| {
        n.checked_sub(1)
            .and_then(|i| lines.get(i as usize))
            .is_some_and(|text| text.trim_end() == anchor)
    };
    if matches(line) {
        return Some(line);
    }
    // Below before above at each distance, so a tie goes to the lower line.
    (1..=REACH)
        .flat_map(|d| [line.checked_sub(d), line.checked_add(d)])
        .flatten()
        .find(|&n| matches(n))
}
