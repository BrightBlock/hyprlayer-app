//! WHY: main expanded `~/thoughts` by pasting the home in front (`C:\h/thoughts` on Windows,
//! `/h//thoughts` under a home ending in `/`), so rows it keyed by doc id carry that spelling.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hyprlayer_core::index::indexer::{DocMeta, ThoughtQuery};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json};
use hyprlayer_server::client::RpcClient;

const IO: Duration = Duration::from_secs(20);
const MAIN_SESSION: &str = "sess-main";

fn profile_db(sandbox: &Sandbox) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(sandbox.app_data.join("hyprlayer.db"))
        .expect("open the profile database");
    db.busy_timeout(Duration::from_secs(5))
        .expect("set a busy timeout");
    db
}

fn baselines(sandbox: &Sandbox) -> Vec<(String, f64)> {
    let db = profile_db(sandbox);
    let mut stmt = db
        .prepare(
            "SELECT key, value FROM library_state WHERE key LIKE 'read_baseline:%' ORDER BY key",
        )
        .expect("prepare the baseline read");
    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("read baselines")
        .collect::<rusqlite::Result<_>>()
        .expect("decode baselines")
}

fn ids_in(sandbox: &Sandbox, sql: &str) -> Vec<String> {
    let db = profile_db(sandbox);
    let mut stmt = db.prepare(sql).expect("prepare the id read");
    stmt.query_map([], |row| row.get(0))
        .expect("read ids")
        .collect::<rusqlite::Result<_>>()
        .expect("decode ids")
}

fn keyed_rows(sandbox: &Sandbox) -> Vec<(String, String, String)> {
    let db = profile_db(sandbox);
    let mut stmt = db
        .prepare(
            "SELECT 'doc_reads', doc_id, unread || ':' || updated_at FROM doc_reads
             UNION ALL SELECT 'doc_agents', doc_id, session_id || ':' || first_at || ':' || last_at FROM doc_agents
             UNION ALL SELECT 'baseline', key, CAST(value AS TEXT) FROM library_state WHERE key LIKE 'read_baseline:%'
             ORDER BY 1, 2, 3",
        )
        .expect("prepare the keyed-row read");
    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("read keyed rows")
        .collect::<rusqlite::Result<_>>()
        .expect("decode keyed rows")
}

fn file_mtime_ms(path: &Path) -> f64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn write_at(path: &Path, content: &str, mtime_ms: f64) {
    std::fs::write(path, content).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
    let at = UNIX_EPOCH + Duration::from_millis(mtime_ms as u64);
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(at))
        .unwrap_or_else(|e| panic!("set mtime {}: {e}", path.display()));
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

async fn await_docs(
    client: &RpcClient,
    within: Duration,
    ready: impl Fn(&[DocMeta]) -> bool,
) -> Vec<DocMeta> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let items = client
            .query_docs(ThoughtQuery::default())
            .await
            .map(|r| r.items)
            .unwrap_or_default();
        if ready(&items) || tokio::time::Instant::now() >= deadline {
            return items;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn await_baseline(sandbox: &Sandbox, within: Duration) -> Option<f64> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if let Some((_, at)) = baselines(sandbox).into_iter().next() {
            return Some(at);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn find<'a>(items: &'a [DocMeta], id: &str) -> Option<&'a DocMeta> {
    items.iter().find(|d| d.id == id)
}

