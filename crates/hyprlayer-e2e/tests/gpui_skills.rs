//! The Workshop's Skills section against the real server: add a skill in each scope from the
//! dialog, update both when the branch tip moves, remove one, add a skills.sh pick, and the
//! bundle footer. Hermetic like `skill_sources`: a `file://` git base and a canned skills.sh.
//! Needs `--features gpui`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

use hyprlayer_core::models::SkillScope;
use hyprlayer_core::skill_sources::{SkillLockState, SkillLockStatus};
use hyprlayer_core::skills::SkillFile;
use hyprlayer_desktop::features::workshop::Section;
use hyprlayer_desktop::features::workshop::bundle::Chip;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};
use hyprlayer_server::client::RpcClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SETTLE: Duration = Duration::from_secs(30);
const LINE: f32 = 18.2;
const STEP_PADDING: f32 = 16.0;
const LINK_BASE: &str = "https://github.com/code/skill-src/tree/main/skills";
const DEMO: &str = "---\nname: demo\ndescription: Demo skill.\nallowed-tools: Bash(git:*), Read\n---\n\nDemo body.\n";
const DEMO_V2: &str = "---\nname: demo\ndescription: Demo skill.\nallowed-tools: Bash(git:*), Read\n---\n\nDemo body, version two.\n";

fn skill(name: &str) -> String {
    format!("---\nname: {name}\ndescription: Source skill {name}.\n---\n\nBody.\n")
}

fn workshop(d: &Value) -> &Value {
    &d["shell"]["workshop"]
}

fn view(d: &Value) -> &Value {
    &workshop(d)["view"]
}

fn footer(d: &Value) -> &Value {
    &workshop(d)["footer"]
}

fn add_flow(d: &Value) -> &Value {
    &view(d)["add"]["flow"]
}

/// The lock's entry for `folder`, without the volatile `installedAt` and `hash`.
fn lock_entry(lock: &Path, folder: &str) -> Value {
    std::fs::read_to_string(lock)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(|lock| lock["skills"][folder].clone())
        .filter(|e| !e.is_null())
        .map_or(Value::Null, |e| {
            json!({
                "commit": e["commit"],
                "ref": e["ref"],
                "repo": e["repo"],
                "source": e["source"],
                "targets": e["targets"],
            })
        })
}

/// A link that resolves into `store`: the copy every target reads.
fn links_to(link: &Path, store: &Path) -> bool {
    let is_link =
        cfg!(windows) || std::fs::symlink_metadata(link).is_ok_and(|m| m.file_type().is_symlink());
    let same = match (std::fs::canonicalize(link), std::fs::canonicalize(store)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    is_link && same
}

fn write_legacy_link(link: &Path, target: &str) {
    unlink(link);
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("write the legacy link");
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(target, link).expect("write the legacy link");
}

fn unlink(path: &Path) {
    let _ = std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path));
}

fn gone(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err()
}

fn locks(io: &Io, client: &RpcClient, project: Option<String>) -> Vec<SkillLockStatus> {
    io.handle()
        .block_on(client.list_skill_locks(project))
        .expect("list_skill_locks")
}

fn lock_keys(locks: &[SkillLockStatus]) -> Vec<String> {
    let mut keys: Vec<String> = locks
        .iter()
        .map(|l| {
            let scope = serde_json::to_value(l.scope).unwrap_or_default();
            format!("{}:{}", scope.as_str().unwrap_or_default(), l.name)
        })
        .collect();
    keys.sort();
    keys
}

fn skill_files(io: &Io, client: &RpcClient, project: Option<String>) -> Vec<SkillFile> {
    io.handle()
        .block_on(client.list_skill_files(project))
        .expect("list_skill_files")
}

