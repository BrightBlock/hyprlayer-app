//! The save contract: `split`/`compose` round-trip body and frontmatter
//! losslessly (BOM, CRLF, malformed YAML, unknown keys), and `resolve_related`
//! matches `related:` values by stem, path, URL and title.

use std::collections::HashMap;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_core::docs::frontmatter::{FmPatch, FmValue};
use hyprlayer_core::docs::parts::split;
use hyprlayer_core::index::indexer::ThoughtQuery;
use hyprlayer_core::runtime::library::{CreateDocumentRequest, FrontmatterEdit};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;

const PLAIN: &str = "---\ntitle: Plain\ntype: note\ndate: 2026-01-01\nstatus: active\ntags: [alpha, beta]\nrelated: []\n---\n\n# Plain\n\nBody text.\n";

const CRLF: &str = "---\r\ntitle: Crlf\r\ntype: note\r\ndate: 2026-01-01\r\n---\r\n\r\n# Crlf\r\n\r\nBody line.\r\n";

const NO_FRONTMATTER: &str = "# Heading\n\nJust a body, no frontmatter.\n";

const MALFORMED: &str =
    "---\ntitle: Malformed\ntags: [alpha, beta\n---\n\nBody after malformed frontmatter.\n";

const DOTS_CLOSER: &str = "---\ntitle: Dots closer\ntype: note\n...\nBody after dots closer.\n";

const UNKNOWN_KEYS: &str = "---\n# owner: platform team\ntitle: Unknown keys\ntype: note\nstatus: draft\nticket: null\ngit_commit: abc123\nbranch: feature/x\nmeta: {a: 1}\n# trailing comment\n---\n\nBody with unknown keys preserved.\n";

const BOM: &str = "\u{FEFF}---\ntitle: Bom\ntype: note\n---\n\nBody after BOM.\n";

const EMPTY_BLOCK: &str = "---\n---\n\nEmpty block body.\n";

const MIXED_EOL: &str = "---\r\ntitle: Mixed eol\r\ntype: note\r\n---\r\nLine one (LF)\nLine two (CRLF)\r\nLine three (LF)\n";

fn related_forms(mapped_other: &str) -> String {
    format!(
        "---\ntitle: Related forms\ntype: note\nrelated:\n  - Anchor\n  - plain\n  - thoughts/shared/notes/plain.md\n  - https://example.com/spec\n  - missing-stem\n  - 2026-01-01-twin\n  - 2026-01-01-dup-stem\n  - \"[[plain]]\"\n  - repos/{mapped_other}/shared/notes/2026-01-01-dup-stem.md\n---\n\nBody.\n"
    )
}

struct Fixture {
    name: &'static str,
    content: String,
    path: PathBuf,
    id: String,
}