fn state(items: &[DocMeta], id: &str) -> Value {
    find(items, id).map_or(json!(null), |d| {
        json!({
            "unread": d.unread,
            "agent": d.agent.as_ref().map(|a| a.session_id.clone()),
        })
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_marks_and_attribution_survive_a_respelled_root() {
    let mut sandbox = Sandbox::new();
    // WHY: Windows' runtime home is USERPROFILE, and main's `/` after it is already a respelling.
    let home = if cfg!(windows) {
        sandbox.home.display().to_string()
    } else {
        let home = format!("{}/", sandbox.home.display());
        sandbox.set_env("HOME", home.clone());
        home
    };
    let root = sandbox.home.join("thoughts");
    let under = |parts: &[&str]| {
        parts
            .iter()
            .fold(root.clone(), |path, part| path.join(part))
    };
    let read = under(&["repos", "proj", "shared", "plans", "read.md"]);
    let fresh = under(&["global", "shared", "fresh.md"]);
    for doc in [&read, &fresh] {
        std::fs::create_dir_all(doc.parent().expect("a doc has a folder")).expect("mkdir");
        std::fs::write(doc, "# seeded\n").expect("seed a doc");
    }
    let mut config = sandbox.read_json(&sandbox.cli_config());
    config["thoughts"] = json!({
        "user": "e2e",
        "backend": {
            "kind": "git",
            "thoughtsRepo": "~/thoughts",
            "reposDir": "repos",
            "globalDir": "global",
        },
        "repoMappings": {},
        "profiles": {},
    });
    std::fs::write(
        sandbox.cli_config(),
        serde_json::to_vec_pretty(&config).expect("encode the CLI config"),
    )
    .expect("seed the thoughts config");

    let head_root = root.to_string_lossy().into_owned();
    let main_root = format!("{home}/thoughts");
    let respell = |id: &str| {
        id.strip_prefix(&head_root)
            .map(|rest| format!("{main_root}{rest}"))
            .unwrap_or_else(|| id.to_string())
    };
    let read_id = read.to_string_lossy().into_owned();
    let fresh_id = fresh.to_string_lossy().into_owned();
    let mut j = Journey::new("doc_ids_respelled", &sandbox);

    j.step("index ~/thoughts");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let items = await_docs(&client, IO, |items| {
        find(items, &read_id).is_some() && find(items, &fresh_id).is_some()
    })
    .await;
    let baseline = await_baseline(&sandbox, IO).await;
    j.guard(
        "both docs are listed and the read baseline is stamped",
        find(&items, &read_id).is_some() && find(&items, &fresh_id).is_some() && baseline.is_some(),
        json!({ "listed": items.len(), "baselines": baselines(&sandbox).len() }),
    );
    let baseline = baseline.unwrap_or_else(now_ms);

    j.step("edit both after the baseline, read one and credit it to a session");
    let edited = baseline + 5_000.0;
    write_at(&read, "# read after its edit\n", edited);
    write_at(&fresh, "# edited, never opened\n", edited);
    let items = await_docs(&client, IO, |items| {
        [(&read_id, &read), (&fresh_id, &fresh)]
            .iter()
            .all(|(id, path)| {
                find(items, id).is_some_and(|d| d.mtime_ms == file_mtime_ms(path) && d.unread)
            })
    })
    .await;
    let unread = [&read_id, &fresh_id]
        .iter()
        .all(|id| find(&items, id).is_some_and(|d| d.unread));
    let marked = j
        .call(
            &client,
            Request::MarkDocRead {
                id: read_id.clone(),
            },
        )
        .await
        .is_ok();
    profile_db(&sandbox)
        .execute(
            "INSERT INTO doc_agents (doc_id, session_id, harness, workstream_id, first_at, last_at)
             VALUES (?1, ?2, 'claude', 'ws-main', ?3, ?3)",
            rusqlite::params![read_id, MAIN_SESSION, now_ms()],
        )
        .expect("credit the doc to a session");
    let items = await_docs(&client, IO, |items| {
        find(items, &read_id).is_some_and(|d| !d.unread && d.agent.is_some())
    })
    .await;
    j.guard(
        "both edits read unread, then the one marked read is read and credited",
        unread
            && marked
            && find(&items, &read_id).is_some_and(|d| {
                !d.unread
                    && d.agent
                        .as_ref()
                        .is_some_and(|a| a.session_id == MAIN_SESSION)
            }),
        json!({ "read": state(&items, &read_id), "fresh": state(&items, &fresh_id) }),
    );
    let stopped = server.shutdown(&client).await;

    j.step("spell the stored rows as main wrote them");
    let main_read_id = respell(&read_id);
    {
        let db = profile_db(&sandbox);
        for table in ["doc_reads", "doc_agents"] {
            db.execute(
                &format!("UPDATE {table} SET doc_id = ?2 WHERE doc_id = ?1"),
                rusqlite::params![read_id, main_read_id],
            )
            .expect("respell a doc row");
        }
        db.execute(
            "UPDATE library_state SET key = ?2 WHERE key = ?1",
            rusqlite::params![
                format!("read_baseline:{head_root}"),
                format!("read_baseline:{main_root}")
            ],
        )
        .expect("respell the baseline");
        db.execute(
            "INSERT INTO doc_reads (doc_id, read_mtime_ms, unread, updated_at) VALUES (?1, 0, 1, 1)",
            rusqlite::params![read_id],
        )
        .expect("seed an older read row under the current spelling");
        db.execute(
            "INSERT INTO doc_agents (doc_id, session_id, harness, workstream_id, first_at, last_at)
             VALUES (?1, 'sess-older', 'codex', 'ws-older', 1, 1)",
            rusqlite::params![read_id],
        )
        .expect("seed an older attribution under the current spelling");
        db.execute(
            "INSERT INTO library_state (key, value) VALUES (?1, ?2)",
            rusqlite::params![format!("read_baseline:{head_root}"), edited + 60_000.0],
        )
        .expect("seed a later baseline under the current spelling");
    }
    let main_rows = |sandbox: &Sandbox| {
        ids_in(
            sandbox,
            "SELECT doc_id FROM doc_reads UNION ALL SELECT doc_id FROM doc_agents
             UNION ALL SELECT substr(key, 15) FROM library_state WHERE key LIKE 'read_baseline:%'",
        )
        .into_iter()
        .filter(|id| id.starts_with(&main_root))
        .count()
    };
    j.guard(
        "the server stopped, and main's spelling differs from the current one",
        stopped.status.success() && main_root != head_root && main_rows(&sandbox) == 3,
        json!({ "differs": main_root != head_root, "mainRows": main_rows(&sandbox) }),
    );

    j.step("start again: the rows follow the doc to its current id");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let items = await_docs(&client, IO, |items| {
        find(items, &read_id).is_some_and(|d| !d.unread && d.agent.is_some())
            && find(items, &fresh_id).is_some()
    })
    .await;
    let read_now = find(&items, &read_id);
    j.guard(
        "the doc read under main's spelling is still read",
        read_now.is_some_and(|d| !d.unread),
        json!({ "read": state(&items, &read_id) }),
    );
    j.guard(
        "its attribution under main's spelling still shows, over an older one",
        read_now
            .and_then(|d| d.agent.as_ref())
            .is_some_and(|a| a.session_id == MAIN_SESSION),
        json!({ "read": state(&items, &read_id) }),
    );
    j.guard(
        "a doc edited after main's baseline and never opened is still unread",
        find(&items, &fresh_id).is_some_and(|d| d.unread),
        json!({ "fresh": state(&items, &fresh_id) }),
    );
    let stamps = baselines(&sandbox);
    let reads = ids_in(&sandbox, "SELECT doc_id FROM doc_reads");
    let agents = ids_in(&sandbox, "SELECT doc_id FROM doc_agents");
    j.guard(
        "one row per key is left, under the current spelling, with the first baseline",
        main_rows(&sandbox) == 0
            && reads == [read_id.clone()]
            && agents.len() == 2
            && agents.iter().all(|id| *id == read_id)
            && stamps.len() == 1
            && stamps[0].1 == baseline,
        json!({
            "mainRows": main_rows(&sandbox),
            "readRows": reads.len(),
            "agentRows": agents.len(),
            "baselines": stamps.len(),
            "firstBaseline": stamps.first().is_some_and(|(_, at)| *at == baseline),
        }),
    );
    let rows = keyed_rows(&sandbox);
    server.shutdown(&client).await;

    j.step("a third start changes nothing");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let items = await_docs(&client, IO, |items| {
        find(items, &read_id).is_some_and(|d| !d.unread && d.agent.is_some())
    })
    .await;
    // WHY: the rekey runs after the scan that lists the docs, so give it the same settle as a rescan.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let again = keyed_rows(&sandbox);
    j.guard(
        "the stored rows are unchanged and the doc is still read and credited",
        again == rows && find(&items, &read_id).is_some_and(|d| !d.unread && d.agent.is_some()),
        json!({ "unchanged": again == rows, "read": state(&items, &read_id) }),
    );

    j.step("shutdown");
    let stopped = server.shutdown(&client).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );
    j.finish();
}

const MANY_DOCS: usize = 3_000;
const OTHER_LINKS: usize = 60_000;
const WORKSTREAMS: usize = 1_000;
const STALL_BOUND: Duration = Duration::from_millis(1_500);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_respell_never_stalls_the_database() {
    let mut sandbox = Sandbox::new();
    let home = if cfg!(windows) {
        sandbox.home.display().to_string()
    } else {
        let home = format!("{}/", sandbox.home.display());
        sandbox.set_env("HOME", home.clone());
        home
    };
    let root = sandbox.home.join("thoughts");
    let plans = root.join("repos").join("proj").join("shared").join("plans");
    std::fs::create_dir_all(&plans).expect("mkdir");
    let docs: Vec<String> = (0..MANY_DOCS)
        .map(|i| {
            let doc = plans.join(format!("plan-{i}.md"));
            std::fs::write(&doc, "# seeded\n").expect("seed a doc");
            doc.to_string_lossy().into_owned()
        })
        .collect();
    let mut config = sandbox.read_json(&sandbox.cli_config());
    config["thoughts"] = json!({
        "user": "e2e",
        "backend": {
            "kind": "git",
            "thoughtsRepo": "~/thoughts",
            "reposDir": "repos",
            "globalDir": "global",
        },
        "repoMappings": {},
        "profiles": {},
    });
    std::fs::write(
        sandbox.cli_config(),
        serde_json::to_vec_pretty(&config).expect("encode the CLI config"),
    )
    .expect("seed the thoughts config");
    let head_root = root.to_string_lossy().into_owned();
    let main_root = format!("{home}/thoughts");
    let respell = |id: &str| {
        id.strip_prefix(&head_root)
            .map(|rest| format!("{main_root}{rest}"))
            .unwrap_or_else(|| id.to_string())
    };
    let mut j = Journey::new("doc_ids_respelled_at_scale", &sandbox);

    j.step("create the profile database");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let stopped = server.shutdown(&client).await;
    j.guard(
        "the server stopped cleanly",
        stopped.status.success(),
        json!({ "exit": stopped.status.code() }),
    );

    j.step("seed every doc's rows under main's spelling, beside many other links");
    let worktree = sandbox.root.join("worktree");
    std::fs::create_dir_all(&worktree).expect("mkdir the worktree");
    {
        let mut db = profile_db(&sandbox);
        let tx = db.transaction().expect("begin the seed");
        let workstream = |i: usize| format!("ws-{}", i % WORKSTREAMS);
        for i in 0..WORKSTREAMS {
            tx.execute(
                "INSERT INTO workstreams (id, project_path, title, slug, branch, worktree_path, base_branch,
                                          created_at, updated_at)
                 VALUES (?1, ?2, ?1, ?1, ?1, ?2, 'main', 1, 1)",
                rusqlite::params![workstream(i), worktree.to_string_lossy()],
            )
            .expect("seed a workstream");
        }
        for (i, doc) in docs.iter().enumerate() {
            let old = respell(doc);
            tx.execute(
                "INSERT INTO doc_reads (doc_id, read_mtime_ms, unread, updated_at) VALUES (?1, 0, 0, 1)",
                rusqlite::params![old],
            )
            .expect("seed a read");
            tx.execute(
                "INSERT INTO doc_agents (doc_id, session_id, harness, workstream_id, first_at, last_at)
                 VALUES (?1, ?2, 'claude', ?3, 1, 1)",
                rusqlite::params![old, MAIN_SESSION, workstream(i)],
            )
            .expect("seed an attribution");
            tx.execute(
                "INSERT INTO workstream_docs (workstream_id, doc_path, role) VALUES (?1, ?2, 'plan')",
                rusqlite::params![workstream(i), old],
            )
            .expect("seed a link");
        }
        for i in 0..OTHER_LINKS {
            tx.execute(
                "INSERT INTO workstream_docs (workstream_id, doc_path, role) VALUES (?1, ?2, 'other')",
                rusqlite::params![workstream(i), format!("elsewhere/{i}.md")],
            )
            .expect("seed another link");
        }
        tx.commit().expect("commit the seed");
    }
    let moved = |sandbox: &Sandbox| {
        let count = |table: &str, column: &str| {
            profile_db(sandbox)
                .query_row(
                    &format!("SELECT count(*) FROM {table} WHERE {column} LIKE ?1 || '%'"),
                    rusqlite::params![head_root],
                    |row| row.get::<_, i64>(0),
                )
                .expect("count moved rows") as usize
        };
        [
            count("doc_reads", "doc_id"),
            count("doc_agents", "doc_id"),
            count("workstream_docs", "doc_path"),
        ]
    };
    j.guard(
        "main's spelling differs, and no row is under the current one yet",
        main_root != head_root && moved(&sandbox) == [0, 0, 0],
        json!({ "differs": main_root != head_root, "moved": moved(&sandbox) }),
    );

    j.step("start again: every row moves while the database keeps answering");
    let started = tokio::time::Instant::now();
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let deadline = started + Duration::from_secs(120);
    let (mut slowest, mut probes, mut probed_before_move) = (Duration::ZERO, 0usize, false);
    let all = [MANY_DOCS; 3];
    let finished = loop {
        let before = moved(&sandbox);
        if before == all {
            break true;
        }
        if tokio::time::Instant::now() >= deadline {
            break false;
        }
        let at = tokio::time::Instant::now();
        let _ = client.project_source_of("probe".to_string()).await;
        slowest = slowest.max(at.elapsed());
        probes += 1;
        probed_before_move |= before == [0, 0, 0];
    };
    j.note(
        "respell_at_scale",
        json!({
            "docs": MANY_DOCS,
            "otherLinks": OTHER_LINKS,
            "probes": probes,
            "slowestProbeMs": slowest.as_millis() as u64,
            "untilMovedMs": started.elapsed().as_millis() as u64,
        }),
    );
    j.guard(
        "every read, attribution and link follows its doc to the current spelling",
        finished,
        json!({ "moved": moved(&sandbox) }),
    );
    j.guard(
        "the database answered within the bound while the rows moved",
        probed_before_move && slowest < STALL_BOUND,
        json!({ "probedBeforeMove": probed_before_move, "withinBound": slowest < STALL_BOUND }),
    );

    j.step("shutdown");
    let stopped = server.shutdown(&client).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );
    j.finish();
}