/// `~/code/skill-src`: the GitHub repo `code/skill-src` as `HYPRLAYER_SKILLS_GIT_BASE` sees it.
fn skill_source(sandbox: &Sandbox) -> PathBuf {
    let other = skill("other");
    let third = skill("third");
    let src = sandbox.fixture_repo(
        "skill-src",
        &[
            ("README.md", "# skill-src\n"),
            ("skills/demo/SKILL.md", DEMO),
            ("skills/demo/refs/notes.md", "notes\n"),
            ("skills/other/SKILL.md", &other),
            ("skills/third/SKILL.md", &third),
        ],
    );
    sandbox.git(&src, &["config", "uploadpack.allowFilter", "true"]);
    sandbox.git(&src, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    src
}

struct SkillsShStub {
    addr: std::net::SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
    release: Arc<Notify>,
    official_broken: Arc<AtomicBool>,
    hold_nextjs: Arc<AtomicBool>,
    release_nextjs: Arc<Notify>,
    release_search: Arc<Notify>,
}

fn official_page_html(total: usize) -> String {
    let mut skills = Vec::with_capacity(total);
    skills.push(r#"{"name":"official-pick","installs":9000}"#.to_string());
    let fillers = total.saturating_sub(2);
    for i in 0..fillers {
        skills.push(format!(
            r#"{{"name":"pack-skill-{i:03}","installs":{}}}"#,
            5000 - i
        ));
    }
    let payload = format!(
        r#"{{"owners":[{{"owner":"vercel-labs","repos":[{{"repo":"vercel-labs/skills","totalInstalls":9000,"skills":[{}]}}]}},{{"owner":"anthropics","repos":[{{"repo":"anthropics/pack","totalInstalls":50000,"skills":[{}]}}]}},{{"owner":"stripe","repos":[{{"repo":"stripe/skills","totalInstalls":50,"skills":[{{"name":"stripe-billing","installs":50}}]}}]}}],"totalOwners":3,"totalRepos":3,"totalSkills":{total},"generatedAt":"2026-05-28T00:00:00Z"}}"#,
        skills[0],
        skills[1..].join(","),
    );
    let chunk = format!(r#"2e:["$","$L38",null,{{"data":{payload}}}]"#);
    let encoded = serde_json::to_string(&chunk).expect("encode flight chunk");
    format!(
        "<!doctype html><html><body><script>self.__next_f.push([1,{encoded}])</script></body></html>"
    )
}

async fn skills_sh_stub() -> SkillsShStub {
    const PAGE_0: &str = r#"{"skills":[{"source":"code/skill-src","skillId":"demo","name":"demo","installs":3700000,"isOfficial":true},{"source":"code/skill-src","skillId":"other","name":"other","installs":1200,"isOfficial":false}],"total":3,"hasMore":true,"page":0}"#;
    const PAGE_1: &str = r#"{"skills":[{"source":"code/skill-src","skillId":"third","name":"third","installs":40,"isOfficial":false}],"total":3,"hasMore":false,"page":1}"#;
    const SEARCH: &str = r#"{"skills":[{"id":"code/skill-src/other","source":"code/skill-src","skillId":"other","name":"other","installs":1200}]}"#;
    const SEARCH_KUBE: &str = r#"{"skills":[{"id":"code/skill-src/demo","source":"code/skill-src","skillId":"demo","name":"demo","installs":3700000}]}"#;
    const OWNER_ALL: &str = r#"{"skills":[{"id":"vercel-labs/agent-skills/deploy-to-vercel","source":"vercel-labs/agent-skills","skillId":"deploy-to-vercel","name":"deploy-to-vercel","installs":241000},{"id":"vercel-labs/agent-skills/vercel-optimize","source":"vercel-labs/agent-skills","skillId":"vercel-optimize","name":"vercel-optimize","installs":174000}]}"#;
    const OWNER_DEPLOY: &str = r#"{"skills":[{"id":"vercel-labs/agent-skills/deploy-to-vercel","source":"vercel-labs/agent-skills","skillId":"deploy-to-vercel","name":"deploy-to-vercel","installs":241000}]}"#;
    const OWNER_EMPTY: &str = r#"{"skills":[]}"#;
    const EMPTY: &str = r#"{"skills":[]}"#;
    const TOPIC_REACT: &str = r#"<!doctype html><html><body><a href="/vercel-labs/agent-skills/vercel-react-best-practices">r</a><a href="/shadcn/ui/shadcn">s</a></body></html>"#;
    const TOPIC_NEXTJS: &str = r#"<!doctype html><html><body><a href="/vercel-labs/next-skills/next-best-practices">n</a></body></html>"#;
    const TOPIC_EMPTY: &str =
        r#"<!doctype html><html><body><a href="/topic/react">none</a></body></html>"#;
    const OFFICIAL_BROKEN: &str = "<!doctype html><html><body>changed shape</body></html>";
    let official_ok = Arc::new(official_page_html(205));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the stub");
    let addr = listener.local_addr().expect("stub address");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let hold_first = Arc::new(AtomicBool::new(true));
    let release = Arc::new(Notify::new());
    let official_broken = Arc::new(AtomicBool::new(false));
    let hold_nextjs = Arc::new(AtomicBool::new(false));
    let release_nextjs = Arc::new(Notify::new());
    let release_search = Arc::new(Notify::new());
    let (log, gate, notify, broken_flag, next_gate, next_notify, notify_search) = (
        requests.clone(),
        hold_first.clone(),
        release.clone(),
        official_broken.clone(),
        hold_nextjs.clone(),
        release_nextjs.clone(),
        release_search.clone(),
    );
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (
                log,
                gate,
                notify,
                broken_flag,
                next_gate,
                next_notify,
                notify_search,
                official_ok,
            ) = (
                log.clone(),
                gate.clone(),
                notify.clone(),
                broken_flag.clone(),
                next_gate.clone(),
                next_notify.clone(),
                notify_search.clone(),
                official_ok.clone(),
            );
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&head);
                let first = line.lines().next().unwrap_or_default().to_string();
                log.lock().expect("request log").push(first.clone());
                if first.starts_with("GET /official ") {
                    let response = "HTTP/1.1 308 Permanent Redirect\r\nLocation: /official-resolved\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(response.as_bytes()).await;
                    return;
                }
                let (status, content_type, body): (&str, &str, &str) =
                    if first.starts_with("GET /official-resolved ") {
                        if broken_flag.load(Ordering::SeqCst) {
                            ("200 OK", "text/html; charset=utf-8", OFFICIAL_BROKEN)
                        } else {
                            ("200 OK", "text/html; charset=utf-8", official_ok.as_str())
                        }
                    } else if first.starts_with("GET /api/skills/all-time/0") {
                        if gate.swap(false, Ordering::SeqCst) {
                            notify.notified().await;
                            (
                                "400 Bad Request",
                                "application/json",
                                r#"{"error":"Invalid view"}"#,
                            )
                        } else {
                            ("200 OK", "application/json", PAGE_0)
                        }
                    } else if first.starts_with("GET /api/skills/all-time/1") {
                        ("200 OK", "application/json", PAGE_1)
                    } else if first.starts_with("GET /api/skills/") {
                        (
                            "400 Bad Request",
                            "application/json",
                            r#"{"error":"Invalid view"}"#,
                        )
                    } else if first.starts_with("GET /topic/react") {
                        ("200 OK", "text/html; charset=utf-8", TOPIC_REACT)
                    } else if first.starts_with("GET /topic/nextjs") {
                        if next_gate.swap(false, Ordering::SeqCst) {
                            next_notify.notified().await;
                        }
                        ("200 OK", "text/html; charset=utf-8", TOPIC_NEXTJS)
                    } else if first.starts_with("GET /topic/marketing") {
                        ("200 OK", "text/html; charset=utf-8", TOPIC_EMPTY)
                    } else if first.starts_with("GET /api/search?")
                        && first.contains("owner=vercel-labs")
                    {
                        if first.contains("q=kubernetes") {
                            ("200 OK", "application/json", OWNER_EMPTY)
                        } else if first.contains("q=deploy") {
                            ("200 OK", "application/json", OWNER_DEPLOY)
                        } else {
                            ("200 OK", "application/json", OWNER_ALL)
                        }
                    } else if first.starts_with("GET /api/search?q=otht&") {
                        notify_search.notified().await;
                        ("200 OK", "application/json", EMPTY)
                    } else if first.starts_with("GET /api/search?q=kubernetes") {
                        ("200 OK", "application/json", SEARCH_KUBE)
                    } else {
                        ("200 OK", "application/json", SEARCH)
                    };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    SkillsShStub {
        addr,
        requests,
        release,
        official_broken,
        hold_nextjs,
        release_nextjs,
        release_search,
    }
}

/// Opens Add skill, previews `link`, and waits for the flow to be ready.
fn preview_link(shell: &mut Shell, link: &str) -> (bool, Value) {
    shell.click("skills-add");
    shell.wait(SETTLE, |d| {
        view(d)["add"]["step"] == "idle" && painted(d, "skill-add-link")
    });
    shell.click("skill-add-link");
    shell.type_text(link);
    shell.wait(SETTLE, |d| view(d)["add"]["link"] == link);
    shell.click("skill-add-preview");
    shell.wait(SETTLE, |d| {
        view(d)["add"]["step"] == "reviewing" && add_flow(d)["state"] == "ready"
    })
}

#[test]
fn gpui_skills() {
    let io = Io::start();
    #[cfg(feature = "render-capture")]
    if std::env::var("HYPRLAYER_CAPTURE_SKILLS_FILTERS").is_ok() {
        capture::run(&io);
        return;
    }
    let mut sandbox = Sandbox::new();
    let claude_config = sandbox.root.join("claude-config");
    sandbox.set_env("CLAUDE_CONFIG_DIR", claude_config.clone());
    sandbox.set_env(
        "HYPRLAYER_SKILLS_GIT_BASE",
        format!("file://{}", sandbox.home.display()),
    );
    let stub = io.handle().block_on(skills_sh_stub());
    sandbox.set_env("HYPRLAYER_SKILLS_API_URL", format!("http://{}", stub.addr));
    let repo = sandbox.fixture_repo("app", &[("README.md", "# app\n")]);
    let src = skill_source(&sandbox);
    let mut j = Journey::new("gpui_skills", &sandbox);
    j.alias(claude_config.display().to_string(), "$CLAUDE_CONFIG_DIR");
    let head = sandbox.git(&src, &["rev-parse", "HEAD"]);
    j.alias(head.clone(), "$HEAD");
    let config_dir = sandbox
        .cli_config()
        .parent()
        .expect("the CLI config dir")
        .to_path_buf();
    let global_store = config_dir.join("skills");
    let global_lock = config_dir.join("skills.lock");
    let project_store = repo.join(".agents/hyprlayer/skills");
    let project_lock = repo.join(".agents/hyprlayer/skills.lock");
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut shell = Shell::open(&io, &sandbox);
    shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");

    j.step("Skills lists the server's skills, and the bundle footer shows its status");
    shell.nav(|n, _, cx| n.open_workshop(Section::Skills, None, cx));
    let listed = skill_files(&io, &client, None);
    let (opened, d) = shell.wait(SETTLE, |d| {
        view(d)["kind"] == "skills"
            && painted(d, "skill-library")
            && workshop(d)["counts"]["skills"] == listed.len()
    });
    let status = io
        .handle()
        .block_on(client.agent_bundle_status())
        .expect("agent_bundle_status");
    let chip = Chip::of(Some(&status), false, false);
    let (footed, d2) = shell.wait(SETTLE, |d| {
        footer(d)["chip"] == chip.kind() && footer(d)["checking"] == false
    });
    let control = ["bundle-refresh", "bundle-update", "bundle-repair"]
        .iter()
        .any(|id| painted(&d2, id));
    j.guard(
        "the section opens on All with nothing selected, and the footer is agent_bundle_status's chip",
        opened
            && footed
            && control
            && view(&d)["filter"] == "all"
            && view(&d)["selected"].is_null()
            && painted(&d, "skills-add")
            && painted(&d, "skills-browse"),
        json!({
            "filter": view(&d)["filter"],
            "chipMatches": footed,
            "control": control,
            "updating": footer(&d2)["updating"],
        }),
    );

    j.step("Add skill installs a link into Global: preview, review, install, then its row");
    let (ready, d) = preview_link(&mut shell, &format!("{LINK_BASE}/demo"));
    let flow = add_flow(&d).clone();
    j.guard(
        "the preview offers Global only, for both targets, and lists its files",
        ready
            && flow["scope"] == "global"
            && flow["targets"] == json!(["claude", "agents"])
            && flow["conflicts"] == json!([])
            && painted(&d, "skill-install-scope:global")
            && painted(&d, "skill-install-submit"),
        json!({
            "name": flow["name"],
            "mode": flow["mode"],
            "scope": flow["scope"],
            "targets": flow["targets"],
            "files": flow["files"],
        }),
    );
    shell.click("skill-install-submit");
    let (installed, d) = shell.wait(SETTLE, |d| add_flow(d)["state"] == "done");
    let steps = add_flow(&d)["steps"].clone();
    let demo_store = global_store.join("demo");
    let linked = links_to(&claude_config.join("skills/demo"), &demo_store)
        && links_to(&sandbox.home.join(".agents/skills/demo"), &demo_store);
    let global_locks = lock_keys(&locks(&io, &client, None));
    j.guard(
        "the install reports each step, writes the lock and links both targets to the store",
        installed
            && workshop(&d)["toast"]["title"] == "Skill added"
            && global_locks == ["global:demo"]
            && linked
            && std::fs::read_to_string(demo_store.join("SKILL.md"))
                .ok()
                .as_deref()
                == Some(DEMO),
        json!({
            "steps": steps,
            "locks": global_locks,
            "lock": lock_entry(&global_lock, "demo"),
            "linked": linked,
            "toast": workshop(&d)["toast"],
        }),
    );
    shell.click("skill-add-done");
    let demo_global = skill_files(&io, &client, None)
        .into_iter()
        .find(|s| s.name == "demo" && s.installed)
        .map(|s| s.path);
    let (selected, d) = shell.wait(SETTLE, |d| {
        view(d)["add"].is_null() && view(d)["selected"].as_str() == demo_global.as_deref()
    });
    j.guard(
        "Done closes the dialog and selects the new row",
        selected && view(&d)["detail"]["name"] == "demo" && view(&d)["detail"]["installed"] == true,
        json!({ "detail": {
            "name": view(&d)["detail"]["name"],
            "scope": view(&d)["detail"]["scope"],
            "instructions": view(&d)["detail"]["instructions"],
        }}),
    );

    j.step("Files shows each file in the read-only code view, as tall as its text");
    shell.click("skill-tab:files");
    let (shown, d) = shell.wait(SETTLE, |d| {
        let code = &view(d)["detail"]["code"];
        painted(d, "skill-file-text")
            && code["text"] == DEMO
            && code["height"].as_f64().is_some_and(|h| h > 0.)
    });
    let code = view(&d)["detail"]["code"].clone();
    let fits = shell
        .bounds_of("skill-file-text")
        .zip(code["height"].as_f64())
        .is_some_and(|(b, h)| (f64::from(f32::from(b.size.height)) - h).abs() < 1.);
    shell.click("skill-file-text");
    shell.type_text("x");
    let typed = view(&shell.dump())["detail"]["code"]["text"].clone();
    shell.click("skill-file:refs/notes.md");
    let (picked, d) = shell.wait(SETTLE, |d| {
        view(d)["detail"]["file"] == "refs/notes.md"
            && view(d)["detail"]["code"]["text"] == "notes\n"
    });
    j.guard(
        "SKILL.md shows first, every row in a box its height, typing changes nothing, and a picked file replaces it",
        shown
            && code["rows"].as_f64() >= Some(DEMO.lines().count() as f64)
            && fits
            && typed == DEMO
            && picked,
        json!({ "SKILL.md": code, "fits": fits, "typed": typed, "picked": view(&d)["detail"]["code"]["text"] }),
    );
    shell.click("skill-tab:instructions");
    shell.wait(SETTLE, |d| view(d)["detail"]["tab"] == "instructions");

    j.step("in the project's scope the same skill installs into the project, as a distinct row");
    let scope_item = format!("workshop-scope:{project}");
    shell.click("workshop-scope");
    shell.wait(SETTLE, |d| painted(d, &scope_item));
    shell.click(&scope_item);
    shell.wait(SETTLE, |d| view(d)["project"] == project.as_str());
    let (ready, d) = preview_link(&mut shell, &format!("{LINK_BASE}/demo"));
    let flow = add_flow(&d).clone();
    j.guard(
        "Global is taken by the installed copy, so the flow picks This project",
        ready && flow["scope"] == "project" && flow["conflicts"] == json!(["global"]),
        json!({ "scope": flow["scope"], "conflicts": flow["conflicts"] }),
    );
    shell.click("skill-install-submit");
    let (installed, _) = shell.wait(SETTLE, |d| add_flow(d)["state"] == "done");
    shell.click("skill-add-done");
    shell.wait(SETTLE, |d| view(d)["add"].is_null());
    let project_demo = project_store.join("demo");
    let relative = |link: &str| {
        std::fs::read_link(repo.join(link))
            .map(|p| p.display().to_string().replace('\\', "/"))
            .unwrap_or_default()
    };
    let links = json!({
        ".claude/skills/demo": relative(".claude/skills/demo"),
        ".agents/skills/demo": relative(".agents/skills/demo"),
    });
    let mine = lock_keys(&locks(&io, &client, Some(project.clone())));
    j.guard(
        "the project lock and its relative links land in the checkout",
        installed
            && mine == ["global:demo", "project:demo"]
            && links[".claude/skills/demo"] == "../../.agents/hyprlayer/skills/demo"
            && links[".agents/skills/demo"] == "../hyprlayer/skills/demo"
            && project_demo.join("SKILL.md").is_file(),
        json!({ "locks": mine, "lock": lock_entry(&project_lock, "demo"), "links": links }),
    );
    shell.click("skills-filter:installed");
    let rows: Vec<String> = skill_files(&io, &client, Some(project.clone()))
        .into_iter()
        .filter(|s| s.name == "demo" && s.installed)
        .map(|s| s.path)
        .collect();
    let row_ids: Vec<String> = rows.iter().map(|p| format!("skill-row:{p}")).collect();
    let (both, _) = shell.wait(SETTLE, |d| {
        view(d)["filter"] == "installed" && row_ids.iter().all(|id| painted(d, id))
    });
    j.guard(
        "Installed shows two demo rows, one per scope, each tracked by its own path",
        both && rows.len() == 2 && rows[0] != rows[1],
        json!({ "rows": rows.len(), "painted": both }),
    );

    j.step("project links written the old way are still ours, and Restore makes them work");
    let project_links = [
        (".claude/skills/demo", "../../.agents/hyprlayer/skills/demo"),
        (".agents/skills/demo", "../hyprlayer/skills/demo"),
    ];
    let resolves = || {
        project_links
            .iter()
            .all(|(link, _)| links_to(&repo.join(link), &project_demo))
    };
    let project_state = || {
        locks(&io, &client, Some(project.clone()))
            .into_iter()
            .find(|l| l.name == "demo" && l.scope == SkillScope::Project)
            .map(|l| l.state)
    };
    let fresh = resolves();
    project_links
        .iter()
        .for_each(|(link, target)| write_legacy_link(&repo.join(link), target));
    // windows: only a Windows link written with `/` is dead; a Unix one resolves, so there is no Broken lock to see
    #[cfg(windows)]
    assert_eq!(
        project_state(),
        Some(SkillLockState::Broken),
        "a link written with `/` is dead on Windows, so the lock is Broken before Restore"
    );
    io.handle()
        .block_on(client.restore_skills(Some(project.clone()), SkillScope::Project))
        .expect("restore_skills");
    let after = project_state();
    j.guard(
        "new project links resolve, and a link left in the old spelling is repaired by Restore",
        fresh && resolves() && after == Some(SkillLockState::Ok),
        json!({ "freshResolve": fresh, "repairedResolve": resolves(), "state": after.map(|s| format!("{s:?}")) }),
    );

    j.step("a committed project link checked out without symlinks is listed and readable");
    let link_text = sandbox.home.join("link-target");
    let committed: Vec<(String, &str)> = project_links
        .iter()
        .chain([&(".claude/skills/escape", "../../outside/escape")])
        .map(|(link, target)| {
            std::fs::write(&link_text, target).expect("write the link text");
            let blob = sandbox.git(&repo, &["hash-object", "-w", &link_text.to_string_lossy()]);
            sandbox.git(
                &repo,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("120000,{},{link}", blob.trim()),
                ],
            );
            (link.to_string(), *target)
        })
        .collect();
    std::fs::create_dir_all(repo.join("outside/escape")).expect("create the outside skill");
    std::fs::write(repo.join("outside/escape/SKILL.md"), skill("escape")).expect("write it");
    sandbox.git(
        &repo,
        &["commit", "--quiet", "--message", "Commit the skill links"],
    );
    committed
        .iter()
        .for_each(|(link, _)| unlink(&repo.join(link)));
    let mut checkout = vec!["-c", "core.symlinks=false", "checkout", "--"];
    checkout.extend(committed.iter().map(|(link, _)| link.as_str()));
    sandbox.git(&repo, &checkout);
    let stubs = committed
        .iter()
        .all(|(link, _)| std::fs::symlink_metadata(repo.join(link)).is_ok_and(|m| m.is_file()));
    let stub_rows: Vec<SkillFile> = skill_files(&io, &client, Some(project.clone()))
        .into_iter()
        .filter(|s| s.source == "project")
        .collect();
    let demo_rows: Vec<&SkillFile> = stub_rows
        .iter()
        .filter(|s| s.name == "demo" && s.installed)
        .collect();
    let stub_row = demo_rows
        .first()
        .map(|s| s.path.clone())
        .unwrap_or_default();
    let both_targets = demo_rows.len() == 1 && demo_rows[0].targets.len() == 2;
    let read = io
        .handle()
        .block_on(client.read_skill_file(Some(project.clone()), stub_row.clone()))
        .is_ok_and(|text| text == DEMO);
    let asset = io
        .handle()
        .block_on(client.read_skill_asset(
            Some(project.clone()),
            stub_row.clone(),
            "refs/notes.md".to_string(),
        ))
        .is_ok_and(|a| a.text.as_deref() == Some("notes\n"));
    let escaped = stub_rows.iter().any(|s| s.name == "escape");
    shell.click("workshop-section:prompts");
    shell.wait(SETTLE, |d| view(d)["kind"] == "prompts");
    shell.click("workshop-section:skills");
    let stub_id = format!("skill-row:{stub_row}");
    let (shown, _) = shell.wait(SETTLE, |d| painted(d, &stub_id));
    io.handle()
        .block_on(client.restore_skills(Some(project.clone()), SkillScope::Project))
        .expect("restore_skills");
    unlink(&repo.join(".claude/skills/escape"));
    j.guard(
        "the text-file links list one installed row with both targets, its files read through the store, a stub naming a dir outside the store is not followed, and Restore makes real links again",
        stubs && both_targets && read && asset && !escaped && shown && resolves(),
        json!({
            "stubs": stubs,
            "bothTargets": both_targets,
            "read": read,
            "asset": asset,
            "escaped": escaped,
            "painted": shown,
            "restored": resolves(),
        }),
    );

    j.step("a link broken while the page is away is named on its row until it is mended");
    let flagged = ".claude/skills/demo";
    let break_link = || {
        unlink(&repo.join(flagged));
        sandbox.git(
            &repo,
            &["-c", "core.symlinks=false", "checkout", "--", flagged],
        );
        sandbox.git(&repo, &["update-index", "--skip-worktree", "--", flagged]);
    };
    let mend_link = || {
        sandbox.git(
            &repo,
            &["update-index", "--no-skip-worktree", "--", flagged],
        );
        io.handle()
            .block_on(client.restore_skills(Some(project.clone()), SkillScope::Project))
            .expect("restore_skills");
    };
    let leave = |shell: &mut Shell| {
        shell.nav(|n, _, cx| {
            n.open_settings(
                hyprlayer_desktop::features::settings::Section::General,
                None,
                cx,
            )
        });
        shell.wait(SETTLE, |d| !painted(d, "skill-library"));
    };
    break_link();
    leave(&mut shell);
    let back = project.clone();
    shell.nav(move |n, _, cx| n.open_workshop(Section::Skills, Some(back), cx));
    let broken = format!("skill-broken:{stub_row}");
    let (offered, d) = shell.wait(SETTLE, |d| {
        painted(d, "skills-restore") && painted(d, &broken)
    });
    let named = (d["painted"].as_array().into_iter().flatten())
        .filter(|p| p.as_str().is_some_and(|p| p.starts_with("skill-broken:")))
        .count();
    j.guard(
        "Restore is offered, and only the broken skill's row is badged",
        offered && named == 1,
        json!({ "badged": named }),
    );
    shell.click("skills-restore");
    let (reported, d) = shell.wait(SETTLE, |d| painted(d, "skill-step:project:demo"));
    let outcome = view(&d)["restore"]["reports"][0]["entries"][0]["outcome"].clone();
    let lines = shell
        .bounds_of("skill-step:project:demo")
        .map(|b| (f32::from(b.size.height) - STEP_PADDING) / LINE);
    j.guard(
        "Restore shows the whole hint for why it was left",
        reported && outcome == "skipped" && lines.is_some_and(|n| n > 2.9),
        json!({ "outcome": outcome, "wraps": lines.is_some_and(|n| n > 2.9) }),
    );
    shell.click("skills-restore-done");
    shell.wait(SETTLE, |d| !painted(d, "skills-restore-dialog"));
    shell.wait(Duration::from_millis(500), |_| false);
    shell.set_active(false);
    mend_link();
    shell.set_active(true);
    let (healed, _) = shell.wait(SETTLE, |d| {
        !painted(d, "skills-restore") && !painted(d, &broken)
    });
    j.guard(
        "a link mended outside the app clears both once the window is back",
        healed && resolves(),
        json!({ "healed": healed }),
    );

    j.step("off the Workshop a window focus hashes no skills, and going back reads them again");
    let reads = |d: &Value| d["shell"]["workshop"]["lockReads"].as_u64();
    shell.wait(Duration::from_millis(500), |_| false);
    leave(&mut shell);
    let before = reads(&shell.dump());
    for _ in 0..2 {
        shell.set_active(false);
        shell.set_active(true);
        shell.wait(Duration::from_millis(500), |_| false);
    }
    let after = reads(&shell.dump());
    break_link();
    shell.nav(|n, _, cx| n.go_back(cx));
    let (fresh, _) = shell.wait(SETTLE, |d| painted(d, &broken));
    leave(&mut shell);
    mend_link();
    shell.nav(|n, _, cx| n.go_back(cx));
    let (unfocused, _) = shell.wait(SETTLE, |d| {
        painted(d, "skill-library") && !painted(d, &broken)
    });
    j.guard(
        "the locks are read when the page is shown, not while it is away",
        before.is_some() && before == after && fresh && unfocused,
        json!({
            "readWhileAway": after.zip(before).map(|(a, b)| a - b),
            "freshOnBack": fresh,
            "freshWithNoFocusChange": unfocused,
        }),
    );

    j.step("when the branch tip moves, Check for updates finds both and Update all applies them");
    std::fs::write(src.join("skills/demo/SKILL.md"), DEMO_V2).expect("change demo");
    let notes_dir = src.join("skills/demo/notes");
    std::fs::create_dir_all(&notes_dir).expect("create demo notes dir");
    for n in 1..=30 {
        std::fs::write(
            notes_dir.join(format!("change-{n:02}.md")),
            format!("# Change {n:02}\n"),
        )
        .expect("write changed file");
    }
    sandbox.git(&src, &["add", "-A"]);
    sandbox.git(
        &src,
        &["commit", "--quiet", "--all", "--message", "Demo v2"],
    );
    let tip = sandbox.git(&src, &["rev-parse", "HEAD"]);
    j.alias(tip.clone(), "$TIP");
    shell.click("skills-check-updates");
    let (found, d) = shell.wait(SETTLE, |d| {
        view(d)["updates"]["outdated"]
            .as_array()
            .is_some_and(|o| o.len() == 2)
    });
    let outdated = view(&d)["updates"]["outdated"].clone();
    shell.click("skills-update-all");
    let mut changes_scroll = Value::Null;
    let reviews: Vec<Value> = (0..2)
        .map(|i| {
            let (asked, d) = shell.wait(SETTLE, |d| view(d)["review"]["state"] == "ready");
            let review = view(&d)["review"].clone();
            if i == 0 {
                let first_h = shell
                    .bounds_of("skill-install-change:SKILL.md")
                    .map(|b| f32::from(b.size.height));
                let last_hidden = shell
                    .bounds_of("skill-install-change:notes/change-30.md")
                    .is_none();
                let list_box = shell.bounds_of("skill-install-changes");
                if let Some(b) = list_box {
                    let at = gpui::point(b.center().x, b.origin.y + b.size.height * 0.7);
                    shell.scroll(at, -1200.0);
                }
                let (scrolled, _) = shell.wait(SETTLE, |d| {
                    painted(d, "skill-install-change:notes/change-30.md")
                });
                let last_h = shell
                    .bounds_of("skill-install-change:notes/change-30.md")
                    .map(|b| f32::from(b.size.height));
                let submit_in_view = shell
                    .bounds_of("skill-install-submit")
                    .is_some_and(|b| f32::from(b.bottom()) <= 900.0);
                changes_scroll = json!({
                    "firstRowTall": first_h.is_some_and(|h| h >= 12.0),
                    "lastStartsHidden": last_hidden,
                    "scrolledToLast": scrolled,
                    "lastRowTall": last_h.is_some_and(|h| h >= 12.0),
                    "submitInView": submit_in_view,
                });
            }
            shell.click("skill-install-submit");
            let (done, _) = shell.wait(SETTLE, |d| view(d)["review"]["state"] == "done");
            shell.click("skill-review-done");
            json!({
                "asked": asked,
                "mode": review["mode"],
                "scope": review["scope"],
                "changes": review["changes"],
                "done": done,
            })
        })
        .collect();
    let (settled, d) = shell.wait(SETTLE, |d| {
        view(d)["review"].is_null() && view(d)["updating"] == false
    });
    let moved = lock_entry(&global_lock, "demo")["commit"] == tip.as_str()
        && lock_entry(&project_lock, "demo")["commit"] == tip.as_str();
    let rewritten = std::fs::read_to_string(demo_store.join("SKILL.md"))
        .ok()
        .as_deref()
        == Some(DEMO_V2)
        && std::fs::read_to_string(project_demo.join("SKILL.md"))
            .ok()
            .as_deref()
            == Some(DEMO_V2);
    let changes_ok = changes_scroll["firstRowTall"] == true
        && changes_scroll["lastStartsHidden"] == true
        && changes_scroll["scrolledToLast"] == true
        && changes_scroll["lastRowTall"] == true
        && changes_scroll["submitInView"] == true;
    j.guard(
        "each changed update stops for approval, then both locks and stores move to the tip",
        found
            && changes_ok
            && reviews
                .iter()
                .all(|r| r["asked"] == true && r["done"] == true)
            && settled
            && moved
            && rewritten
            && view(&d)["updates"].is_null(),
        json!({
            "outdated": outdated,
            "changesScroll": changes_scroll,
            "reviews": reviews,
            "moved": moved,
            "rewritten": rewritten,
            "updatesAfter": view(&d)["updates"],
        }),
    );

    j.step("Remove deletes the project copy, its links and its lock entry, and nothing global");
    project_links
        .iter()
        .for_each(|(link, target)| write_legacy_link(&repo.join(link), target));
    // windows: only a Windows link written with `/` is dead; a Unix one resolves, so there is no Broken lock to see
    #[cfg(windows)]
    assert_eq!(
        project_state(),
        Some(SkillLockState::Broken),
        "Remove starts from the dead links an older version left"
    );
    shell.click("workshop-section:prompts");
    shell.wait(SETTLE, |d| view(d)["kind"] == "prompts");
    shell.click("workshop-section:skills");
    shell.wait(SETTLE, |d| view(d)["kind"] == "skills");
    let project_rows: Vec<String> = skill_files(&io, &client, Some(project.clone()))
        .into_iter()
        .filter(|s| s.name == "demo" && s.source == "project" && s.installed)
        .map(|s| s.path)
        .collect();
    let project_row = project_rows.first().cloned().unwrap_or_default();
    let listed = project_rows.len() == 1
        && io
            .handle()
            .block_on(client.read_skill_file(Some(project.clone()), project_row.clone()))
            .is_ok_and(|text| text == DEMO_V2);
    shell.click(&format!("skill-row:{project_row}"));
    let (shown, _) = shell.wait(SETTLE, |d| {
        view(d)["detail"]["path"] == project_row.as_str()
            && view(d)["detail"]["instructions"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
    });
    shell.click("skill-more");
    let (menu, _) = shell.wait(SETTLE, |d| painted(d, "skill-menu:remove"));
    shell.click("skill-menu:remove");
    let (asked, _) = shell.wait(SETTLE, |d| {
        painted(d, "skill-remove-confirm") && view(d)["detail"]["removing"]["busy"] == false
    });
    shell.click("skill-remove-confirm");
    let row_id = format!("skill-row:{project_row}");
    let (removed, d) = shell.wait(SETTLE, |d| {
        view(d)["selected"].is_null() && !painted(d, "skill-remove-confirm") && !painted(d, &row_id)
    });
    let after = lock_keys(&locks(&io, &client, Some(project.clone())));
    let cleared = gone(&project_demo)
        && gone(&repo.join(".claude/skills/demo"))
        && gone(&repo.join(".agents/skills/demo"));
    j.guard(
        "the project entry, store and links are gone; the global install stays",
        listed
            && shown
            && menu
            && asked
            && removed
            && workshop(&d)["toast"]["title"] == "Skill removed"
            && after == ["global:demo"]
            && cleared
            && demo_store.join("SKILL.md").is_file(),
        json!({
            "locks": after,
            "cleared": cleared,
            "toast": workshop(&d)["toast"],
            "flow": [shown, menu, asked, removed],
        }),
    );

    j.step("a missing link offers Restore, which relinks it from the lock");
    let claude_link = claude_config.join("skills/demo");
    std::fs::remove_dir(&claude_link)
        .or_else(|_| std::fs::remove_file(&claude_link))
        .expect("drop the Claude Code link");
    shell.click("workshop-section:prompts");
    shell.wait(SETTLE, |d| view(d)["kind"] == "prompts");
    shell.click("workshop-section:skills");
    let (offered, _) = shell.wait(SETTLE, |d| {
        view(d)["kind"] == "skills" && painted(d, "skills-restore")
    });
    shell.click("skills-restore");
    let (restored, d) = shell.wait(SETTLE, |d| {
        view(d)["restore"]["reports"]
            .as_array()
            .is_some_and(|r| !r.is_empty())
            && painted(d, "skills-restore-dialog")
    });
    let reports = view(&d)["restore"]["reports"].clone();
    let relinked = links_to(&claude_link, &demo_store);
    shell.click("skills-restore-done");
    let (closed, _) = shell.wait(SETTLE, |d| {
        view(d)["restore"].is_null() && !painted(d, "skills-restore")
    });
    // gpui-component hands focus back on a timer once the exit ends; on the test clock it would
    // land after the next click.
    shell.wait(Duration::from_millis(500), |_| false);
    let states: Vec<String> = locks(&io, &client, None)
        .iter()
        .map(|l| format!("{}:{:?}", l.name, l.state))
        .collect();
    j.guard(
        "Restore runs for the broken scope, reports the relink, and the button goes once the lock is whole",
        offered && restored && relinked && closed && states == ["demo:Ok"],
        json!({ "reports": reports, "relinked": relinked, "locks": states }),
    );

    j.step("skills.sh lists its leaderboard, searches, and a pick installs through the same flow");
    shell.click("skills-browse");
    let (loading, d) = shell.wait(SETTLE, |d| {
        painted(d, "skills-sh-loading") && view(d)["browse"]["loading"] == true
    });
    let turning = d["spinners"].as_u64().unwrap_or(0) >= 1;
    let _settling = shell.next_frames(5);
    let spin_redraws = shell.next_frames(20);
    let no_tabs = !painted(&d, "skills-sh-view:all-time")
        && !painted(&d, "skills-sh-view:trending")
        && !painted(&d, "skills-sh-view:hot");
    stub.release.notify_one();
    let (refused, d) = shell.wait(SETTLE, |d| {
        painted(d, "skills-sh-error") && painted(d, "skills-sh-list-retry")
    });
    let refusal = view(&d)["browse"]["error"].clone();
    shell.click("skills-sh-list-retry");
    let (board, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["rows"]
            .as_array()
            .is_some_and(|r| r.len() == 2)
            && view(d)["browse"]["hasMore"] == true
    });
    let leaderboard = view(&d)["browse"]["rows"].clone();
    shell.click("skills-sh-more");
    let (paged, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["rows"]
            .as_array()
            .is_some_and(|r| r.len() == 3)
            && view(d)["browse"]["hasMore"] == false
    });
    let after_more = view(&d)["browse"]["rows"].clone();
    let settled_spinners = d["spinners"].as_u64().unwrap_or(0);
    shell.click("skills-sh-search");
    shell.type_text("oth");
    let (searched, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["searching"] == true
            && view(d)["browse"]["rows"] == json!(["code/skill-src/other"])
    });
    shell.type_text("t");
    let (second_loading, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["query"] == "otht" && view(d)["browse"]["loading"] == true
    });
    shell.key("backspace");
    let (reverted, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["query"] == "oth" && view(d)["browse"]["loading"] == false
    });
    stub.release_search.notify_one();
    let (_, after_late) = shell.wait(Duration::from_millis(400), |_| false);
    let kept_rows = view(&after_late)["browse"]["query"] == "oth"
        && view(&after_late)["browse"]["rows"] == json!(["code/skill-src/other"])
        && view(&after_late)["browse"]["error"].is_null();
    let found = view(&d)["browse"]["rows"].clone();
    shell.click("skills-sh-row:code/skill-src/other");
    let (picked, _) = shell.wait(SETTLE, |d| view(d)["browse"]["pick"]["preview"] == "ready");
    shell.click("skills-sh-add");
    let (offered_once, _) = shell.wait(SETTLE, |d| view(d)["browse"]["add"]["state"] == "ready");
    shell.key("escape");
    let (cancelled, _) = shell.wait(SETTLE, |d| view(d)["browse"]["add"].is_null());
    shell.click("skills-sh-add");
    let (offered, d) = shell.wait(SETTLE, |d| view(d)["browse"]["add"]["state"] == "ready");
    let scope = view(&d)["browse"]["add"]["scope"].clone();
    shell.click("skill-install-submit");
    let (added, _) = shell.wait(SETTLE, |d| view(d)["browse"]["add"]["state"] == "done");
    shell.click("skill-pick-done");
    let (repicked, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["add"].is_null()
            && view(d)["browse"]["pick"]["preview"] == "ready"
            && view(d)["browse"]["pick"]["installed"] == true
    });
    let asked: Vec<String> = stub.requests.lock().expect("request log").clone();
    let hit_board = asked
        .iter()
        .any(|r| r.starts_with("GET /api/skills/all-time/0"));
    let hit_page_1 = asked
        .iter()
        .any(|r| r.starts_with("GET /api/skills/all-time/1"));
    let hit_search = asked
        .iter()
        .any(|r| r.starts_with("GET /api/search") && r.contains("oth"));
    let mine = lock_keys(&locks(&io, &client, Some(project.clone())));
    j.guard(
        "the stub's rows show, the wheel turns without redraws, refusal retries, Load more pages, and a pick installs",
        loading
            && turning
            && spin_redraws == 0
            && no_tabs
            && refused
            && refusal
                == json!({
                    "code": "skill_source_refused",
                    "message": "The skill source refused the request (HTTP 400).",
                    "remedy": null,
                })
            && board
            && paged
            && settled_spinners == 0
            && searched
            && second_loading
            && reverted
            && kept_rows
            && picked
            && offered_once
            && cancelled
            && offered
            && added
            && repicked
            && hit_board
            && hit_page_1
            && hit_search
            && mine == ["global:demo", "project:other"],
        json!({
            "turning": turning,
            "spinRedraws": spin_redraws,
            "noTabs": no_tabs,
            "refusal": refusal,
            "leaderboard": leaderboard,
            "afterMore": after_more,
            "search": found,
            "staleSearchDropped": kept_rows,
            "scope": scope,
            "locks": mine,
            "pick": view(&d)["browse"]["pick"],
        }),
    );

    j.step("skills.sh filter menu, Official auto-paging, topics, owner search, late answers, and clear");
    let clear_search = |shell: &mut Shell| {
        shell.click("skills-sh-search");
        shell.key(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
        shell.key("backspace");
    };
    clear_search(&mut shell);
    let (back_to_board, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["searching"] == false && painted(d, "skills-sh-filter")
    });
    shell.click("skills-sh-filter");
    let (menu_open, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filterMenu"]["open"] == true && painted(d, "skills-sh-filter-menu")
    });
    shell.key("enter");
    shell.wait(Duration::from_millis(200), |_| false);
    let after_mouse_enter = shell.dump();
    let mouse_enter_noop = view(&after_mouse_enter)["browse"]["filterMenu"]["open"] == true
        && view(&after_mouse_enter)["browse"]["filter"].is_null();
    shell.key("escape");
    let (menu_escaped, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filterMenu"]["open"] == false && !painted(d, "skills-sh-filter-menu")
    });
    shell.key("enter");
    let (kb_open, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filterMenu"]["open"] == true
            && view(d)["browse"]["filterMenu"]["cursor"] == 0
    });
    shell.key("down");
    let (kb_moved, _) = shell.wait(SETTLE, |d| view(d)["browse"]["filterMenu"]["cursor"] == 1);
    shell.key("enter");
    let (topic_loaded, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filter"]["topic"] == "react"
            && view(d)["browse"]["rows"]
                == json!([
                    "vercel-labs/agent-skills/vercel-react-best-practices",
                    "shadcn/ui/shadcn",
                ])
    });
    let react_rows = view(&d)["browse"]["rows"].clone();
    let reqs_before_topic_narrow = stub.requests.lock().expect("request log").len();
    shell.click("skills-sh-search");
    shell.type_text("shadcn");
    let (topic_narrowed, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["rows"] == json!(["shadcn/ui/shadcn"])
    });
    let reqs_after_topic_narrow = stub.requests.lock().expect("request log").len();
    let topic_local_only = reqs_after_topic_narrow == reqs_before_topic_narrow;
    clear_search(&mut shell);
    shell.type_text("kubernetes");
    let (topic_none, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["rows"] == json!([])
            && view(d)["browse"]["emptyText"] == "No React skills match “kubernetes”"
            && !painted(d, "skills-sh-clear-filter")
            && !painted(d, "skills-sh-more")
    });
    let topic_none_text = view(&d)["browse"]["emptyText"].clone();
    clear_search(&mut shell);
    shell.wait(SETTLE, |d| {
        view(d)["browse"]["rows"]
            .as_array()
            .is_some_and(|r| r.len() == 2)
    });
    shell.click("skills-sh-filter");
    shell.wait(SETTLE, |d| painted(d, "skills-sh-filter-item:marketing"));
    shell.click("skills-sh-filter-item:marketing");
    let (topic_error, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filter"]["topic"] == "marketing"
            && view(d)["browse"]["error"]["code"] == "skill_source_unreadable"
    });
    let empty_topic_error = view(&d)["browse"]["error"].clone();
    let react_hits_before = stub
        .requests
        .lock()
        .expect("request log")
        .iter()
        .filter(|r| r.starts_with("GET /topic/react"))
        .count();
    shell.click("skills-sh-filter");
    shell.wait(SETTLE, |d| painted(d, "skills-sh-filter-item:react"));
    shell.click("skills-sh-filter-item:react");
    let (topic_cached, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filter"]["topic"] == "react"
            && view(d)["browse"]["rows"]
                == json!([
                    "vercel-labs/agent-skills/vercel-react-best-practices",
                    "shadcn/ui/shadcn",
                ])
    });
    let react_hits_after = stub
        .requests
        .lock()
        .expect("request log")
        .iter()
        .filter(|r| r.starts_with("GET /topic/react"))
        .count();

    stub.hold_nextjs.store(true, Ordering::SeqCst);
    shell.click("skills-sh-filter");
    shell.wait(SETTLE, |d| painted(d, "skills-sh-filter-item:nextjs"));
    shell.click("skills-sh-filter-item:nextjs");
    let (nextjs_loading, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filter"]["topic"] == "nextjs" && view(d)["browse"]["loading"] == true
    });
    shell.click("skills-sh-filter");
    shell.wait(SETTLE, |d| painted(d, "skills-sh-filter-owner"));
    shell.click("skills-sh-filter-owner");
    shell.type_text("bad/owner");
    shell.key("enter");
    let (bad_owner_rejected, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filterMenu"]["open"] == true
            && painted(d, "skills-sh-filter-owner-error")
    });
    shell.key(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    shell.type_text("vercel-labs");
    shell.key("enter");
    let (owner_loaded, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filter"]["owner"] == "vercel-labs"
            && view(d)["browse"]["rows"]
                == json!([
                    "vercel-labs/agent-skills/deploy-to-vercel",
                    "vercel-labs/agent-skills/vercel-optimize",
                ])
    });
    stub.release_nextjs.notify_one();
    shell.wait(Duration::from_millis(300), |_| false);
    let late_dropped = view(&shell.dump())["browse"]["rows"]
        == json!([
            "vercel-labs/agent-skills/deploy-to-vercel",
            "vercel-labs/agent-skills/vercel-optimize",
        ]);
    let owner_rows = view(&d)["browse"]["rows"].clone();
    shell.click("skills-sh-search");
    shell.type_text("deploy");
    shell.click("skills-sh-filter");
    shell.wait(SETTLE, |d| painted(d, "skills-sh-filter-owner"));
    shell.click("skills-sh-filter-owner");
    shell.key("enter");
    let (owner_searched, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["rows"] == json!(["vercel-labs/agent-skills/deploy-to-vercel"])
            && view(d)["browse"]["loading"] == false
    });
    let owner_deploy_rows = view(&d)["browse"]["rows"].clone();
    clear_search(&mut shell);
    shell.type_text("kubernetes");
    let (owner_empty, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["rows"] == json!([])
            && view(d)["browse"]["loading"] == false
            && !painted(d, "skills-sh-clear-filter")
            && !painted(d, "skills-sh-more")
            && view(d)["browse"]["emptyText"] == "No skills by vercel-labs match “kubernetes”"
    });
    let owner_empty_text = view(&d)["browse"]["emptyText"].clone();
    shell.click("skills-sh-filter-clear");
    let (cleared_kept_query, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filter"].is_null()
            && view(d)["browse"]["query"] == "kubernetes"
            && view(d)["browse"]["rows"] == json!(["code/skill-src/demo"])
    });
    let after_clear = view(&d)["browse"]["rows"].clone();
    shell.key("enter");
    let (mouse_clear_focused_trigger, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filterMenu"]["open"] == true && painted(d, "skills-sh-filter-menu")
    });
    shell.key("escape");
    let (mouse_clear_escaped, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filterMenu"]["open"] == false && !painted(d, "skills-sh-filter-menu")
    });

    clear_search(&mut shell);
    stub.official_broken.store(true, Ordering::SeqCst);
    shell.click("skills-sh-filter");
    shell.wait(SETTLE, |d| painted(d, "skills-sh-filter-item:official"));
    shell.click("skills-sh-filter-item:official");
    let (official_shape_error, d) = shell.wait(Duration::from_secs(10), |d| {
        view(d)["browse"]["filter"]["kind"] == "official"
            && view(d)["browse"]["error"]["code"] == "skill_source_unreadable"
            && painted(d, "skills-sh-list-retry")
            && !painted(d, "skills-sh-more")
    });
    let official_error = view(&d)["browse"]["error"].clone();
    stub.official_broken.store(false, Ordering::SeqCst);
    shell.click("skills-sh-list-retry");
    let (official_loaded, d) = shell.wait(Duration::from_secs(10), |d| {
        view(d)["browse"]["filter"]["kind"] == "official"
            && view(d)["browse"]["rows"]
                .as_array()
                .is_some_and(|r| r.len() == 200)
            && view(d)["browse"]["hasMore"] == true
            && view(d)["browse"]["loading"] == false
    });
    let official_first = view(&d)["browse"]["rows"]
        .as_array()
        .and_then(|r| r.first())
        .cloned()
        .unwrap_or(Value::Null);
    let official_initial_count = view(&d)["browse"]["rows"].as_array().map_or(0, Vec::len);
    let reqs_before_local_more = stub.requests.lock().expect("request log").len();
    if let Some(b) = shell.bounds_of("skills-sh-row:vercel-labs/skills/official-pick") {
        let at = b.center();
        for _ in 0..8 {
            if shell
                .bounds_of("skills-sh-more")
                .is_some_and(|m| f32::from(m.bottom()) <= 900.0)
            {
                break;
            }
            shell.scroll(at, -4000.0);
        }
    }
    let official_more_painted = painted(&shell.dump(), "skills-sh-more");
    shell.click("skills-sh-more");
    let (official_revealed, d) = shell.wait(Duration::from_secs(10), |d| {
        view(d)["browse"]["rows"]
            .as_array()
            .is_some_and(|r| r.len() == 205)
            && view(d)["browse"]["hasMore"] == false
            && !painted(d, "skills-sh-more")
    });
    let official_more_local_only =
        stub.requests.lock().expect("request log").len() == reqs_before_local_more;
    let official_last = view(&d)["browse"]["rows"]
        .as_array()
        .and_then(|r| r.last())
        .cloned()
        .unwrap_or(Value::Null);
    let reqs_before_official_search = stub.requests.lock().expect("request log").len();
    shell.click("skills-sh-search");
    shell.type_text("stripe");
    let (official_deep_match, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["rows"] == json!(["stripe/skills/stripe-billing"])
            && view(d)["browse"]["loading"] == false
            && view(d)["browse"]["hasMore"] == false
            && !painted(d, "skills-sh-more")
    });
    let official_stripe = view(&d)["browse"]["rows"].clone();
    clear_search(&mut shell);
    shell.type_text("nonexistent-xyz");
    let (official_none, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["rows"] == json!([])
            && view(d)["browse"]["loading"] == false
            && view(d)["browse"]["hasMore"] == false
            && !painted(d, "skills-sh-more")
            && !painted(d, "skills-sh-clear-filter")
            && view(d)["browse"]["emptyText"] == "No official skills match “nonexistent-xyz”"
    });
    let official_none_text = view(&d)["browse"]["emptyText"].clone();
    let official_local_only =
        stub.requests.lock().expect("request log").len() == reqs_before_official_search;
    let official_hits_before_cache = stub
        .requests
        .lock()
        .expect("request log")
        .iter()
        .filter(|r| r.starts_with("GET /official "))
        .count();
    shell.click("skills-sh-filter");
    shell.wait(SETTLE, |d| painted(d, "skills-sh-filter-item:react"));
    shell.click("skills-sh-filter-item:react");
    shell.wait(SETTLE, |d| view(d)["browse"]["filter"]["topic"] == "react");
    shell.click("skills-sh-filter");
    shell.wait(SETTLE, |d| painted(d, "skills-sh-filter-item:official"));
    shell.click("skills-sh-filter-item:official");
    let (official_cached, _) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filter"]["kind"] == "official"
            && view(d)["browse"]["emptyText"] == "No official skills match “nonexistent-xyz”"
    });
    let official_hits_after_cache = stub
        .requests
        .lock()
        .expect("request log")
        .iter()
        .filter(|r| r.starts_with("GET /official "))
        .count();
    let official_redirected = stub
        .requests
        .lock()
        .expect("request log")
        .iter()
        .any(|r| r.starts_with("GET /official-resolved "));
    shell.click("skills-sh-filter");
    shell.wait(SETTLE, |d| painted(d, "skills-sh-filter-menu"));
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "skills-sh-filter-menu"));
    shell.key("tab");
    shell.key("enter");
    let (official_cleared, _) = shell.wait(Duration::from_secs(10), |d| {
        view(d)["browse"]["filter"].is_null() && view(d)["browse"]["query"] == "nonexistent-xyz"
    });
    clear_search(&mut shell);
    shell.click("skills-sh-filter");
    shell.wait(SETTLE, |d| painted(d, "skills-sh-filter-item:react"));
    shell.click("skills-sh-filter-item:react");
    shell.wait(SETTLE, |d| view(d)["browse"]["filter"]["topic"] == "react");
    shell.link().cut(true);
    let (dropped_keeps_filter, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "lost" && view(d)["browse"]["filter"]["topic"] == "react"
    });
    shell.link().cut(false);
    if painted(&shell.dump(), "recovery-retry") {
        shell.click("recovery-retry");
    }
    let (reconnected_keeps_filter, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && view(d)["browse"]["filter"]["topic"] == "react"
    });

    j.guard(
        "filter menu supports keyboard use, complete Official list with local paging, cached topics, owner search, late-answer dropping, and clear keeping query",
        back_to_board
            && menu_open
            && mouse_enter_noop
            && menu_escaped
            && kb_open
            && kb_moved
            && topic_loaded
            && topic_narrowed
            && topic_local_only
            && topic_none
            && topic_error
            && topic_cached
            && react_hits_before == 1
            && react_hits_after == 1
            && nextjs_loading
            && bad_owner_rejected
            && owner_loaded
            && late_dropped
            && owner_searched
            && owner_empty
            && cleared_kept_query
            && mouse_clear_focused_trigger
            && mouse_clear_escaped
            && official_shape_error
            && official_loaded
            && official_more_painted
            && official_revealed
            && official_more_local_only
            && official_deep_match
            && official_none
            && official_local_only
            && official_cached
            && official_hits_before_cache == official_hits_after_cache
            && official_redirected
            && official_cleared
            && dropped_keeps_filter
            && reconnected_keeps_filter,
        json!({
            "mouseEnterNoop": mouse_enter_noop,
            "mouseClearFocus": mouse_clear_focused_trigger && mouse_clear_escaped,
            "reactRows": react_rows,
            "topicNoneText": topic_none_text,
            "emptyTopicError": empty_topic_error,
            "reactFetches": react_hits_after,
            "lateDropped": late_dropped,
            "ownerRows": owner_rows,
            "ownerDeploy": owner_deploy_rows,
            "ownerEmptyText": owner_empty_text,
            "afterClear": after_clear,
            "officialError": official_error,
            "officialFirst": official_first,
            "officialInitialCount": official_initial_count,
            "officialLast": official_last,
            "officialMoreLocalOnly": official_more_local_only,
            "officialStripe": official_stripe,
            "officialNoneText": official_none_text,
            "officialRedirected": official_redirected,
            "keptAcrossDisconnect": dropped_keeps_filter && reconnected_keeps_filter,
        }),
    );

    j.step("with the server gone, an install and a bundle update fail, say why, and write nothing");
    shell.click("skills-filter:all");
    shell.wait(SETTLE, |d| view(d)["browsing"] == false);
    let (ready, _) = preview_link(&mut shell, &format!("{LINK_BASE}/third"));
    let killed = io.handle().block_on(server.kill());
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    shell.click("skill-install-submit");
    let (failed, d) = shell.wait(SETTLE, |d| {
        add_flow(d)["state"] == "failed"
            && painted(d, "skill-install-error")
            && painted(d, "skill-install-again")
    });
    let install_error = add_flow(&d)["error"].clone();
    shell.click("skill-install-again");
    let (again, _) = shell.wait(SETTLE, |d| view(d)["add"]["step"] == "idle");
    shell.key("escape");
    let (dismissed, _) = shell.wait(SETTLE, |d| view(d)["add"].is_null());
    let start_update = |shell: &mut Shell| {
        shell.nav(|n, window, cx| {
            if let Some(page) = n.workshop.clone() {
                let footer = page.update(cx, |p, cx| p.footer(window, cx));
                footer.update(cx, |f, cx| f.start_update(window, cx));
            }
        });
        shell.wait(SETTLE, |d| {
            footer(d)["outcome"]["kind"] == "failure"
                && footer(d)["updating"] == false
                && painted(d, "bundle-failure")
                && painted(d, "bundle-failure-retry")
        })
    };
    // Never let a bundle update reach the real CLI and network.
    assert!(
        killed && lost,
        "the server is down before the bundle update"
    );
    let (refused, d) = start_update(&mut shell);
    let failure = json!({
        "kind": footer(&d)["outcome"]["kind"],
        "message": footer(&d)["outcome"]["message"],
    });
    shell.key("escape");
    let (closed, _) = shell.wait(SETTLE, |d| {
        footer(d)["outcome"].is_null() && !painted(d, "bundle-failure")
    });
    let (refused_again, _) = start_update(&mut shell);
    shell.click("bundle-failure-settings");
    let (settings, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == "settings" && !painted(d, "bundle-failure")
    });
    drop(server);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    shell.click("recovery-retry");
    let (connected, _) = shell.wait(Duration::from_secs(60), |d| {
        d["connection"]["state"] == "connected"
    });
    let global = lock_keys(&locks(&io, &client, None));
    let mine = lock_keys(&locks(&io, &client, Some(project.clone())));
    let untouched = gone(&global_store.join("third")) && gone(&project_store.join("third"));
    j.guard(
        "the install says why and offers a new preview; the update failure says why and leads to Settings; no lock entry appears",
        ready
            && killed
            && lost
            && failed
            && again
            && dismissed
            && refused
            && closed
            && refused_again
            && settings
            && connected
            && global == ["global:demo"]
            && mine == ["global:demo", "project:other"]
            && untouched,
        json!({
            "installError": install_error,
            "bundle": failure,
            "global": global,
            "project": mine,
            "untouched": untouched,
        }),
    );

    j.step("an older server without skills_sh_filters hides the Filter button");
    shell.link().hide_features(&["skills_sh_filters"]);
    let mut shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    shell.nav(|n, _, cx| n.open_workshop(Section::Skills, None, cx));
    shell.wait(SETTLE, |d| painted(d, "skills-browse"));
    shell.click("skills-browse");
    let (older_loaded, d) = shell.wait(SETTLE, |d| {
        view(d)["browse"]["filterSupported"] == false
            && view(d)["browse"]["rows"]
                .as_array()
                .is_some_and(|r| !r.is_empty())
    });
    let filter_hidden = !painted(&d, "skills-sh-filter");
    j.guard(
        "without skills_sh_filters on hello, the Filter button is hidden",
        older_loaded && filter_hidden,
        json!({
            "filterSupported": view(&d)["browse"]["filterSupported"],
            "filterHidden": filter_hidden,
        }),
    );

    shell.quit();
    drop(server);
    j.finish();
}

