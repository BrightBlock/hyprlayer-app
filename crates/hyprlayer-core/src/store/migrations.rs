use rusqlite::Connection;

const MIGRATIONS: &[&str] = &[
    "
    CREATE TABLE work_items (
        id            TEXT PRIMARY KEY,
        project_path  TEXT NOT NULL,
        title         TEXT NOT NULL,
        slug          TEXT NOT NULL,
        branch        TEXT NOT NULL,
        worktree_path TEXT NOT NULL,
        base_branch   TEXT NOT NULL,
        stage         TEXT NOT NULL DEFAULT 'general',
        status        TEXT NOT NULL DEFAULT 'active',
        pr_number     INTEGER,
        created_at    REAL NOT NULL,
        updated_at    REAL NOT NULL,
        archived_at   REAL
    );
    CREATE INDEX idx_work_items_project ON work_items(project_path, status);

    CREATE TABLE work_item_docs (
        work_item_id  TEXT NOT NULL REFERENCES work_items(id) ON DELETE CASCADE,
        doc_path      TEXT NOT NULL,
        role          TEXT NOT NULL DEFAULT 'other',
        PRIMARY KEY (work_item_id, doc_path)
    );

    CREATE TABLE sessions (
        id                TEXT PRIMARY KEY,
        work_item_id      TEXT NOT NULL REFERENCES work_items(id) ON DELETE CASCADE,
        stage             TEXT NOT NULL,
        claude_session_id TEXT,
        cwd               TEXT NOT NULL,
        state             TEXT NOT NULL,
        model             TEXT,
        cost_usd          REAL,
        started_at        REAL NOT NULL,
        ended_at          REAL,
        exit_summary      TEXT
    );
    CREATE INDEX idx_sessions_work_item ON sessions(work_item_id);

    CREATE TABLE session_events (
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        seq        INTEGER NOT NULL,
        kind       TEXT NOT NULL,
        payload    TEXT NOT NULL,
        created_at REAL NOT NULL,
        PRIMARY KEY (session_id, seq)
    );

    CREATE TABLE orphan_pids (
        pid        INTEGER NOT NULL,
        session_id TEXT NOT NULL,
        spawned_at REAL NOT NULL,
        PRIMARY KEY (pid, session_id)
    );
    ",
    "
    ALTER TABLE work_items RENAME TO workstreams;
    ALTER TABLE work_item_docs RENAME TO workstream_docs;
    ALTER TABLE workstream_docs RENAME COLUMN work_item_id TO workstream_id;
    ALTER TABLE sessions RENAME COLUMN work_item_id TO workstream_id;
    ",
    "
    CREATE TABLE projects (
        path        TEXT PRIMARY KEY,
        name        TEXT NOT NULL,
        origin_url  TEXT,
        source      TEXT NOT NULL DEFAULT 'clone',
        created_at  REAL NOT NULL
    );
    ",
    "
    ALTER TABLE workstreams ADD COLUMN worktree_mode TEXT NOT NULL DEFAULT 'isolated';
    ",
    "
    ALTER TABLE sessions ADD COLUMN harness TEXT NOT NULL DEFAULT 'claude';
    ",
    "
    ALTER TABLE projects ADD COLUMN position REAL NOT NULL DEFAULT 0;
    ",
    "
    CREATE TABLE workstream_archives (
        workstream_id  TEXT PRIMARY KEY REFERENCES workstreams(id) ON DELETE CASCADE,
        archived_at    REAL NOT NULL,
        purge_after    REAL NOT NULL,
        kept_at        REAL,
        size_bytes     REAL,
        uncommitted    INTEGER,
        unpushed       INTEGER,
        scanned_at     REAL,
        pr_number      INTEGER,
        pr_state       TEXT,
        pr_checked_at  REAL
    );
    ",
    "
    ALTER TABLE sessions ADD COLUMN title TEXT;
    ",
    "
    ALTER TABLE sessions ADD COLUMN first_input TEXT;
    ",
    "
    ALTER TABLE sessions ADD COLUMN archived_at REAL;
    ",
    "
    ALTER TABLE sessions ADD COLUMN rev INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE sessions ADD COLUMN reset_rev INTEGER NOT NULL DEFAULT 0;
    UPDATE sessions SET rev = (
        SELECT COUNT(*) FROM session_events e
         WHERE e.session_id = sessions.id
           AND e.kind IN ('userMessage', 'assistantText', 'toolResult', 'rewound')
    );
    ",
    "
    CREATE TABLE reviews (
        id            TEXT PRIMARY KEY,
        workstream_id TEXT NOT NULL UNIQUE REFERENCES workstreams(id) ON DELETE CASCADE,
        status        TEXT NOT NULL DEFAULT 'in_progress',
        notes_offset  INTEGER NOT NULL DEFAULT 0,
        created_at    REAL NOT NULL,
        updated_at    REAL NOT NULL
    );
    CREATE TABLE review_rounds (
        id            TEXT PRIMARY KEY,
        review_id     TEXT NOT NULL REFERENCES reviews(id) ON DELETE CASCADE,
        number        INTEGER NOT NULL,
        verdict       TEXT NOT NULL,
        summary       TEXT,
        message       TEXT,
        viewed_count  INTEGER NOT NULL,
        file_count    INTEGER NOT NULL,
        comment_count INTEGER NOT NULL,
        submitted_at  REAL NOT NULL,
        delivered_at  REAL,
        UNIQUE (review_id, number)
    );
    CREATE TABLE review_round_files (
        round_id    TEXT NOT NULL REFERENCES review_rounds(id) ON DELETE CASCADE,
        path        TEXT NOT NULL,
        content_oid TEXT NOT NULL,
        PRIMARY KEY (round_id, path)
    );
    CREATE TABLE review_comments (
        id           TEXT PRIMARY KEY,
        review_id    TEXT NOT NULL REFERENCES reviews(id) ON DELETE CASCADE,
        parent_id    TEXT REFERENCES review_comments(id) ON DELETE CASCADE,
        path         TEXT NOT NULL,
        side         TEXT NOT NULL,
        line         INTEGER NOT NULL,
        anchor_text  TEXT NOT NULL,
        body         TEXT NOT NULL,
        state        TEXT NOT NULL DEFAULT 'pending',
        round        INTEGER,
        sent_context TEXT,
        resolved_at  REAL,
        created_at   REAL NOT NULL,
        updated_at   REAL NOT NULL
    );
    CREATE INDEX idx_review_comments_review ON review_comments(review_id, path);
    CREATE TABLE review_viewed (
        review_id   TEXT NOT NULL REFERENCES reviews(id) ON DELETE CASCADE,
        path        TEXT NOT NULL,
        content_oid TEXT NOT NULL,
        viewed_at   REAL NOT NULL,
        PRIMARY KEY (review_id, path)
    );
    CREATE TABLE review_notes (
        id          TEXT PRIMARY KEY,
        review_id   TEXT NOT NULL REFERENCES reviews(id) ON DELETE CASCADE,
        fingerprint TEXT NOT NULL,
        path        TEXT NOT NULL,
        line        INTEGER NOT NULL,
        anchor_text TEXT NOT NULL,
        kind        TEXT NOT NULL,
        body        TEXT NOT NULL,
        task        TEXT,
        resolved_at REAL,
        created_at  REAL NOT NULL,
        UNIQUE (review_id, fingerprint)
    );
    ",
    "
    ALTER TABLE review_comments
        ADD COLUMN reply_to_note_id TEXT REFERENCES review_notes(id) ON DELETE SET NULL;
    ",
    // No FK: rows key on the thoughts index's doc id, which is not a DB entity.
    "
    CREATE TABLE doc_reads (
        doc_id        TEXT PRIMARY KEY,
        read_mtime_ms REAL NOT NULL,
        read_hash     INTEGER NOT NULL DEFAULT 0,
        read_size     REAL NOT NULL DEFAULT 0,
        unread        INTEGER NOT NULL DEFAULT 0,
        updated_at    REAL NOT NULL
    );
    CREATE TABLE library_state (
        key   TEXT PRIMARY KEY,
        value REAL NOT NULL
    );
    ",
    // No FK to sessions/workstreams: authorship is history and outlives archive cascades.
    "
    CREATE TABLE doc_agents (
        doc_id        TEXT NOT NULL,
        session_id    TEXT NOT NULL,
        harness       TEXT NOT NULL,
        workstream_id TEXT NOT NULL,
        first_at      REAL NOT NULL,
        last_at       REAL NOT NULL,
        PRIMARY KEY (doc_id, session_id)
    );
    CREATE INDEX idx_doc_agents_doc ON doc_agents(doc_id, last_at);
    ",
    "
    CREATE TABLE goals (
        id                TEXT PRIMARY KEY,
        session_id        TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        workstream_id     TEXT NOT NULL REFERENCES workstreams(id) ON DELETE CASCADE,
        source            TEXT NOT NULL DEFAULT 'composer',
        source_ref        TEXT,
        source_phase      TEXT,
        condition         TEXT NOT NULL,
        work_prompt       TEXT NOT NULL,
        checks            TEXT NOT NULL DEFAULT '[]',
        max_iterations    INTEGER NOT NULL,
        max_cost_usd      REAL,
        max_tokens        INTEGER,
        max_active_secs   INTEGER NOT NULL,
        status            TEXT NOT NULL DEFAULT 'running',
        step              TEXT,
        pause_reason      TEXT,
        end_reason        TEXT,
        iteration         INTEGER NOT NULL DEFAULT 0,
        spent_cost_usd    REAL NOT NULL DEFAULT 0,
        spent_tokens      INTEGER NOT NULL DEFAULT 0,
        cost_baseline_usd REAL,
        token_baseline    INTEGER,
        active_ms         INTEGER NOT NULL DEFAULT 0,
        stall_count       INTEGER NOT NULL DEFAULT 0,
        check_errors      INTEGER NOT NULL DEFAULT 0,
        turn_failures     INTEGER NOT NULL DEFAULT 0,
        harness_crashes   INTEGER NOT NULL DEFAULT 0,
        restart_resumes   INTEGER NOT NULL DEFAULT 0,
        last_outcome      TEXT,
        last_reason       TEXT,
        author_client_id  TEXT,
        author_device     TEXT,
        started_at        REAL NOT NULL,
        updated_at        REAL NOT NULL,
        ended_at          REAL
    );
    CREATE INDEX idx_goals_session ON goals(session_id);
    CREATE UNIQUE INDEX idx_goals_one_live ON goals(session_id) WHERE status IN ('running', 'paused');
    CREATE TABLE goal_iterations (
        goal_id           TEXT NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
        n                 INTEGER NOT NULL,
        client_message_id TEXT NOT NULL,
        started_at        REAL NOT NULL,
        ended_at          REAL,
        turn_status       TEXT,
        cost_usd          REAL,
        tokens            INTEGER,
        outcome           TEXT,
        reason            TEXT,
        results           TEXT NOT NULL DEFAULT '[]',
        progress_hash     TEXT,
        note              TEXT,
        PRIMARY KEY (goal_id, n)
    );
    ",
    "
    ALTER TABLE workstreams ADD COLUMN observed_pr_number INTEGER;
    ALTER TABLE workstreams ADD COLUMN observed_pr_state TEXT;
    ALTER TABLE workstreams ADD COLUMN observed_ref TEXT;
    ",
    "
    ALTER TABLE sessions ADD COLUMN parent_session_id TEXT;
    ALTER TABLE sessions ADD COLUMN origin TEXT NOT NULL DEFAULT 'user';
    ",
    "
    ALTER TABLE sessions ADD COLUMN effort TEXT;
    ",
    "
    ALTER TABLE sessions ADD COLUMN first_turn TEXT;
    ",
    "
    ALTER TABLE sessions ADD COLUMN requested_permission_mode TEXT;
    ",
    "
    ALTER TABLE workstreams ADD COLUMN observed_pr_head TEXT;
    ALTER TABLE workstreams ADD COLUMN observed_pr_tip TEXT;
    ",
    "
    ALTER TABLE workstreams ADD COLUMN parent_workstream_id TEXT;
    CREATE TABLE claude_worktrees (
        workstream_id      TEXT PRIMARY KEY REFERENCES workstreams(id) ON DELETE CASCADE,
        project_path       TEXT NOT NULL,
        name               TEXT NOT NULL,
        harness_session_id TEXT,
        agent_id           TEXT,
        created_head       TEXT
    );
    CREATE INDEX idx_claude_worktrees_name ON claude_worktrees(project_path, name);
    ",
    "
    CREATE TABLE pending_wakes (
        session_id TEXT PRIMARY KEY,
        mid_turn   INTEGER NOT NULL
    );
    ",
    "
    ALTER TABLE goals ADD COLUMN control_request TEXT;
    ",
    "
    CREATE TABLE held_messages (
        session_id    TEXT NOT NULL,
        nonce         TEXT NOT NULL,
        text          TEXT NOT NULL,
        prompt_name   TEXT,
        author_id     TEXT,
        author_device TEXT,
        sender        TEXT,
        project_path  TEXT,
        resent        INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (session_id, nonce)
    );
    ",
    "
    ALTER TABLE sessions ADD COLUMN restart_wakes INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE sessions ADD COLUMN restart_wake_seq INTEGER NOT NULL DEFAULT -1;
    ",
    "
    ALTER TABLE sessions ADD COLUMN actor_state TEXT;
    ",
    "
    CREATE TABLE lead_queue (
        id            TEXT PRIMARY KEY,
        project_path  TEXT NOT NULL REFERENCES projects(path) ON DELETE CASCADE,
        title         TEXT NOT NULL,
        summary       TEXT NOT NULL,
        state         TEXT NOT NULL DEFAULT 'queued',
        workstream_id TEXT,
        position      INTEGER NOT NULL,
        created_at    REAL NOT NULL
    );
    CREATE INDEX idx_lead_queue_project ON lead_queue(project_path, position);
    ",
    "
    CREATE TABLE pty_agents (
        terminal_id         TEXT PRIMARY KEY,
        workstream_id       TEXT NOT NULL REFERENCES workstreams(id) ON DELETE CASCADE,
        engine_id           TEXT NOT NULL,
        launch              TEXT NOT NULL,
        spawned_by          TEXT,
        depth               INTEGER NOT NULL DEFAULT 0,
        mode                TEXT,
        provider_session_id TEXT,
        title               TEXT,
        working             INTEGER NOT NULL DEFAULT 0,
        resumes             INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX idx_pty_agents_workstream ON pty_agents(workstream_id);
    ",
    "
    ALTER TABLE sessions ADD COLUMN person_stopped_at REAL;
    ",
    "
    CREATE TABLE lead_worktree_owners (
        workstream_id TEXT PRIMARY KEY REFERENCES workstreams(id) ON DELETE CASCADE,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        revoked INTEGER NOT NULL DEFAULT 0
    );
    ",
    "
    CREATE TABLE lead_handoffs (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        from_session TEXT NOT NULL,
        to_session TEXT NOT NULL,
        at REAL NOT NULL,
        sessions TEXT NOT NULL,
        terminals TEXT NOT NULL,
        worktrees TEXT NOT NULL,
        reverted INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX idx_lead_handoffs_from ON lead_handoffs(from_session);
    ",
    "
    ALTER TABLE pty_agents ADD COLUMN last_reply TEXT;
    ALTER TABLE pty_agents ADD COLUMN last_reply_stale INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE pty_agents ADD COLUMN status TEXT;
    ALTER TABLE pty_agents ADD COLUMN pending_tasks TEXT NOT NULL DEFAULT '[]';
    ",
    "ALTER TABLE pty_agents ADD COLUMN tasks TEXT;",
    "
    ALTER TABLE workstreams ADD COLUMN lead INTEGER NOT NULL DEFAULT 0;
    UPDATE workstreams SET lead = 1
     WHERE worktree_mode = 'inplace' AND title = 'Lead Engineer'
       AND id IN (SELECT workstream_id FROM sessions WHERE origin = 'lead');
    ",
    "ALTER TABLE sessions ADD COLUMN instructions_hash TEXT;",
    "ALTER TABLE pty_agents ADD COLUMN exited INTEGER NOT NULL DEFAULT 0;",
    "ALTER TABLE held_messages ADD COLUMN attachments TEXT;",
    "ALTER TABLE projects ADD COLUMN icon TEXT;",
    "CREATE INDEX idx_workstream_docs_path ON workstream_docs(doc_path);",
    "
    CREATE TABLE session_context (
        session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
        tokens INTEGER NOT NULL,
        window INTEGER NOT NULL,
        percent INTEGER NOT NULL,
        rows TEXT NOT NULL,
        seq INTEGER NOT NULL,
        logged_at REAL NOT NULL
    );
    ",
    "
    CREATE TABLE session_stops (
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        seq INTEGER NOT NULL,
        client_message_id TEXT
    );
    CREATE INDEX idx_session_stops ON session_stops(session_id, seq);
    ",
    "
    CREATE TABLE partial_replies (
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        start INTEGER NOT NULL,
        text TEXT NOT NULL,
        saved_at REAL NOT NULL,
        PRIMARY KEY (session_id, start)
    ) WITHOUT ROWID;
    ",
    "
    CREATE TABLE lead_threads (
        id         TEXT PRIMARY KEY,
        project_a  TEXT NOT NULL,
        project_b  TEXT NOT NULL,
        removed_a  TEXT,
        removed_b  TEXT,
        subject    TEXT NOT NULL,
        allowed    INTEGER NOT NULL DEFAULT 0,
        created_at REAL NOT NULL
    );
    CREATE TABLE lead_messages (
        seq             INTEGER PRIMARY KEY AUTOINCREMENT,
        id              TEXT NOT NULL UNIQUE,
        thread_id       TEXT NOT NULL REFERENCES lead_threads(id) ON DELETE CASCADE,
        kind            TEXT NOT NULL,
        from_project    TEXT NOT NULL,
        to_project      TEXT NOT NULL,
        from_session    TEXT,
        reply_to        TEXT,
        replaces        TEXT,
        title           TEXT,
        summary         TEXT NOT NULL,
        text            TEXT NOT NULL,
        risks           TEXT NOT NULL DEFAULT '[]',
        state           TEXT NOT NULL,
        review          TEXT,
        send_order      INTEGER,
        cleared_by      TEXT,
        decided_at      REAL,
        decided_by      TEXT,
        reason          TEXT,
        handover        TEXT,
        handover_reason TEXT,
        event           TEXT,
        read_by         TEXT,
        created_at      REAL NOT NULL
    );
    CREATE INDEX idx_lead_messages_thread ON lead_messages(thread_id, seq);
    CREATE INDEX idx_lead_messages_sending ON lead_messages(to_project, send_order)
        WHERE state = 'sending';
    CREATE TABLE lead_pairs (
        project_a  TEXT NOT NULL REFERENCES projects(path) ON DELETE CASCADE,
        project_b  TEXT NOT NULL REFERENCES projects(path) ON DELETE CASCADE,
        unattended INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (project_a, project_b)
    );
    ALTER TABLE lead_queue ADD COLUMN handover_id TEXT;
    ",
    "
    ALTER TABLE lead_threads ADD COLUMN cleared_seq INTEGER;
    ",
    "
    CREATE TABLE merge_lines (
        project_path TEXT NOT NULL REFERENCES projects(path) ON DELETE CASCADE,
        target       TEXT NOT NULL,
        line         TEXT NOT NULL,
        PRIMARY KEY (project_path, target)
    );
    CREATE TABLE merge_checks (
        project_path TEXT PRIMARY KEY REFERENCES projects(path) ON DELETE CASCADE,
        command      TEXT NOT NULL
    );
    ",
    "ALTER TABLE held_messages ADD COLUMN from_person INTEGER NOT NULL DEFAULT 0;",
    "
    CREATE TABLE asked_rewinds (
        session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
        cutoff     INTEGER NOT NULL,
        waiting    TEXT NOT NULL,
        asked_at   REAL NOT NULL
    );
    ",
    "ALTER TABLE sessions ADD COLUMN lead_waits INTEGER NOT NULL DEFAULT 0;",
    "ALTER TABLE workstreams ADD COLUMN archive_on_merge_pending TEXT;",
    "
    ALTER TABLE sessions ADD COLUMN agent_key TEXT;
    ALTER TABLE sessions ADD COLUMN agent_name TEXT;
    ALTER TABLE sessions ADD COLUMN permission_mode_origin TEXT;
    ALTER TABLE sessions ADD COLUMN agent_snapshot TEXT;
    ",
    "ALTER TABLE sessions ADD COLUMN allow_network INTEGER NOT NULL DEFAULT 0;",
];

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let current: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let latest = MIGRATIONS.len() as u32;
    if current > latest {
        tracing::warn!(
            "database schema {current} is newer than this build's {latest}: a newer Hyprlayer wrote it"
        );
    }
    for (i, sql) in MIGRATIONS.iter().enumerate() {
        let version = (i + 1) as u32;
        if current < version {
            tracing::info!("migrating the database schema to {version}");
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", version)?;
            tx.commit()?;
        }
    }
    Ok(())
}