fn file_mtime_ms(path: &Path) -> f64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// Polls `QueryDocs` directly (not through `j.call`, so the polls stay out of
/// the transcript) until every fixture is present with an up-to-date mtime.
async fn await_indexed(client: &RpcClient, fixtures: &[Fixture], within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if let Ok(result) = client.query_docs(ThoughtQuery::default()).await {
            let all_fresh = fixtures.iter().all(|f| {
                result.items.iter().any(|item| {
                    item.id == f.id && (item.mtime_ms - file_mtime_ms(&f.path)).abs() < 0.5
                })
            });
            if all_fresh {
                return true;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn evidence_map(names: &[&str], f: impl Fn(&str) -> Value) -> Value {
    let map: serde_json::Map<String, Value> = names.iter().map(|n| (n.to_string(), f(n))).collect();
    Value::Object(map)
}

fn f64_at(value: &Value, pointer: &str) -> f64 {
    value
        .pointer(pointer)
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

fn opt_str_at(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn strs_at(value: &Value, pointer: &str) -> Vec<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn no_op_patch() -> FrontmatterEdit {
    FrontmatterEdit::Patch(FmPatch::default())
}

async fn create_doc(
    j: &mut Journey,
    client: &RpcClient,
    project: &str,
    scope: &str,
    doc_type: &str,
    title: &str,
    date: &str,
) -> Value {
    j.call(
        client,
        Request::CreateDoc {
            input: CreateDocumentRequest {
                project_repo_path: Some(project.to_string()),
                scope: scope.into(),
                doc_type: doc_type.into(),
                title: title.into(),
                date: date.into(),
                ticket: None,
                tags: vec![],
            },
        },
    )
    .await
    .expect("create_doc")
}

fn note(title: &str, body: &str) -> String {
    format!("---\ntitle: {title}\ntype: note\n---\n\n{body}")
}

fn profile_root(sandbox: &Sandbox, name: &str) -> PathBuf {
    let root = sandbox.root.join(format!("{name}-thoughts"));
    for dir in ["repos", "global/shared"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    root
}

async fn eventually<F: Future<Output = bool>>(within: Duration, check: impl Fn() -> F) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if check().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn indexed_sizes(client: &RpcClient) -> HashMap<PathBuf, u64> {
    client
        .query_docs(ThoughtQuery::default())
        .await
        .expect("query_docs")
        .items
        .into_iter()
        .map(|item| (item.id.into(), item.size_bytes as u64))
        .collect()
}

async fn rename_dir(from: &Path, to: &Path) {
    let renamed = eventually(Duration::from_secs(5), || async {
        std::fs::rename(from, to).is_ok()
    })
    .await;
    assert!(renamed, "could not rename {}", from.display());
}

fn on_disk(dir: &Path) -> HashMap<PathBuf, u64> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|entry| listed(entry.path()))
        .collect()
}

fn listed(path: PathBuf) -> HashMap<PathBuf, u64> {
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => on_disk(&path),
        Ok(meta) if path.extension().is_some_and(|ext| ext == "md") => {
            HashMap::from([(path, meta.len())])
        }
        _ => HashMap::new(),
    }
}

fn on_disk_as(parent: &Path, name: &str) -> HashMap<PathBuf, u64> {
    std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().to_lowercase() == name.to_lowercase())
        .flat_map(|entry| listed(entry.path()))
        .collect()
}

async fn lists_as_on_disk(client: &RpcClient, parent: &Path, name: &str) -> bool {
    let prefix = parent.join(name).to_string_lossy().to_lowercase();
    let indexed: HashMap<PathBuf, u64> = indexed_sizes(client)
        .await
        .into_iter()
        .filter(|(path, _)| {
            let path = path.to_string_lossy().to_lowercase();
            path == prefix || path.starts_with(&format!("{prefix}{}", std::path::MAIN_SEPARATOR))
        })
        .collect();
    indexed == on_disk_as(parent, name)
}

fn link(target: &Path, at: &Path) -> bool {
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(target, at);
    #[cfg(windows)]
    let linked = if target.is_dir() {
        std::os::windows::fs::symlink_dir(target, at)
    } else {
        std::os::windows::fs::symlink_file(target, at)
    };
    linked.is_ok()
}

// WHY: Windows drops a trailing space from a path's last name unless the path is verbatim.
fn verbatim(path: &Path) -> PathBuf {
    match cfg!(windows) {
        true => PathBuf::from(format!(
            r"\\?\{}",
            path.display().to_string().replace('/', "\\")
        )),
        false => path.to_path_buf(),
    }
}

#[cfg(windows)]
fn windows_prefix_parts(root: &Path) -> Option<(String, String, String, String)> {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumeNameForVolumeMountPointW(
            mount_point: *const u16,
            volume_name: *mut u16,
            len: u32,
        ) -> i32;
        fn QueryDosDeviceW(device: *const u16, target: *mut u16, max: u32) -> u32;
    }
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let from_wide = |buf: &[u16]| {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        std::ffi::OsString::from_wide(&buf[..len])
            .to_string_lossy()
            .into_owned()
    };
    let shown = root.display().to_string();
    let (drive, rel) = shown.split_once('\\')?;
    let mut vol_buf = [0u16; 260];
    let mount = wide(&format!("{drive}\\"));
    // SAFETY: `mount` is NUL-terminated and `vol_buf` holds its stated length.
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(
            mount.as_ptr(),
            vol_buf.as_mut_ptr(),
            vol_buf.len() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    let vol = from_wide(&vol_buf)
        .trim_start_matches(r"\\?\")
        .trim_end_matches('\\')
        .to_string();
    let mut dev_buf = [0u16; 260];
    let dev = wide(drive);
    // SAFETY: `dev` is NUL-terminated and `dev_buf` holds its stated length.
    let n = unsafe { QueryDosDeviceW(dev.as_ptr(), dev_buf.as_mut_ptr(), dev_buf.len() as u32) };
    if n == 0 {
        return None;
    }
    let nt_dev = from_wide(&dev_buf).trim_start_matches('\\').to_string();
    let unc = format!(r"127.0.0.1\{}$", drive.trim_end_matches(':'));
    Some((vol, nt_dev, unc, rel.to_string()))
}

#[cfg(not(windows))]
fn windows_prefix_parts(_root: &Path) -> Option<(String, String, String, String)> {
    None
}

const DRIVE_CWDS: [(&str, char); 8] = [
    ("=M:", 'M'),
    ("=N:", 'N'),
    ("=O:", 'O'),
    ("=P:", 'P'),
    ("=V:", 'V'),
    ("=W:", 'W'),
    ("=Y:", 'Y'),
    ("=Z:", 'Z'),
];

// WHY: a bare `X:` names the process's current folder on X:, which Windows keeps in a `=X:` variable.
struct SubstDrive(Option<char>);

impl SubstDrive {
    fn map(sandbox: &mut Sandbox) -> Self {
        Self(cfg!(windows).then(|| {
            std::fs::create_dir_all(sandbox.root.join("drive-cwd")).unwrap();
            let (key, letter) = DRIVE_CWDS
                .into_iter()
                .find(|(_, letter)| {
                    !Path::new(&format!("{letter}:\\")).exists()
                        && std::process::Command::new("subst")
                            .arg(format!("{letter}:"))
                            .arg(&sandbox.root)
                            .status()
                            .is_ok_and(|status| status.success())
                })
                .expect("a free drive letter to subst");
            sandbox.set_env(key, format!(r"{letter}:\drive-cwd"));
            letter
        }))
    }
}

impl Drop for SubstDrive {
    fn drop(&mut self) {
        if let Some(letter) = self.0 {
            let _ = std::process::Command::new("subst")
                .args([format!("{letter}:"), "/D".into()])
                .status();
        }
    }
}

fn is_current(sizes: &HashMap<PathBuf, u64>, path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| sizes.get(path) == Some(&m.len()))
}

struct Rescan<'a> {
    sandbox: &'a Sandbox,
    finished_line: String,
    ops: usize,
    overlapped: usize,
    tail: usize,
    walking: bool,
}

impl<'a> Rescan<'a> {
    fn of(sandbox: &'a Sandbox, roots: usize) -> Self {
        Self {
            sandbox,
            finished_line: format!("across {roots} roots"),
            ops: 0,
            overlapped: 0,
            tail: 0,
            walking: false,
        }
    }

    fn is_walking(&self) -> bool {
        let log = self.sandbox.server_log();
        log.rfind("changed; reloading it") > log.rfind("thoughts index: ")
    }

    fn is_finished(&self) -> bool {
        self.sandbox.server_log().contains(&self.finished_line)
    }

    async fn next_op(&mut self, max: usize, tail: usize) -> Option<usize> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while !self.is_finished() && (!self.is_walking() || self.ops >= max - tail) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the rescan did not finish"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if self.is_finished() {
            self.tail += 1;
        }
        self.walking = self.is_walking();
        tokio::time::sleep(Duration::from_millis(15)).await;
        (self.tail <= tail).then_some(self.ops)
    }

    fn op_done(&mut self) {
        self.ops += 1;
        if self.walking && self.is_walking() {
            self.overlapped += 1;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doc_round_trip() {
    let mut sandbox = Sandbox::new();
    let drive = SubstDrive::map(&mut sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("doc_round_trip", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;

    j.step("set up the fixtures");
    let anchor = create_doc(
        &mut j,
        &client,
        &project,
        "shared",
        "note",
        "Anchor",
        "2026-01-01",
    )
    .await;
    let anchor_id = text(&anchor, "/id");
    j.alias(&anchor_id, "$ANCHOR");
    let anchor_path = j
        .call(
            &client,
            Request::ResolveDocPath {
                id: anchor_id.clone(),
            },
        )
        .await
        .expect("resolve_doc_path");
    let anchor_abs = text(&anchor_path, "");
    let notes_dir = Path::new(&anchor_abs)
        .parent()
        .expect("anchor has a parent dir")
        .to_path_buf();

    let demo_dup = create_doc(
        &mut j,
        &client,
        &project,
        "shared",
        "note",
        "Dup stem",
        "2026-01-01",
    )
    .await;
    let demo_dup_id = text(&demo_dup, "/id");
    j.alias(&demo_dup_id, "$DEMO_DUP");

    let other_repo = sandbox.fixture_repo("other", &[("README.md", "# other\n")]);
    let imported_other = j
        .call(
            &client,
            Request::ImportProject {
                path: sandbox.as_given(&other_repo).display().to_string(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: None,
                bootstrap_user: None,
            },
        )
        .await
        .expect("import_project (other)");
    let other_project = text(&imported_other, "/path");

    let other_dup = create_doc(
        &mut j,
        &client,
        &other_project,
        "shared",
        "note",
        "Dup stem",
        "2026-01-01",
    )
    .await;
    let other_dup_id = text(&other_dup, "/id");
    j.alias(&other_dup_id, "$OTHER_DUP");
    let other_dup_rel_path = text(&other_dup, "/relPath");
    let mapped_other = other_dup_rel_path
        .split('/')
        .nth(1)
        .expect("relPath starts with repos/<mapped>/")
        .to_string();

    create_doc(
        &mut j,
        &client,
        &other_project,
        "shared",
        "note",
        "Twin",
        "2026-01-01",
    )
    .await;
    create_doc(
        &mut j,
        &client,
        &other_project,
        "shared",
        "research",
        "Twin",
        "2026-01-01",
    )
    .await;

    let related_forms_content = related_forms(&mapped_other);
    let raw_fixtures: Vec<(&'static str, String)> = vec![
        ("plain", PLAIN.to_string()),
        ("crlf", CRLF.to_string()),
        ("no-frontmatter", NO_FRONTMATTER.to_string()),
        ("malformed", MALFORMED.to_string()),
        ("dots-closer", DOTS_CLOSER.to_string()),
        ("unknown-keys", UNKNOWN_KEYS.to_string()),
        ("bom", BOM.to_string()),
        ("empty-block", EMPTY_BLOCK.to_string()),
        ("related-forms", related_forms_content),
        ("mixed-eol", MIXED_EOL.to_string()),
    ];
    let fixture_names: Vec<&str> = raw_fixtures.iter().map(|(n, _)| *n).collect();
    let fixtures: Vec<Fixture> = raw_fixtures
        .into_iter()
        .map(|(name, content)| {
            let path = notes_dir.join(format!("{name}.md"));
            std::fs::write(&path, &content).unwrap_or_else(|e| panic!("write fixture {name}: {e}"));
            let id = path.display().to_string();
            Fixture {
                name,
                content,
                path,
                id,
            }
        })
        .collect();
    for f in &fixtures {
        let alias = format!("${}", f.name.replace('-', "_").to_uppercase());
        j.alias(&f.id, alias);
    }
    let find =
        |name: &str| -> &Fixture { fixtures.iter().find(|f| f.name == name).expect("fixture") };

    let indexed = await_indexed(&client, &fixtures, Duration::from_secs(20)).await;
    assert!(indexed, "fixtures did not get indexed in time");

    j.step("every fixture is indexed");
    let queried = j
        .call(
            &client,
            Request::QueryDocs {
                query: ThoughtQuery::default(),
            },
        )
        .await
        .expect("query_docs");
    let present: Vec<String> = queried
        .pointer("/items")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(|i| text(i, "/id")).collect())
        .unwrap_or_default();
    let evidence = evidence_map(
        &fixture_names,
        |name| json!({ "indexed": present.contains(&find(name).id) }),
    );
    j.guard(
        "every fixture id is returned by QueryDocs",
        fixtures.iter().all(|f| present.contains(&f.id)),
        evidence,
    );

    j.step("loading splits each fixture");
    let mut docs: Vec<(&str, Value)> = Vec::new();
    for f in &fixtures {
        let doc = j
            .call(&client, Request::GetDoc { id: f.id.clone() })
            .await
            .unwrap_or_else(|e| panic!("get_doc {}: {e:?}", f.name));
        docs.push((f.name, doc));
    }
    let doc_for = |name: &str| -> &Value { &docs.iter().find(|(n, _)| *n == name).expect("doc").1 };

    let split_ok = fixtures.iter().all(|f| {
        let expected = split(&f.content);
        let expected_body = expected.body(&f.content);
        let doc = doc_for(f.name);
        let body_ok = text(doc, "/body") == expected_body;
        let has_fm_error = doc.pointer("/fm_error").is_some_and(|v| !v.is_null());
        body_ok && has_fm_error == (f.name == "malformed")
    });
    let split_evidence = evidence_map(&fixture_names, |name| {
        let doc = doc_for(name);
        json!({
            "frontmatter": doc.pointer("/frontmatter").is_some_and(|v| !v.is_null()),
            "fmError": doc.pointer("/fm_error").is_some_and(|v| !v.is_null()),
            "keys": strs_at(doc, "/fm_keys"),
        })
    });
    j.guard(
        "each fixture's body and fm_error match a fresh split",
        split_ok,
        split_evidence,
    );

    j.step("a save with no edits leaves every file byte-identical");
    let mut unchanged_ok = true;
    let mut unchanged_evidence = serde_json::Map::new();
    for f in &fixtures {
        let doc = doc_for(f.name);
        let before = std::fs::read(&f.path).unwrap();
        let before_mtime = file_mtime_ms(&f.path);
        let saved = j
            .call(
                &client,
                Request::SaveDocParts {
                    id: f.id.clone(),
                    body: text(doc, "/body"),
                    frontmatter: no_op_patch(),
                    base_mtime_ms: f64_at(doc, "/mtime_ms"),
                },
            )
            .await;
        let after = std::fs::read(&f.path).unwrap();
        let after_mtime = file_mtime_ms(&f.path);
        let ok = saved.is_ok() && after == before && (after_mtime - before_mtime).abs() < 0.5;
        unchanged_ok &= ok;
        unchanged_evidence.insert(f.name.to_string(), json!({ "unchanged": ok }));
    }
    j.guard(
        "a no-op save changes no file's bytes or mtime",
        unchanged_ok,
        Value::Object(unchanged_evidence),
    );

    j.step("an edit and its revert are byte-identical");
    let mut revert_ok = true;
    let mut revert_evidence = serde_json::Map::new();
    for f in &fixtures {
        let doc = doc_for(f.name);
        let lf_body = text(doc, "/body").replace("\r\n", "\n");
        let base = f64_at(doc, "/mtime_ms");
        let edited = j
            .call(
                &client,
                Request::SaveDocParts {
                    id: f.id.clone(),
                    body: format!("{lf_body}\nE2E_EDIT\n"),
                    frontmatter: no_op_patch(),
                    base_mtime_ms: base,
                },
            )
            .await
            .unwrap_or_else(|e| panic!("edit {}: {e:?}", f.name));
        let mid_mtime = f64_at(&edited, "/mtimeMs");
        j.call(
            &client,
            Request::SaveDocParts {
                id: f.id.clone(),
                body: lf_body,
                frontmatter: no_op_patch(),
                base_mtime_ms: mid_mtime,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("revert {}: {e:?}", f.name));
        let after = std::fs::read(&f.path).unwrap();
        let ok = after == f.content.as_bytes();
        revert_ok &= ok;
        revert_evidence.insert(f.name.to_string(), json!({ "byte_identical": ok }));
    }
    j.guard(
        "editing and reverting a body leaves the file byte-identical",
        revert_ok,
        Value::Object(revert_evidence),
    );

    // windows: Windows refuses to replace a readonly file, so a save has no permission it could lose
    #[cfg(unix)]
    {
        let f = &fixtures[0];
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let original_mode = mode(&f.path);
        std::fs::set_permissions(&f.path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fresh = j
            .call(&client, Request::GetDoc { id: f.id.clone() })
            .await
            .expect("get_doc");
        let body = text(&fresh, "/body").replace("\r\n", "\n");
        j.call(
            &client,
            Request::SaveDocParts {
                id: f.id.clone(),
                body: format!("{body}\nE2E_MODE\n"),
                frontmatter: no_op_patch(),
                base_mtime_ms: f64_at(&fresh, "/mtime_ms"),
            },
        )
        .await
        .expect("save_doc_parts");
        let kept = mode(&f.path);
        std::fs::write(&f.path, &f.content).unwrap();
        std::fs::set_permissions(&f.path, std::fs::Permissions::from_mode(original_mode)).unwrap();
        assert_eq!(kept, 0o755, "saving a doc leaves its file mode alone");
    }

    j.step("property edits write YAML and keep unknown keys");
    let unknown = find("unknown-keys");
    let before_doc = j
        .call(
            &client,
            Request::GetDoc {
                id: unknown.id.clone(),
            },
        )
        .await
        .expect("get_doc unknown-keys before edit");
    let before_keys = strs_at(&before_doc, "/fm_keys");
    let before_extra = before_doc
        .pointer("/meta/fm/extra")
        .cloned()
        .unwrap_or(Value::Null);
    let before_body = text(&before_doc, "/body");
    let saved_meta = j
        .call(
            &client,
            Request::SaveDocParts {
                id: unknown.id.clone(),
                body: before_body.clone(),
                frontmatter: FrontmatterEdit::Patch(FmPatch {
                    set: vec![
                        ("status".into(), FmValue::Str("active".into())),
                        ("tags".into(), FmValue::List(vec!["x".into(), "y".into()])),
                    ],
                    remove: vec!["ticket".into()],
                }),
                base_mtime_ms: f64_at(&before_doc, "/mtime_ms"),
            },
        )
        .await
        .expect("save_doc_parts unknown-keys");
    let after_doc = j
        .call(
            &client,
            Request::GetDoc {
                id: unknown.id.clone(),
            },
        )
        .await
        .expect("get_doc unknown-keys after edit");
    let after_keys = strs_at(&after_doc, "/fm_keys");
    let after_extra = after_doc
        .pointer("/meta/fm/extra")
        .cloned()
        .unwrap_or(Value::Null);
    let after_body = text(&after_doc, "/body");
    let after_fm_text = opt_str_at(&after_doc, "/frontmatter").unwrap_or_default();
    let status_ok = text(&saved_meta, "/fm/status") == "active";
    let tags_ok = strs_at(&saved_meta, "/fm/tags") == vec!["x".to_string(), "y".to_string()];
    let extra_ok = before_extra == after_extra;
    let old_minus_ticket: Vec<&String> = before_keys
        .iter()
        .filter(|k| k.as_str() != "ticket")
        .collect();
    let keys_no_ticket = !after_keys.iter().any(|k| k == "ticket");
    let keys_has_new =
        after_keys.iter().any(|k| k == "status") && after_keys.iter().any(|k| k == "tags");
    let status_same_place = before_keys.iter().position(|k| k == "status")
        == after_keys.iter().position(|k| k == "status");
    let order_preserved = {
        let mut idx = 0usize;
        old_minus_ticket.iter().all(|k| {
            if let Some(pos) = after_keys[idx..].iter().position(|a| a == *k) {
                idx += pos + 1;
                true
            } else {
                false
            }
        })
    };
    let body_unchanged = before_body == after_body;
    let comments_survive = after_fm_text.contains("# owner: platform team")
        && after_fm_text.contains("# trailing comment");
    let unknown_keys_ok = status_ok
        && tags_ok
        && extra_ok
        && keys_no_ticket
        && keys_has_new
        && status_same_place
        && order_preserved
        && body_unchanged
        && comments_survive;
    j.guard(
        "unknown-keys.md: status/tags set, ticket removed, unknown keys and comments survive",
        unknown_keys_ok,
        json!({
            "status": status_ok,
            "tags": tags_ok,
            "extraUnchanged": extra_ok,
            "ticketRemoved": keys_no_ticket,
            "newKeysPresent": keys_has_new,
            "statusInPlace": status_same_place,
            "orderPreserved": order_preserved,
            "bodyUnchanged": body_unchanged,
            "commentsSurvive": comments_survive,
            "beforeKeys": before_keys,
            "afterKeys": after_keys,
        }),
    );

    let no_fm = find("no-frontmatter");
    let no_fm_doc = j
        .call(
            &client,
            Request::GetDoc {
                id: no_fm.id.clone(),
            },
        )
        .await
        .expect("get_doc no-frontmatter");
    j.call(
        &client,
        Request::SaveDocParts {
            id: no_fm.id.clone(),
            body: text(&no_fm_doc, "/body"),
            frontmatter: FrontmatterEdit::Patch(FmPatch {
                set: vec![("title".into(), FmValue::Str("Synthesized".into()))],
                remove: vec![],
            }),
            base_mtime_ms: f64_at(&no_fm_doc, "/mtime_ms"),
        },
    )
    .await
    .expect("save_doc_parts no-frontmatter");
    let synthesized = std::fs::read_to_string(&no_fm.path).unwrap();
    j.guard(
        "no-frontmatter.md: setting a property synthesizes a block",
        synthesized.starts_with("---\ntitle:"),
        json!({ "starts_with_block": synthesized.starts_with("---\ntitle:") }),
    );

    j.step("a malformed block is only replaced explicitly");
    let malformed = find("malformed");
    let malformed_doc = j
        .call(
            &client,
            Request::GetDoc {
                id: malformed.id.clone(),
            },
        )
        .await
        .expect("get_doc malformed");
    let before_malformed = std::fs::read(&malformed.path).unwrap();

    let refused_patch = j
        .call(
            &client,
            Request::SaveDocParts {
                id: malformed.id.clone(),
                body: text(&malformed_doc, "/body"),
                frontmatter: FrontmatterEdit::Patch(FmPatch {
                    set: vec![("status".into(), FmValue::Str("active".into()))],
                    remove: vec![],
                }),
                base_mtime_ms: f64_at(&malformed_doc, "/mtime_ms"),
            },
        )
        .await;
    let refused_evidence = match &refused_patch {
        Err(e) => json!({ "code": e.code }),
        Ok(_) => json!({ "accepted": true }),
    };
    let after_refused = std::fs::read(&malformed.path).unwrap();
    j.guard(
        "a Patch on malformed.md is refused with frontmatter_patch, file unchanged",
        matches!(&refused_patch, Err(e) if e.code == "frontmatter_patch")
            && after_refused == before_malformed,
        refused_evidence,
    );

    let body_only = j
        .call(
            &client,
            Request::SaveDocParts {
                id: malformed.id.clone(),
                body: format!("{}\n", text(&malformed_doc, "/body").trim_end()),
                frontmatter: no_op_patch(),
                base_mtime_ms: f64_at(&malformed_doc, "/mtime_ms"),
            },
        )
        .await;
    let split_malformed = split(MALFORMED);
    let before_fm_bytes = &before_malformed[..split_malformed.body_offset];
    let after_body_only = std::fs::read(&malformed.path).unwrap();
    let after_fm_bytes = &after_body_only[..split_malformed.body_offset.min(after_body_only.len())];
    j.guard(
        "a body-only save on malformed.md is accepted and its frontmatter bytes are untouched",
        body_only.is_ok() && after_fm_bytes == before_fm_bytes,
        json!({ "accepted": body_only.is_ok(), "frontmatter_unchanged": after_fm_bytes == before_fm_bytes }),
    );

    let malformed_doc2 = j
        .call(
            &client,
            Request::GetDoc {
                id: malformed.id.clone(),
            },
        )
        .await
        .expect("get_doc malformed (2)");
    let bad_raw = j
        .call(
            &client,
            Request::SaveDocParts {
                id: malformed.id.clone(),
                body: text(&malformed_doc2, "/body"),
                frontmatter: FrontmatterEdit::Raw("tags: [still".into()),
                base_mtime_ms: f64_at(&malformed_doc2, "/mtime_ms"),
            },
        )
        .await;
    let bad_raw_evidence = match &bad_raw {
        Err(e) => json!({ "code": e.code }),
        Ok(_) => json!({ "accepted": true }),
    };
    j.guard(
        "an invalid Raw is refused",
        bad_raw.is_err(),
        bad_raw_evidence,
    );

    j.call(
        &client,
        Request::SaveDocParts {
            id: malformed.id.clone(),
            body: text(&malformed_doc2, "/body"),
            frontmatter: FrontmatterEdit::Raw("title: Fixed\ntags: [alpha, beta]\n".into()),
            base_mtime_ms: f64_at(&malformed_doc2, "/mtime_ms"),
        },
    )
    .await
    .expect("save_doc_parts valid Raw on malformed.md");
    let fixed_doc = j
        .call(
            &client,
            Request::GetDoc {
                id: malformed.id.clone(),
            },
        )
        .await
        .expect("get_doc malformed after Raw fix");
    let fm_error_gone = fixed_doc.pointer("/fm_error").is_none_or(Value::is_null);
    let body_still_same = text(&fixed_doc, "/body") == text(&malformed_doc2, "/body");
    j.guard(
        "a valid Raw clears fm_error and leaves the body untouched",
        fm_error_gone && body_still_same,
        json!({ "fm_error_gone": fm_error_gone, "body_unchanged": body_still_same }),
    );

    let uk_doc = j
        .call(
            &client,
            Request::GetDoc {
                id: unknown.id.clone(),
            },
        )
        .await
        .expect("get_doc unknown-keys before raw edit");
    let uk_before_fm = opt_str_at(&uk_doc, "/frontmatter").unwrap_or_default();
    let raw_edit = uk_before_fm
        .replace("branch: feature/x", "branch: feature/y")
        .replace("# trailing comment", "# trailing comment, edited");
    j.call(
        &client,
        Request::SaveDocParts {
            id: unknown.id.clone(),
            body: text(&uk_doc, "/body"),
            frontmatter: FrontmatterEdit::Raw(raw_edit),
            base_mtime_ms: f64_at(&uk_doc, "/mtime_ms"),
        },
    )
    .await
    .expect("save_doc_parts Raw on unknown-keys.md");
    let uk_doc_after = j
        .call(
            &client,
            Request::GetDoc {
                id: unknown.id.clone(),
            },
        )
        .await
        .expect("get_doc unknown-keys after raw edit");
    let uk_after_fm = opt_str_at(&uk_doc_after, "/frontmatter").unwrap_or_default();
    let only_targeted_lines_changed = uk_after_fm.contains("branch: feature/y")
        && uk_after_fm.contains("# trailing comment, edited")
        && !uk_after_fm.contains("branch: feature/x");
    j.guard(
        "a Raw save on a well-formed doc changes only the targeted lines",
        only_targeted_lines_changed,
        json!({ "only_targeted_lines_changed": only_targeted_lines_changed }),
    );

    j.step("related values resolve by stem, path, URL and title");
    let related = find("related-forms");
    let related_doc = j
        .call(
            &client,
            Request::GetDoc {
                id: related.id.clone(),
            },
        )
        .await
        .expect("get_doc related-forms");
    let related_values = strs_at(&related_doc, "/meta/fm/related");
    let resolved = j
        .call(
            &client,
            Request::ResolveRelatedDocs {
                id: related.id.clone(),
                values: related_values,
            },
        )
        .await
        .expect("resolve_related_docs");

    let link_for = |raw: &str| -> Option<Value> {
        resolved.as_array().and_then(|links| {
            links
                .iter()
                .find(|l| l.pointer("/raw").and_then(Value::as_str) == Some(raw))
                .cloned()
        })
    };
    let expect_doc = |raw: &str, expected_id: &str| -> (bool, Value) {
        let link = link_for(raw);
        let ok = link.as_ref().is_some_and(|l| {
            l.pointer("/target/kind").and_then(Value::as_str) == Some("doc")
                && l.pointer("/target/id").and_then(Value::as_str) == Some(expected_id)
        });
        (ok, link.unwrap_or(Value::Null))
    };
    let expect_kind = |raw: &str, kind: &str| -> (bool, Value) {
        let link = link_for(raw);
        let ok = link
            .as_ref()
            .is_some_and(|l| l.pointer("/target/kind").and_then(Value::as_str) == Some(kind));
        (ok, link.unwrap_or(Value::Null))
    };
    let expect_ambiguous = |raw: &str, ambiguous: bool| -> (bool, Value) {
        let link = link_for(raw);
        let ok = link.as_ref().is_some_and(|l| {
            l.pointer("/target/kind").and_then(Value::as_str) == Some("unresolved")
                && l.pointer("/target/ambiguous").and_then(Value::as_bool) == Some(ambiguous)
        });
        (ok, link.unwrap_or(Value::Null))
    };

    let plain_id = find("plain").id.clone();
    let checks: Vec<(&str, (bool, Value))> = vec![
        (
            "Anchor -> $ANCHOR by title",
            expect_doc("Anchor", &anchor_id),
        ),
        ("plain -> $PLAIN", expect_doc("plain", &plain_id)),
        (
            "thoughts/shared/notes/plain.md -> $PLAIN",
            expect_doc("thoughts/shared/notes/plain.md", &plain_id),
        ),
        (
            "https url -> External",
            expect_kind("https://example.com/spec", "external"),
        ),
        (
            "missing-stem -> Unresolved, not ambiguous",
            expect_ambiguous("missing-stem", false),
        ),
        (
            "2026-01-01-twin -> Unresolved, ambiguous",
            expect_ambiguous("2026-01-01-twin", true),
        ),
        (
            "2026-01-01-dup-stem -> demo's copy",
            expect_doc("2026-01-01-dup-stem", &demo_dup_id),
        ),
        ("[[plain]] -> $PLAIN", expect_doc("[[plain]]", &plain_id)),
        (
            "other's relPath -> $OTHER_DUP",
            expect_doc(
                &format!("repos/{mapped_other}/shared/notes/2026-01-01-dup-stem.md"),
                &other_dup_id,
            ),
        ),
    ];
    let all_ok = checks.iter().all(|(_, (ok, _))| *ok);
    let evidence: serde_json::Map<String, Value> = checks
        .into_iter()
        .map(|(name, (ok, link))| (name.to_string(), json!({ "ok": ok, "link": link })))
        .collect();
    j.guard(
        "each related value resolves as expected, matched by raw",
        all_ok,
        Value::Object(evidence),
    );

    let abs_resolved = j
        .call(
            &client,
            Request::ResolveRelatedDocs {
                id: related.id.clone(),
                values: vec![plain_id.clone()],
            },
        )
        .await
        .expect("resolve_related_docs (absolute path)");
    let abs_ok = abs_resolved
        .as_array()
        .and_then(|a| a.first())
        .is_some_and(|l| {
            l.pointer("/target/kind").and_then(Value::as_str) == Some("doc")
                && l.pointer("/target/id").and_then(Value::as_str) == Some(plain_id.as_str())
        });
    j.guard(
        "an absolute path value resolves to $PLAIN",
        abs_ok,
        json!({ "ok": abs_ok }),
    );

    let mixed = j
        .call(
            &client,
            Request::ResolveRelatedDocs {
                id: related.id.clone(),
                values: vec!["plain".into(), "".into(), "missing-stem".into()],
            },
        )
        .await
        .expect("resolve_related_docs (mixed with empty)");
    let mixed_ok = mixed.as_array().is_some_and(|a| {
        a.len() == 3
            && a[1].pointer("/target/kind").and_then(Value::as_str) == Some("unresolved")
            && a[1].pointer("/target/ambiguous").and_then(Value::as_bool) == Some(false)
    });
    j.guard(
        "an empty value in the list resolves as Unresolved, not ambiguous",
        mixed_ok,
        json!({ "ok": mixed_ok, "count": mixed.as_array().map(|a| a.len()) }),
    );

    j.step("a read-only doc leaves no temp file behind and saves again once writable");
    let ro = find("dots-closer");
    let leftover = |dir: &Path| -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp"))
            .collect()
    };
    let set_readonly = |path: &Path, on: bool| {
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_readonly(on);
        std::fs::set_permissions(path, perms).unwrap();
    };
    let save_ro = |body: String| {
        let client = &client;
        async move {
            let fresh = client
                .get_doc(ro.id.clone())
                .await
                .expect("get_doc read-only fixture");
            client
                .save_doc_parts(ro.id.clone(), body, no_op_patch(), fresh.mtime_ms)
                .await
        }
    };
    set_readonly(&ro.path, true);
    let refused = save_ro("Body while read-only.\n".into()).await;
    let reason_ok = match &refused {
        Ok(_) => true,
        Err(e) => format!("{e:?}").contains("read-only"),
    };
    j.guard(
        "a save of a read-only doc is applied or refused with the reason, and leaves no temp file",
        reason_ok && leftover(&notes_dir).is_empty(),
        json!({ "reasonGiven": reason_ok, "leftover": leftover(&notes_dir) }),
    );
    set_readonly(&ro.path, false);
    let legacy = ro.path.with_extension("md.tmp");
    if !legacy.exists() {
        std::fs::write(&legacy, "stale").unwrap();
        set_readonly(&legacy, true);
    }
    let later = save_ro("Body once writable.\n".into()).await;
    let landed = std::fs::read_to_string(&ro.path).is_ok_and(|c| c.contains("Body once writable."));
    j.guard(
        "a later save works with an old read-only temp file beside the doc",
        later.is_ok() && landed,
        json!({ "saved": later.is_ok(), "landed": landed }),
    );
    set_readonly(&legacy, false);
    std::fs::remove_file(&legacy).unwrap();
    std::fs::write(&ro.path, &ro.content).unwrap();

    j.step("a stale save is refused");
    let plain_doc = j
        .call(
            &client,
            Request::GetDoc {
                id: plain_id.clone(),
            },
        )
        .await
        .expect("get_doc plain");
    let stale_base = f64_at(&plain_doc, "/mtime_ms");
    tokio::time::sleep(Duration::from_millis(5)).await;
    j.call(
        &client,
        Request::SaveDocParts {
            id: plain_id.clone(),
            body: format!("{}\nnudge\n", text(&plain_doc, "/body")),
            frontmatter: no_op_patch(),
            base_mtime_ms: stale_base,
        },
    )
    .await
    .expect("save_doc_parts to advance plain.md's mtime");
    let stale = j
        .call(
            &client,
            Request::SaveDocParts {
                id: plain_id,
                body: "CLOBBER\n".into(),
                frontmatter: no_op_patch(),
                base_mtime_ms: stale_base,
            },
        )
        .await;
    let stale_evidence = match &stale {
        Err(e) => json!({ "code": e.code }),
        Ok(_) => json!({ "accepted": true }),
    };
    j.guard(
        "a save from a stale mtime is refused with doc_conflict",
        matches!(&stale, Err(e) if e.code == "doc_conflict"),
        stale_evidence,
    );

    j.step("a doc with the longest name saves");
    let race_dir = notes_dir.join("race");
    let docs_in = |dir: &Path| -> Vec<PathBuf> {
        (0..5).map(|n| dir.join(format!("moved-{n}.md"))).collect()
    };
    let write_docs_in = |dir: &Path| {
        std::fs::create_dir_all(dir).unwrap();
        for path in docs_in(dir) {
            std::fs::write(&path, note("Moved", "body\n")).unwrap();
        }
    };
    let folder = race_dir.join("folder");
    write_docs_in(&folder);
    let longest = race_dir.join(format!("{}.md", "l".repeat(252)));
    std::fs::write(&longest, note("Longest", "before\n")).unwrap();
    let is_indexed = |paths: Vec<PathBuf>| {
        let client = &client;
        async move {
            eventually(Duration::from_secs(5), || async {
                let sizes = indexed_sizes(client).await;
                paths.iter().all(|path| is_current(&sizes, path))
            })
            .await
        }
    };
    assert!(
        is_indexed(docs_in(&folder)).await && is_indexed(vec![longest.clone()]).await,
        "the folder and the long-named doc did not get indexed"
    );
    let id = longest.display().to_string();
    let fresh = client.get_doc(id.clone()).await.expect("get_doc longest");
    let saved = client
        .save_doc_parts(id, "saved\n".into(), no_op_patch(), fresh.mtime_ms)
        .await
        .is_ok();
    let landed = std::fs::read_to_string(&longest).is_ok_and(|c| c.contains("saved"));
    j.guard(
        "a doc with a 255-character name saves and leaves no temp file",
        saved && landed && leftover(&race_dir).is_empty(),
        json!({ "saved": saved, "landed": landed, "leftover": leftover(&race_dir) }),
    );
    std::fs::remove_file(&longest).unwrap();

    j.step("a rescan keeps what changed while it walked");
    // WHY: Windows walks half as fast, and a walk need only outlast the watcher's 300 ms debounce.
    const BULK_DIRS: usize = if cfg!(windows) { 30 } else { 60 };
    const LINKS_PER_DIR: usize = 100;
    const OPS: usize = 120;
    const TAIL: usize = 20;
    let bulk_root = profile_root(&sandbox, "bulk");
    let bulk_body = "a line for the parser to read\n".repeat(1900);
    for d in 0..BULK_DIRS {
        let dir = bulk_root.join(format!("d{d}"));
        std::fs::create_dir_all(&dir).unwrap();
        let master = dir.join("master.md");
        std::fs::write(&master, note("Bulk", &bulk_body)).unwrap();
        for n in 0..LINKS_PER_DIR {
            std::fs::hard_link(&master, dir.join(format!("b{n}.md"))).unwrap();
        }
    }
    let touched = bulk_root.join("repos/touched.md");
    std::fs::write(&touched, note("Touched", "body\n")).unwrap();
    let extra_root = profile_root(&sandbox, "extra");
    std::fs::write(extra_root.join("extra.md"), note("Extra", "body\n")).unwrap();

    let seed = |kind: &str| -> Vec<PathBuf> {
        (0..OPS)
            .map(|n| {
                let path = race_dir.join(format!("{kind}-{n}.md"));
                std::fs::write(&path, note(kind, "before\n")).unwrap();
                path
            })
            .collect()
    };
    let (edits, outside_edits, deletes) = (seed("edit"), seed("outside-edit"), seed("delete"));
    let seeded = eventually(Duration::from_secs(20), || async {
        let sizes = indexed_sizes(&client).await;
        [&edits, &outside_edits, &deletes]
            .into_iter()
            .flatten()
            .all(|path| is_current(&sizes, path))
    })
    .await;
    assert!(seeded, "the race fixtures did not get indexed");

    // WHY: the config poll rescans once for onboarding's change; the race must not start in that short walk.
    let settled = eventually(Duration::from_secs(10), || async {
        let log = sandbox.server_log();
        log.split_once("changed; reloading it")
            .is_some_and(|(_, after)| after.contains("thoughts index: "))
    })
    .await;
    assert!(settled, "the rescan onboarding left behind did not finish");
    client
        .create_thoughts_profile("bulk".into(), Some(bulk_root.display().to_string()))
        .await
        .expect("create_thoughts_profile bulk");
    let mut rescan = Rescan::of(&sandbox, 2);
    let mut created: Vec<PathBuf> = Vec::new();
    let aside = race_dir.join("aside");
    let (mut left_mid_walk, mut back_mid_walk) = (false, false);
    while let Some(n) = rescan.next_op(OPS, TAIL).await {
        if n == 0 {
            rename_dir(&folder, &aside).await;
            left_mid_walk = rescan.is_walking();
        } else if aside.exists() {
            let sizes = indexed_sizes(&client).await;
            if !docs_in(&folder).iter().any(|path| sizes.contains_key(path)) {
                rename_dir(&aside, &folder).await;
                back_mid_walk = rescan.is_walking();
            }
        }
        let doc = client
            .create_doc(CreateDocumentRequest {
                project_repo_path: Some(project.clone()),
                scope: "shared".into(),
                doc_type: "note".into(),
                title: format!("Race created {n}"),
                date: "2026-01-01".into(),
                ticket: None,
                tags: vec![],
            })
            .await
            .expect("create_doc during the rescan");
        created.push(doc.id.into());
        let id = edits[n].display().to_string();
        let fresh = client.get_doc(id.clone()).await.expect("get_doc");
        client
            .save_doc_parts(id, format!("saved {n}\n"), no_op_patch(), fresh.mtime_ms)
            .await
            .expect("save_doc_parts during the rescan");
        let outside = race_dir.join(format!("outside-created-{n}.md"));
        std::fs::write(&outside, note("Outside", "body\n")).unwrap();
        created.push(outside);
        std::fs::write(&outside_edits[n], note("outside-edit", "edited outside\n")).unwrap();
        rescan.op_done();
    }
    let ops = rescan.ops;
    let created_ok = eventually(Duration::from_secs(5), || async {
        let sizes = indexed_sizes(&client).await;
        created.iter().all(|path| is_current(&sizes, path))
    })
    .await;
    let edited_ok = eventually(Duration::from_secs(5), || async {
        let sizes = indexed_sizes(&client).await;
        edits[..ops]
            .iter()
            .chain(&outside_edits[..ops])
            .all(|path| is_current(&sizes, path))
    })
    .await;
    if aside.exists() {
        rename_dir(&aside, &folder).await;
    }
    let folder_ok = is_indexed(docs_in(&folder)).await;
    j.guard(
        "a folder moved away and back during the walk keeps its docs",
        left_mid_walk && back_mid_walk && folder_ok,
        json!({ "leftMidWalk": left_mid_walk, "backMidWalk": back_mid_walk, "indexed": folder_ok }),
    );
    j.guard(
        "creations and edits overlapped the walk",
        rescan.overlapped >= 5,
        json!({ "overlapped": rescan.overlapped >= 5 }),
    );
    j.guard(
        "a doc created during the rescan is indexed",
        created_ok,
        json!({ "indexed": created_ok }),
    );
    j.guard(
        "a doc edited during the rescan keeps its newer record",
        edited_ok,
        json!({ "current": edited_ok }),
    );

    // WHY: a creation or a save makes the watcher sweep missing docs, which would hide a lost deletion.
    client
        .create_thoughts_profile("extra".into(), Some(extra_root.display().to_string()))
        .await
        .expect("create_thoughts_profile extra");
    let mut rescan = Rescan::of(&sandbox, 3);
    while let Some(n) = rescan.next_op(OPS, TAIL).await {
        std::fs::remove_file(&deletes[n]).unwrap();
        rescan.op_done();
    }
    let deleted_ok = eventually(Duration::from_secs(5), || async {
        let sizes = indexed_sizes(&client).await;
        !deletes[..rescan.ops]
            .iter()
            .any(|path| sizes.contains_key(path))
    })
    .await;
    j.guard(
        "deletions overlapped the walk",
        rescan.overlapped >= 5,
        json!({ "overlapped": rescan.overlapped >= 5 }),
    );
    j.guard(
        "a doc deleted during the rescan stays gone",
        deleted_ok,
        json!({ "gone": deleted_ok }),
    );

    j.step("an unreadable config leaves the index and its watcher alone");
    let config = sandbox.cli_config();
    let mut without_extra = sandbox.read_json(&config);
    let profiles = without_extra
        .pointer_mut("/thoughts/profiles")
        .and_then(Value::as_object_mut)
        .expect("the config has profiles");
    profiles
        .remove("extra")
        .expect("the extra profile is in the config");
    let bulk = profiles
        .remove("bulk")
        .expect("the bulk profile is in the config");
    profiles.insert("renamed".into(), bulk);
    let without_extra = serde_json::to_string_pretty(&without_extra).unwrap();
    let half_written = format!(
        "{:<width$}",
        &without_extra[..without_extra.len() / 2],
        width = without_extra.len()
    );
    let before = indexed_sizes(&client).await;
    let logged = sandbox.server_log().len();
    std::fs::write(&config, &half_written).unwrap();
    let polled = eventually(Duration::from_secs(10), || async {
        let log = sandbox.server_log();
        log[logged..].contains("thoughts index left as it was")
            || log[logged..].contains("thoughts index: ")
    })
    .await;
    assert!(
        polled,
        "the config poll did not see the half-written config"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    let after = indexed_sizes(&client).await;
    j.guard(
        "every doc is still indexed",
        after == before,
        json!({ "kept": after == before }),
    );
    let while_unreadable = race_dir.join("while-unreadable.md");
    std::fs::write(&while_unreadable, note("While unreadable", "body\n")).unwrap();
    let still_watched = eventually(Duration::from_secs(5), || async {
        is_current(&indexed_sizes(&client).await, &while_unreadable)
    })
    .await;
    j.guard(
        "a doc created meanwhile is indexed",
        still_watched,
        json!({ "indexed": still_watched }),
    );

    j.step("a readable config is picked up, and a root it dropped stays gone");
    let half_written_at = std::fs::metadata(&config).unwrap().modified().unwrap();
    let staged = config.with_extension("json.e2e");
    std::fs::write(&staged, &without_extra).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&staged)
        .unwrap()
        .set_modified(half_written_at)
        .unwrap();
    let logged = sandbox.server_log().len();
    std::fs::rename(&staged, &config).unwrap();
    let writes = std::sync::atomic::AtomicUsize::new(0);
    let retried = eventually(Duration::from_secs(10), || async {
        let n = writes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::fs::write(
            extra_root.join(format!("late-{n}.md")),
            note("Late", "body\n"),
        )
        .unwrap();
        set_readonly(&touched, n.is_multiple_of(2));
        sandbox.server_log()[logged..].contains("across 2 roots")
    })
    .await;
    j.guard(
        "the config is retried though its size and time did not change",
        retried,
        json!({ "retried": retried }),
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    let shown = client
        .query_docs(ThoughtQuery::default())
        .await
        .expect("query_docs")
        .items
        .into_iter()
        .find(|item| Path::new(&item.id) == touched)
        .and_then(|item| item.profile);
    set_readonly(&touched, false);
    j.guard(
        "a doc touched but not edited during the rescan shows its profile's new name",
        shown.as_deref() == Some("renamed"),
        json!({ "profile": shown }),
    );
    let sizes = indexed_sizes(&client).await;
    let extra_gone = !sizes.keys().any(|path| path.starts_with(&extra_root));
    let others_kept = before
        .keys()
        .filter(|path| !path.starts_with(&extra_root))
        .all(|path| sizes.contains_key(path));
    j.guard(
        "the dropped root's docs are gone and every other doc is kept",
        extra_gone && others_kept,
        json!({ "gone": extra_gone, "othersKept": others_kept }),
    );

    j.step("a folder renamed into place is indexed with no rescan running");
    let outside = sandbox.root.join("outside");
    let (moved_in, respelled) = (race_dir.join("moved-in"), race_dir.join("Moved-In"));
    write_docs_in(&outside);
    rename_dir(&outside, &moved_in).await;
    let in_place = is_indexed(docs_in(&moved_in)).await;
    j.guard(
        "a folder moved into the root brings its docs",
        in_place,
        json!({ "indexed": in_place }),
    );
    rename_dir(&moved_in, &respelled).await;
    let under_new_name = is_indexed(docs_in(&respelled)).await;
    let old_name_gone = eventually(Duration::from_secs(5), || async {
        let sizes = indexed_sizes(&client).await;
        !sizes.keys().any(|path| path.starts_with(&moved_in))
    })
    .await;
    j.guard(
        "a folder renamed to another case has its docs under the new name only",
        under_new_name && old_name_gone,
        json!({ "newName": under_new_name, "oldNameGone": old_name_gone }),
    );

    j.step("a case-only rename however it lands lists each doc once, as on disk");
    let case_dir = race_dir.join("case");
    let shared_dir = notes_dir
        .parent()
        .expect("notes has a parent")
        .to_path_buf();
    let targets = sandbox.root.join("link-targets");
    let plan = |title: &str| CreateDocumentRequest {
        project_repo_path: Some(project.clone()),
        scope: "shared".into(),
        doc_type: "plan".into(),
        title: title.into(),
        date: "2026-01-01".into(),
        ticket: None,
        tags: vec![],
    };
    write_docs_in(&case_dir.join("Pulled"));
    std::fs::write(case_dir.join("Written.md"), note("Written", "before\n")).unwrap();
    std::fs::write(case_dir.join("Removed.md"), note("Removed", "body\n")).unwrap();
    write_docs_in(&targets.join("folder"));
    std::fs::write(targets.join("doc.md"), note("Linked", "body\n")).unwrap();
    let linked = link(&targets.join("folder"), &case_dir.join("LinkedDir"))
        && link(&targets.join("doc.md"), &case_dir.join("Linked.md"));
    assert!(linked || cfg!(windows), "could not make the symlinks");
    client
        .create_doc(plan("Planned"))
        .await
        .expect("create_doc planned");
    let listed = eventually(Duration::from_secs(5), || async {
        lists_as_on_disk(&client, &race_dir, "case").await
            && lists_as_on_disk(&client, &shared_dir, "plans").await
    })
    .await;
    assert!(listed, "the case fixtures did not get indexed");

    for path in docs_in(&case_dir.join("Pulled")) {
        std::fs::remove_file(path).unwrap();
    }
    let removed = eventually(Duration::from_secs(5), || async {
        std::fs::remove_dir(case_dir.join("Pulled")).is_ok()
    })
    .await;
    assert!(removed, "could not remove the folder");
    write_docs_in(&case_dir.join("pulled"));
    let staged = case_dir.join(".written.md.tmp");
    std::fs::write(&staged, note("Written", "after, and longer\n")).unwrap();
    rename_dir(&staged, &case_dir.join("written.md")).await;
    if linked {
        rename_dir(&case_dir.join("LinkedDir"), &case_dir.join("linkeddir")).await;
        rename_dir(&case_dir.join("Linked.md"), &case_dir.join("linked.md")).await;
    }
    rename_dir(&shared_dir.join("plans"), &shared_dir.join("Plans")).await;
    let created = client
        .create_doc(plan("Created"))
        .await
        .expect("create_doc created");

    let as_on_disk = |name: &'static str| {
        let (client, case_dir) = (&client, &case_dir);
        async move {
            lists_as_on_disk(client, case_dir, name).await && !on_disk_as(case_dir, name).is_empty()
        }
    };
    let settled = eventually(Duration::from_secs(5), || async {
        lists_as_on_disk(&client, &race_dir, "case").await
            && lists_as_on_disk(&client, &shared_dir, "plans").await
    })
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let pulled = as_on_disk("pulled").await;
    let written = as_on_disk("written.md").await;
    let links_ok = !linked || (as_on_disk("linkeddir").await && as_on_disk("linked.md").await);
    let plans_ok = lists_as_on_disk(&client, &shared_dir, "plans").await
        && on_disk_as(&shared_dir, "plans").contains_key(Path::new(&created.id));
    j.guard(
        "a folder deleted and created again in another case, as git applies it, is listed once",
        pulled,
        json!({ "settled": settled, "listedOnce": pulled }),
    );
    j.guard(
        "a doc saved over through another case of its name shows its new content",
        written,
        json!({ "current": written }),
    );
    j.guard(
        "a symlinked doc or folder renamed only by case is listed once",
        links_ok,
        json!({ "listedOnce": links_ok }),
    );
    j.guard(
        "a doc the app creates in a folder whose case changed is listed once, as on disk",
        plans_ok,
        json!({ "listedOnce": plans_ok }),
    );
    // WHY: a create in the same watcher batch would sweep missing docs and hide this one.
    std::fs::remove_file(case_dir.join("removed.md"))
        .or_else(|_| std::fs::remove_file(case_dir.join("Removed.md")))
        .unwrap();
    let deleted = eventually(Duration::from_secs(5), || async {
        lists_as_on_disk(&client, &case_dir, "removed.md").await
    })
    .await;
    j.guard(
        "a doc deleted through another case of its name is gone",
        deleted,
        json!({ "gone": deleted }),
    );

    j.step(
        "a hard link to a symlinked doc, and a folder whose name ends in a space, list their docs",
    );
    let hard_linked_dir = race_dir.join("hard-linked");
    std::fs::create_dir_all(&hard_linked_dir).unwrap();
    let hard_linked = link(&targets.join("doc.md"), &hard_linked_dir.join("sym.md"))
        && std::fs::hard_link(
            hard_linked_dir.join("sym.md"),
            hard_linked_dir.join("twin.md"),
        )
        .is_ok()
        && std::fs::symlink_metadata(hard_linked_dir.join("twin.md"))
            .is_ok_and(|meta| meta.file_type().is_symlink());
    assert!(
        hard_linked || cfg!(windows),
        "could not hard link a symlink"
    );
    let spaced = race_dir.join("spaced ");
    let staged = sandbox.root.join("spaced-outside");
    write_docs_in(&staged);
    rename_dir(&staged, &verbatim(&spaced)).await;
    let spaced_docs = docs_in(&spaced);
    std::fs::write(&spaced_docs[0], note("Moved", "saved in place, longer\n")).unwrap();
    let both_links = !hard_linked
        || eventually(Duration::from_secs(5), || async {
            lists_as_on_disk(&client, &race_dir, "hard-linked").await
        })
        .await;
    let spaced_listed = is_indexed(spaced_docs.clone()).await;
    // WHY: a create sweeps every doc the index holds against the disk.
    std::fs::write(race_dir.join("sweep.png"), "x").unwrap();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let swept = indexed_sizes(&client).await;
    let kept = spaced_docs.iter().all(|path| is_current(&swept, path))
        && (!hard_linked || lists_as_on_disk(&client, &race_dir, "hard-linked").await);
    j.guard(
        "a hard link to a symlinked doc is listed beside the symlink",
        both_links,
        json!({ "listed": both_links }),
    );
    j.guard(
        "a folder renamed into place with a trailing space lists its docs, saved ones as saved",
        spaced_listed,
        json!({ "listed": spaced_listed }),
    );
    j.guard("a sweep keeps both", kept, json!({ "kept": kept }));

    j.step("roots spelled with a trailing dot or a verbatim prefix list their docs");
    let spelled_roots: Vec<(&str, PathBuf, PathBuf)> = [
        ("twins", "{}"),
        ("dotted", "{}."),
        ("dotted-parent", r"{}.\{}"),
        ("slash-verbatim", "//?/{}"),
        ("mixed-verbatim", r"\\?/{}"),
        ("under-dots", "{}"),
        ("dots", "{}"),
        ("verbatim", "{}"),
        ("nt-prefix", r"\??\{}"),
        ("drive-relative", "{}"),
        ("slash-volume", ""),
        ("mixed-volume", ""),
        ("slash-unc-lower", ""),
        ("mixed-unc-lower", ""),
        ("slash-globalroot", ""),
        ("mixed-globalroot", ""),
    ]
    .into_iter()
    .map(|(name, form)| {
        let root = match name {
            "under-dots" => sandbox.root.join("par..").join("under-dots-thoughts"),
            "dots" => sandbox.root.join("dots-thoughts.."),
            "drive-relative" if drive.0.is_some() => sandbox.root.join("drive-cwd"),
            _ => sandbox.root.join(format!("{name}-thoughts")),
        };
        for dir in ["repos", "global/shared"] {
            std::fs::create_dir_all(verbatim(&root.join(dir))).unwrap();
        }
        std::fs::write(
            verbatim(&root.join("doc.md")),
            note(name, "in a spelled root\n"),
        )
        .unwrap();
        let spaced = verbatim(&root.join("spaced "));
        std::fs::create_dir_all(&spaced).unwrap();
        std::fs::write(spaced.join("doc.md"), note(name, "in a spaced folder\n")).unwrap();
        let shown = root.display().to_string();
        let spelled = match (cfg!(windows), name) {
            (false, _) => shown,
            (true, "slash-verbatim") => form.replace("{}", &shown.replace('\\', "/")),
            (true, "dotted-parent") => form
                .replacen("{}", &root.parent().unwrap().display().to_string(), 1)
                .replacen("{}", &root.file_name().unwrap().to_string_lossy(), 1),
            (true, "verbatim") => verbatim(&root).display().to_string(),
            (true, "drive-relative") => format!("{}:", drive.0.expect("a subst drive")),
            (
                true,
                "slash-volume" | "mixed-volume" | "slash-unc-lower" | "mixed-unc-lower"
                | "slash-globalroot" | "mixed-globalroot",
            ) => {
                let (vol, nt_dev, unc, rel) =
                    windows_prefix_parts(&root).expect("Windows volume and device names");
                let rel_fwd = rel.replace('\\', "/");
                let candidate = match name {
                    "slash-volume" => format!("//?/{vol}/{rel_fwd}"),
                    "mixed-volume" => format!(r"\\?/{vol}\{rel}"),
                    "slash-unc-lower" => {
                        format!("//?/unc/{}/{rel_fwd}", unc.replace('\\', "/"))
                    }
                    "mixed-unc-lower" => format!(r"\\?/unc\{unc}\{rel}"),
                    "slash-globalroot" => {
                        format!("//?/GLOBALROOT/{}/{rel_fwd}", nt_dev.replace('\\', "/"))
                    }
                    "mixed-globalroot" => format!(r"\\?/GLOBALROOT\{nt_dev}\{rel}"),
                    _ => unreachable!(),
                };
                match Path::new(&candidate).is_dir() {
                    true => candidate,
                    false => shown,
                }
            }
            (true, _) => form.replace("{}", &shown),
        };
        (name, root, PathBuf::from(spelled))
    })
    .collect();
    let undotted = sandbox.root.join("dots-thoughts");
    std::fs::create_dir_all(&undotted).unwrap();
    std::fs::write(undotted.join("beside.md"), note("Beside", "not a root\n")).unwrap();
    let (_, twins, spelled_twins) = &spelled_roots[0];
    let (_, verbatim_root, spelled_verbatim) = &spelled_roots[7];
    for (root, dotted) in [(twins, cfg!(windows)), (verbatim_root, true)] {
        std::fs::create_dir_all(root.join("dtwin")).unwrap();
        std::fs::write(root.join("dtwin/same.md"), note("Plain", "plain twin\n")).unwrap();
        if dotted {
            let dotted_twin = verbatim(&root.join("dtwin."));
            std::fs::create_dir_all(&dotted_twin).unwrap();
            for name in ["same.md", "only-dotted.md"] {
                std::fs::write(
                    dotted_twin.join(name),
                    note("Dotted", "dotted twin, longer\n"),
                )
                .unwrap();
            }
        }
    }
    let dot_dot_roots = [
        &spelled_roots[0],
        &spelled_roots[3],
        &spelled_roots[4],
        &spelled_roots[10],
        &spelled_roots[11],
        &spelled_roots[12],
        &spelled_roots[13],
        &spelled_roots[14],
        &spelled_roots[15],
    ];
    for (_, root, _) in dot_dot_roots {
        for (rel, body) in [
            ("tw2/same.md", "plain sibling\n"),
            ("tw2../same.md", "two dots, a longer body\n"),
            ("tw2../only-dd.md", "two dots\n"),
        ] {
            let path = verbatim(
                &rel.split('/')
                    .fold(root.clone(), |path, name| path.join(name)),
            );
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, note("DotDot", body)).unwrap();
        }
    }
    let mut with_spelled = sandbox.read_json(&config);
    let profiles = with_spelled
        .pointer_mut("/thoughts/profiles")
        .and_then(Value::as_object_mut)
        .expect("the config has profiles");
    let as_json = |path: &Path| serde_json::to_string(&path.display().to_string()).unwrap();
    let template = serde_json::to_string(&profiles["renamed"]).unwrap();
    for (name, _, spelled) in &spelled_roots {
        let profile = template.replace(&as_json(&bulk_root), &as_json(spelled));
        assert_ne!(profile, template, "the renamed profile names the bulk root");
        profiles.insert(
            format!("spelled-{name}"),
            serde_json::from_str(&profile).unwrap(),
        );
    }
    let logged = sandbox.server_log().len();
    std::fs::write(
        &config,
        serde_json::to_string_pretty(&with_spelled).unwrap(),
    )
    .unwrap();
    let expected_roots = format!("across {} roots", 2 + spelled_roots.len());
    let rescanned = eventually(Duration::from_secs(20), || async {
        sandbox.server_log()[logged..].contains(&expected_roots)
    })
    .await;
    assert!(rescanned, "the spelled roots were not scanned");
    let mut listed_and_saved = serde_json::Map::new();
    for (name, _, spelled) in &spelled_roots {
        let mut saved = true;
        for doc in [
            spelled.join("doc.md"),
            spelled.join("spaced ").join("doc.md"),
        ] {
            let id = doc.display().to_string();
            saved &= match client.get_doc(id.clone()).await {
                Ok(doc) => client
                    .save_doc_parts(id, "saved\n".into(), no_op_patch(), doc.mtime_ms)
                    .await
                    .is_ok(),
                Err(_) => false,
            };
        }
        listed_and_saved.insert(name.to_string(), saved.into());
    }
    let all_saved = listed_and_saved.values().all(|saved| saved == true);
    j.guard(
        "docs in a root spelled with a trailing dot or a verbatim prefix, a folder ending in a space included, are listed and save",
        all_saved,
        Value::Object(listed_and_saved),
    );
    if cfg!(windows) {
        let dotted_twin = verbatim(&twins.join("dtwin."));
        for name in ["same.md", "late.md"] {
            std::fs::write(
                dotted_twin.join(name),
                note("Dotted", "dotted, written late\n"),
            )
            .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    let sizes = indexed_sizes(&client).await;
    let under_dot = sizes
        .keys()
        .any(|path| path.starts_with(spelled_twins.join("dtwin.")));
    let plain_kept = client
        .get_doc(
            spelled_twins
                .join("dtwin")
                .join("same.md")
                .display()
                .to_string(),
        )
        .await
        .is_ok_and(|doc| doc.body.contains("plain twin"));
    j.guard(
        "a folder whose name ends in a dot is left out, written to or not, and its plain twin keeps its own content",
        !under_dot && plain_kept,
        json!({ "leftOut": !under_dot, "plainKept": plain_kept }),
    );
    let mut own_content = serde_json::Map::new();
    let indexed = indexed_sizes(&client).await;
    for (rel, body) in [
        ("dtwin./same.md", "dotted twin"),
        ("dtwin./only-dotted.md", "dotted twin"),
        ("dtwin/same.md", "plain twin"),
    ] {
        let id = rel
            .split('/')
            .fold(spelled_verbatim.clone(), |path, name| path.join(name));
        let read = indexed.contains_key(&id)
            && client
                .get_doc(id.display().to_string())
                .await
                .is_ok_and(|doc| doc.body.contains(body));
        own_content.insert(rel.to_string(), read.into());
    }
    let all_own = own_content.values().all(|read| read == true);
    j.guard(
        "under a root spelled verbatim, a folder whose name ends in a dot lists its docs with their own content",
        all_own,
        Value::Object(own_content),
    );

    let mut dot_dots = serde_json::Map::new();
    for (name, root, spelled) in dot_dot_roots {
        let id = |rel: &str| {
            rel.split('/')
                .fold(spelled.clone(), |path, name| path.join(name))
        };
        let indexed = indexed_sizes(&client).await;
        let mut own = true;
        for (rel, body) in [
            ("tw2/same.md", "plain sibling"),
            ("tw2../same.md", "two dots, a longer body"),
            ("tw2../only-dd.md", "two dots"),
        ] {
            own &= indexed.contains_key(&id(rel))
                && client
                    .get_doc(id(rel).display().to_string())
                    .await
                    .is_ok_and(|doc| doc.body.contains(body));
        }
        let saved_id = id("tw2../same.md").display().to_string();
        let saved = match client.get_doc(saved_id.clone()).await {
            Ok(doc) => client
                .save_doc_parts(
                    saved_id,
                    "saved through two dots\n".into(),
                    no_op_patch(),
                    doc.mtime_ms,
                )
                .await
                .is_ok(),
            Err(_) => false,
        };
        let on_disk_size = |rel: &str| {
            std::fs::metadata(verbatim(
                &rel.split('/')
                    .fold(root.clone(), |path, name| path.join(name)),
            ))
            .map(|meta| meta.len())
            .ok()
        };
        let disk_body = |rel: &str| {
            std::fs::read_to_string(verbatim(
                &rel.split('/')
                    .fold(root.clone(), |path, name| path.join(name)),
            ))
            .unwrap_or_default()
        };
        let sibling_kept = disk_body("tw2/same.md").contains("plain sibling");
        let saved_to_own = disk_body("tw2../same.md").contains("saved through two dots");
        let saved_in_own = eventually(Duration::from_secs(5), || async {
            let indexed = indexed_sizes(&client).await;
            indexed.get(&id("tw2../same.md")).copied() == on_disk_size("tw2../same.md")
                && indexed.get(&id("tw2/same.md")).copied() == on_disk_size("tw2/same.md")
        })
        .await;
        dot_dots.insert(
            name.to_string(),
            json!({ "ownContent": own, "saved": saved, "siblingKept": sibling_kept, "savedToOwnFile": saved_to_own, "savedInOwnRecord": saved_in_own }),
        );
    }
    let dot_dots_own = dot_dots.values().all(|root| {
        root.as_object()
            .is_some_and(|checks| checks.values().all(|check| check == true))
    });
    j.guard(
        "a folder ending in two dots beside its plain sibling lists its docs with their own content, and a save through it updates its own doc",
        dot_dots_own,
        Value::Object(dot_dots),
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