#[cfg(feature = "render-capture")]
mod capture {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use gpui::{AppContext as _, Entity, HeadlessAppContext, MouseButton, WindowHandle, px, size};
    use gpui_component::Root;
    use hyprlayer_client::hosts::Target;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_desktop::appearance::ThemeMode;
    use hyprlayer_desktop::config::Config;
    use hyprlayer_desktop::desktop::Desktop;
    use hyprlayer_desktop::drive;
    use hyprlayer_desktop::features::workshop::Section;
    use hyprlayer_desktop::io::Io;
    use hyprlayer_desktop::shell;
    use hyprlayer_e2e::desktop::{painted, settle};
    use hyprlayer_e2e::flows::onboard_and_import;
    use hyprlayer_e2e::proxy::Proxy;
    use hyprlayer_e2e::{Journey, Sandbox, Server, Value};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::{SETTLE, view};

    fn headless_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
        #[cfg(target_os = "macos")]
        {
            std::sync::Arc::new(gpui_apple::AppleTextSystem::new())
        }
        #[cfg(not(target_os = "macos"))]
        {
            gpui_platform::current_platform(true).text_system()
        }
    }

    fn save_png(image: &image::RgbaImage, path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create screenshot dir");
        }
        image.save(path).expect("save screenshot png");
    }

    async fn capture_stub() -> (std::net::SocketAddr, Arc<AtomicBool>) {
        fn leaderboard_page(page: usize) -> String {
            let mut skills = Vec::with_capacity(200);
            if page == 0 {
                let top = [
                    ("vercel-labs/skills", "find-skills", 4900000, true),
                    ("vercel-labs/agent-browser", "agent-browser", 2200000, true),
                    ("heygen-com/hyperframes", "hyperframes-cli", 2000000, false),
                    ("heygen-com/hyperframes", "hyperframes", 2000000, false),
                    ("heygen-com/hyperframes", "media-use", 1900000, false),
                    ("mattpocock/skills", "grill-me", 1700000, false),
                    ("anthropics/skills", "frontend-design", 1300000, true),
                    (
                        "remotion-dev/skills",
                        "remotion-best-practices",
                        1100000,
                        true,
                    ),
                    (
                        "vercel-labs/agent-skills",
                        "web-design-guidelines",
                        1000000,
                        true,
                    ),
                    (
                        "vercel-labs/agent-skills",
                        "vercel-react-best-practices",
                        1000000,
                        true,
                    ),
                    ("microsoft/azure-skills", "microsoft-foundry", 962000, true),
                    ("microsoft/azure-skills", "azure-diagnostics", 953000, true),
                ];
                for (source, name, installs, official) in top {
                    skills.push(format!(
                        r#"{{"source":"{source}","skillId":"{name}","name":"{name}","installs":{installs},"isOfficial":{official}}}"#
                    ));
                }
            }
            while skills.len() < 200 {
                let n = page * 200 + skills.len();
                skills.push(format!(
                    r#"{{"source":"community/pack","skillId":"skill-{n}","name":"skill-{n}","installs":100,"isOfficial":false}}"#
                ));
            }
            format!(
                r#"{{"skills":[{}],"total":9641,"hasMore":true,"page":{page}}}"#,
                skills.join(",")
            )
        }
        let official_html: String = {
            let mut extra = Vec::with_capacity(200);
            for i in 0..200 {
                extra.push(format!(
                    r#"{{"name":"azure-skill-{i:03}","installs":{}}}"#,
                    900 - i
                ));
            }
            let payload = format!(
                concat!(
                    r#"{{"owners":["#,
                    r#"{{"owner":"vercel-labs","repos":["#,
                    r#"{{"repo":"vercel-labs/skills","totalInstalls":4900000,"skills":[{{"name":"find-skills","installs":4900000}}]}},"#,
                    r#"{{"repo":"vercel-labs/agent-browser","totalInstalls":2200000,"skills":[{{"name":"agent-browser","installs":2200000}}]}},"#,
                    r#"{{"repo":"vercel-labs/agent-skills","totalInstalls":2000000,"skills":[{{"name":"web-design-guidelines","installs":1000000}},{{"name":"vercel-react-best-practices","installs":1000000}}]}}"#,
                    r#"]}},"#,
                    r#"{{"owner":"anthropics","repos":[{{"repo":"anthropics/skills","totalInstalls":1300000,"skills":[{{"name":"frontend-design","installs":1300000}}]}}]}},"#,
                    r#"{{"owner":"remotion-dev","repos":[{{"repo":"remotion-dev/skills","totalInstalls":1100000,"skills":[{{"name":"remotion-best-practices","installs":1100000}}]}}]}},"#,
                    r#"{{"owner":"microsoft","repos":[{{"repo":"microsoft/azure-skills","totalInstalls":1915000,"skills":[{{"name":"microsoft-foundry","installs":962000}},{{"name":"azure-diagnostics","installs":953000}},{}]}}]}},"#,
                    r#"{{"owner":"stripe","repos":[{{"repo":"stripe/ai","totalInstalls":7616,"skills":[{{"name":"stripe-best-practices","installs":7616}}]}}]}}"#,
                    r#"],"totalOwners":5,"totalRepos":7,"totalSkills":209,"generatedAt":"2026-05-28T00:00:00Z"}}"#
                ),
                extra.join(","),
            );
            let chunk = format!(r#"2e:["$","$L38",null,{{"data":{payload}}}]"#);
            let encoded = serde_json::to_string(&chunk).expect("encode capture official chunk");
            format!(
                "<!doctype html><html><body><script>self.__next_f.push([1,{encoded}])</script></body></html>"
            )
        };
        const OFFICIAL_BROKEN: &str = "<!doctype html><html><body>changed layout</body></html>";
        const TOPIC_REACT: &str = concat!(
            "<!doctype html><html><body>",
            "<a href=\"/vercel-labs/agent-skills/vercel-react-best-practices\">1</a>",
            "<a href=\"/vercel-labs/agent-skills/vercel-composition-patterns\">2</a>",
            "<a href=\"/shadcn/ui/shadcn\">3</a>",
            "<a href=\"/anthropics/skills/webapp-testing\">4</a>",
            "<a href=\"/wshobson/agents/typescript-advanced-types\">5</a>",
            "<a href=\"/wshobson/agents/tailwind-design-system\">6</a>",
            "</body></html>"
        );
        const OWNER_DEPLOY: &str = r#"{"skills":[
            {"source":"vercel-labs/agent-skills","skillId":"deploy-to-vercel","name":"deploy-to-vercel","installs":241000},
            {"source":"vercel-labs/agent-skills","skillId":"vercel-deploy","name":"vercel-deploy","installs":535},
            {"source":"vercel-labs/open-agents","skillId":"deploy-open-harness","name":"deploy-open-harness","installs":183},
            {"source":"vercel-labs/vercel-deploy-codex-skill","skillId":"vercel-deploy","name":"vercel-deploy","installs":76},
            {"source":"vercel-labs/sitecore-skills","skillId":"marketplace-deploy","name":"marketplace-deploy","installs":59},
            {"source":"vercel-labs/agent-browser","skillId":"protected-vercel-deployments","name":"protected-vercel-deployments","installs":56}
        ]}"#;
        const OWNER_LONG: &str = r#"{"skills":[
            {"source":"very-long-github-organization-name-here/skills","skillId":"demo-skill","name":"demo-skill","installs":1200}
        ]}"#;
        const EMPTY: &str = r#"{"skills":[]}"#;

        let official_html = Arc::new(official_html);
        let official_broken = Arc::new(AtomicBool::new(false));
        let broken_ref = official_broken.clone();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind capture stub");
        let addr = listener.local_addr().expect("capture stub addr");
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let official_html = official_html.clone();
                let broken_ref = broken_ref.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => head.extend_from_slice(&buf[..n]),
                        }
                    }
                    let line = String::from_utf8_lossy(&head);
                    let first = line.lines().next().unwrap_or_default();
                    if first.starts_with("GET /official ") {
                        let response = "HTTP/1.1 308 Permanent Redirect\r\nLocation: /official-resolved\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(response.as_bytes()).await;
                        return;
                    }
                    let (content_type, body): (&str, String) = if first
                        .starts_with("GET /official-resolved ")
                    {
                        if broken_ref.load(Ordering::SeqCst) {
                            ("text/html; charset=utf-8", OFFICIAL_BROKEN.into())
                        } else {
                            ("text/html; charset=utf-8", official_html.as_str().into())
                        }
                    } else if let Some(rest) = first.strip_prefix("GET /api/skills/all-time/") {
                        let page = rest
                            .split_whitespace()
                            .next()
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(0);
                        ("application/json", leaderboard_page(page))
                    } else if first.starts_with("GET /topic/react") {
                        ("text/html; charset=utf-8", TOPIC_REACT.into())
                    } else if first.contains("owner=very-long-github-organization-name-here") {
                        ("application/json", OWNER_LONG.into())
                    } else if first.contains("owner=vercel-labs") && first.contains("q=kubernetes")
                    {
                        ("application/json", EMPTY.into())
                    } else if first.contains("owner=vercel-labs") {
                        ("application/json", OWNER_DEPLOY.into())
                    } else {
                        ("application/json", EMPTY.into())
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        (addr, official_broken)
    }

    struct HeadlessShell {
        cx: HeadlessAppContext,
        window: WindowHandle<Root>,
        desktop: Entity<Desktop>,
        _proxy: Proxy,
    }

    impl HeadlessShell {
        fn open(io: &Io, sandbox: &Sandbox, width: f32, height: f32) -> Self {
            let proxy_dir = sandbox.root.join("cap-proxy");
            let proxy = Proxy::start(io.handle(), &proxy_dir, sandbox.socket());
            let dir = sandbox.root.join("cap-desktop");
            let paths = AppPaths {
                config: dir.join("config"),
                data: dir.join("data"),
                log: dir.join("logs"),
            };
            let config = settle(
                Config::new(
                    "ai.brightblock.hyprlayer.e2e".into(),
                    paths,
                    Some(Target::LocalProfile(proxy_dir)),
                )
                .expect("prepare capture profile"),
            );
            let mut cx = HeadlessAppContext::with_platform(
                headless_text_system(),
                std::sync::Arc::new(hyprlayer_ui::art::Assets),
                gpui_platform::current_headless_renderer,
            );
            cx.allow_parking();
            cx.update(shell::init);
            let mut desktop = None;
            let io = io.clone();
            let window = cx
                .open_window(size(px(width), px(height)), |window, cx| {
                    let view = cx.new(|cx| Desktop::new(config, io, window, cx));
                    desktop = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("open headless window");
            cx.simulate_window_scale_factor_change(window.into(), 2.0);
            cx.run_until_parked();
            Self {
                cx,
                window,
                desktop: desktop.expect("desktop root"),
                _proxy: proxy,
            }
        }

        fn dump(&mut self) -> Value {
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            self.cx.run_until_parked();
            let desktop = self.desktop.clone();
            self.cx.read_entity(&desktop, |d, cx| d.dump(cx))
        }

        fn wait(&mut self, within: Duration, done: impl Fn(&Value) -> bool) -> Value {
            let deadline = Instant::now() + within;
            loop {
                let d = self.dump();
                if done(&d) {
                    return d;
                }
                assert!(Instant::now() < deadline, "capture wait timed out");
                std::thread::sleep(Duration::from_millis(50));
                self.cx.advance_clock(Duration::from_millis(50));
            }
        }

        fn click(&mut self, id: &str) {
            self.dump();
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                drive::press_id(window, id, MouseButton::Left, cx)
            });
            self.cx.run_until_parked();
        }

        fn key(&mut self, ks: &str) {
            let os = if cfg!(target_os = "macos") {
                gpui::OperatingSystem::Mac
            } else {
                gpui::OperatingSystem::Linux
            };
            let k = gpui::Keystroke::parse_with_os(ks, os).expect("keystroke");
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.dispatch_keystroke(k, cx)
            });
            self.cx.run_until_parked();
        }

        fn type_text(&mut self, text: &str) {
            for ch in text.chars() {
                let ks = gpui::Keystroke {
                    key: ch.to_string(),
                    key_char: Some(ch.to_string()),
                    ..Default::default()
                };
                let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                    window.dispatch_keystroke(ks, cx)
                });
                self.cx.run_until_parked();
            }
        }

        fn set_theme(&mut self, mode: ThemeMode) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&nav, |n, cx| {
                n.set_appearance(|a| a.set_theme(mode), cx);
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn save(&mut self, out: &Path, name: &str) {
            self.cx.advance_clock(Duration::from_millis(200));
            self.dump();
            let image = self
                .cx
                .capture_screenshot(self.window.into())
                .expect("render offscreen screenshot");
            save_png(&image, &out.join(format!("{name}.png")));
        }
    }

    pub fn run(io: &Io) {
        let mut sandbox = Sandbox::new();
        let (addr, official_broken) = io.handle().block_on(capture_stub());
        sandbox.set_env("HYPRLAYER_SKILLS_API_URL", format!("http://{addr}"));
        let repo = sandbox.fixture_repo("notes", &[("README.md", "# notes\n")]);
        let mut j = Journey::new("gpui_skills_capture", &sandbox);
        let server = io.handle().block_on(Server::start(&sandbox));
        let client = server.client();
        let project = io
            .handle()
            .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
        let mut s = HeadlessShell::open(io, &sandbox, 1440.0, 810.0);
        s.wait(SETTLE, |d| d["connection"]["state"] == "connected");
        let nav = s.cx.read_entity(&s.desktop, |d, _| d.navigation.clone());
        let p = project.clone();
        s.cx.update_entity(&nav, |n, cx| {
            n.open_workshop(Section::Skills, Some(p), cx);
        });
        s.wait(SETTLE, |d| painted(d, "skills-browse"));
        s.click("skills-browse");
        s.wait(SETTLE, |d| {
            view(d)["browse"]["rows"]
                .as_array()
                .is_some_and(|r| r.len() >= 10)
                && painted(d, "skills-sh-filter")
        });

        let out = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/e2e/skills-filters-captures");
        let verify_out =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/verify/filters");
        let select_all = if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        };

        s.set_theme(ThemeMode::Dark);
        s.save(&out, "A-Rest");

        s.click("skills-sh-filter");
        s.wait(SETTLE, |d| painted(d, "skills-sh-filter-menu"));
        s.save(&out, "A-Menu");

        s.click("skills-sh-filter-item:react");
        s.wait(SETTLE, |d| {
            view(d)["browse"]["filter"]["topic"] == "react"
                && view(d)["browse"]["rows"]
                    .as_array()
                    .is_some_and(|r| r.len() == 6)
        });
        s.save(&out, "A-Topic");

        s.set_theme(ThemeMode::Light);
        s.save(&out, "A-TopicLight");
        s.set_theme(ThemeMode::Dark);

        s.click("skills-sh-search");
        s.type_text("kubernetes");
        s.wait(SETTLE, |d| {
            view(d)["browse"]["emptyText"] == "No React skills match “kubernetes”"
                && !painted(d, "skills-sh-clear-filter")
                && !painted(d, "skills-sh-more")
        });
        s.save(&verify_out, "topic-none-dark");
        s.set_theme(ThemeMode::Light);
        s.save(&verify_out, "topic-none-light");
        s.set_theme(ThemeMode::Dark);

        s.click("skills-sh-search");
        s.key(select_all);
        s.key("backspace");

        official_broken.store(true, Ordering::SeqCst);
        s.click("skills-sh-filter");
        s.wait(SETTLE, |d| painted(d, "skills-sh-filter-item:official"));
        s.click("skills-sh-filter-item:official");
        s.wait(SETTLE, |d| {
            view(d)["browse"]["filter"]["kind"] == "official"
                && view(d)["browse"]["error"]["code"] == "skill_source_unreadable"
                && painted(d, "skills-sh-list-retry")
        });
        s.save(&verify_out, "official-error-dark");
        s.set_theme(ThemeMode::Light);
        s.save(&verify_out, "official-error-light");
        s.set_theme(ThemeMode::Dark);

        official_broken.store(false, Ordering::SeqCst);
        s.click("skills-sh-list-retry");
        s.wait(SETTLE, |d| {
            view(d)["browse"]["filter"]["kind"] == "official"
                && view(d)["browse"]["rows"]
                    .as_array()
                    .is_some_and(|r| r.len() == 200)
                && view(d)["browse"]["hasMore"] == true
        });
        s.save(&out, "A-Official");
        s.save(&verify_out, "official-results-dark");
        s.set_theme(ThemeMode::Light);
        s.save(&verify_out, "official-results-light");
        s.set_theme(ThemeMode::Dark);

        s.click("skills-sh-search");
        s.type_text("stripe-nope");
        s.wait(SETTLE, |d| {
            view(d)["browse"]["emptyText"] == "No official skills match “stripe-nope”"
                && !painted(d, "skills-sh-more")
                && !painted(d, "skills-sh-clear-filter")
        });
        s.save(&verify_out, "official-none-dark");
        s.set_theme(ThemeMode::Light);
        s.save(&verify_out, "official-none-light");
        s.set_theme(ThemeMode::Dark);

        s.click("skills-sh-search");
        s.key(select_all);
        s.type_text("deploy");
        s.click("skills-sh-filter");
        s.wait(SETTLE, |d| painted(d, "skills-sh-filter-owner"));
        s.click("skills-sh-filter-owner");
        s.type_text("vercel-labs");
        s.key("enter");
        s.wait(SETTLE, |d| {
            view(d)["browse"]["filter"]["owner"] == "vercel-labs"
                && view(d)["browse"]["rows"]
                    .as_array()
                    .is_some_and(|r| r.len() == 6)
        });
        s.save(&out, "A-Owner");

        s.click("skills-sh-search");
        s.key(select_all);
        s.type_text("kubernetes");
        s.wait(SETTLE, |d| {
            view(d)["browse"]["rows"]
                .as_array()
                .is_some_and(Vec::is_empty)
                && !painted(d, "skills-sh-clear-filter")
                && !painted(d, "skills-sh-more")
        });
        s.save(&out, "A-None");

        s.click("skills-sh-search");
        s.key(select_all);
        s.key("backspace");
        s.click("skills-sh-filter");
        s.wait(SETTLE, |d| painted(d, "skills-sh-filter-owner"));
        s.click("skills-sh-filter-owner");
        s.key(select_all);
        s.type_text("very-long-github-organization-name-here");
        s.key("enter");
        s.wait(SETTLE, |d| {
            view(d)["browse"]["filter"]["owner"] == "very-long-github-organization-name-here"
                && view(d)["browse"]["rows"]
                    .as_array()
                    .is_some_and(|r| r.len() == 1)
        });
        s.save(&out, "A-LongOwner");

        eprintln!(
            "saved skills-filters captures to {} and {}",
            out.display(),
            verify_out.display()
        );
    }
}
