use hyprlayer_client::client::RpcClient;
use hyprlayer_core::models::LogCursor;
use hyprlayer_proto::WireError;

use super::super::store::{Read, Revs};

const FOLD_PAGE: u32 = 2000;
pub(super) const PULL_PAGE: u32 = 200;
const FOLD_RESTARTS: usize = 3;

fn epoch_advanced(error: &WireError) -> bool {
    error.code == "session_epoch_advanced"
}

/// Pages forward from `from`; `None` when `reset_rev` moved off the one held (a rewind between pages).
pub(super) async fn read_turns(
    client: &RpcClient,
    id: &str,
    from: LogCursor,
    held_reset_rev: Option<u64>,
) -> Result<Option<Read>, WireError> {
    let mut entries = Vec::new();
    let mut cursor = from;
    let mut reset_rev = held_reset_rev;
    loop {
        let page = client
            .list_session_turns(id.to_string(), cursor, FOLD_PAGE)
            .await?;
        if reset_rev.is_some_and(|held| held != page.reset_rev) {
            return Ok(None);
        }
        reset_rev = Some(page.reset_rev);
        entries.extend(page.entries);
        cursor = page.next_cursor;
        if page.remaining == 0 {
            let revs = Revs {
                rev: page.rev,
                reset_rev: page.reset_rev,
            };
            return Ok(Some(Read {
                entries,
                cursor,
                revs: Some(revs),
                open: None,
            }));
        }
    }
}

/// `readLog`: the whole log, forward; with sync it carries the rev it read up to.
pub(super) async fn read_whole(
    client: &RpcClient,
    id: &str,
    synced: bool,
) -> Result<Read, WireError> {
    if !synced {
        let entries = client.get_session_log(id.to_string()).await?;
        let cursor = entries
            .last()
            .map_or(LogCursor::Empty, |row| LogCursor::After {
                seq: row.seq,
                created_at: row.created_at,
            });
        return Ok(Read {
            entries,
            cursor,
            revs: None,
            open: None,
        });
    }
    for attempt in 1..=FOLD_RESTARTS {
        match read_turns(client, id, LogCursor::Empty, None).await {
            Ok(Some(read)) => return Ok(read),
            Ok(None) => {}
            Err(e) if attempt < FOLD_RESTARTS && epoch_advanced(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Err(WireError::internal(format!(
        "{id} kept rewinding while its log was read"
    )))
}

/// The open's read: the tail, then every older page back to the first row, so the live
/// harness's open asks come with it. A server before tail reads is read forward; `true` says so.
pub(super) async fn read_open(
    client: &RpcClient,
    id: &str,
    synced: bool,
    tail_reads: bool,
) -> Result<(Read, bool), WireError> {
    if !synced || !tail_reads {
        return Ok((read_whole(client, id, synced).await?, false));
    }
    for attempt in 1..=FOLD_RESTARTS {
        match read_back(client, id).await {
            Ok(Some(read)) => return Ok((read, false)),
            Ok(None) => {}
            Err(e)
                if matches!(
                    e.code.as_str(),
                    "unsupported_command" | "invalid_request" | "unreadable_request"
                ) =>
            {
                return Ok((read_whole(client, id, synced).await?, true));
            }
            Err(e) if attempt < FOLD_RESTARTS && epoch_advanced(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Err(WireError::internal(format!(
        "{id} kept rewinding while its log was read"
    )))
}

async fn read_back(client: &RpcClient, id: &str) -> Result<Option<Read>, WireError> {
    let tail = client
        .list_session_turns(id.to_string(), LogCursor::Tail, FOLD_PAGE)
        .await?;
    let mut pages = vec![tail.entries];
    let mut next = tail.prev_cursor;
    while let Some(cursor) = next {
        let page = client
            .list_session_turns(id.to_string(), cursor, FOLD_PAGE)
            .await?;
        // A rewind cut the row it reads back from.
        if page.reset_rev != tail.reset_rev {
            return Ok(None);
        }
        next = page.prev_cursor;
        pages.push(page.entries);
    }
    Ok(Some(Read {
        entries: pages.into_iter().rev().flatten().collect(),
        cursor: tail.next_cursor,
        revs: Some(Revs {
            rev: tail.rev,
            reset_rev: tail.reset_rev,
        }),
        open: tail.open_request_ids,
    }))
}
