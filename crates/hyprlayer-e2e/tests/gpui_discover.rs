//! The GPUI no-projects screen and Discover against the real server and a stub gh: FirstRunBlank's
//! version, chords and seams, Finish setup only while thoughts are unset, Open importing a picked
//! folder, then Discover's owners, filter, cloned marks, cache, Refresh, and a pick reaching the
//! Add project seam with the repo's URL. Needs `--features gpui`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hyprlayer_core::runtime::projects::ThoughtsSource;
use hyprlayer_desktop::features::tour::APP_VERSION;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::keymap;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_e2e::desktop::{Shell, mac, page, painted};
use hyprlayer_e2e::fake_gh::{self, FakeRepo, repo_calls, set_repos};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};

const SETTLE: Duration = Duration::from_secs(30);

fn first_run(d: &Value) -> &Value {
    &d["shell"]["dashboard"]["firstRun"]
}

fn discover(d: &Value) -> &Value {
    &d["shell"]["dashboard"]["discover"]
}

fn add(d: &Value) -> &Value {
    &d["shell"]["addProject"]
}

/// Escape closes the Add project dialog a seam opened.
fn shut_add(shell: &mut Shell) {
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "add-project") && add(d).is_null());
}

fn toast(d: &Value) -> &Value {
    &d["shell"]["toast"]["message"]
}

/// The listed rows as `owner/name`.
fn rows(d: &Value) -> Vec<String> {
    discover(d)["body"]["repos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["nameWithOwner"].as_str().map(str::to_string))
        .collect()
}

fn row<'a>(d: &'a Value, name: &str) -> &'a Value {
    discover(d)["body"]["repos"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["nameWithOwner"] == json!(name)))
        .unwrap_or(&Value::Null)
}

fn fetches(d: &Value) -> u64 {
    d["shell"]["dashboard"]["recents"]["fetches"]
        .as_u64()
        .unwrap_or(0)
}

/// Settled on a read that has landed: not fetching, `n` reads in.
fn read_landed(d: &Value, n: u64) -> bool {
    fetches(d) == n && discover(d)["fetching"] == json!(false)
}

/// RFC 3339 for `secs` after the epoch (Hinnant's `civil_from_days`).
fn rfc3339(secs: u64) -> String {
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (h, m, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}Z")
}

/// gh's newest-push-first list: three under acme, then jane and bob, ages one per unit.
fn repos(with_acme: bool) -> Vec<FakeRepo> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs();
    let ago = |secs: u64| Some(rfc3339(now - secs));
    let all = [
        FakeRepo {
            full_name: "acme/api",
            description: Some("Public API"),
            private: true,
            pushed_at: ago(2 * 86_400 + 600),
        },
        FakeRepo {
            full_name: "jane/thoughts",
            description: None,
            private: false,
            pushed_at: ago(5 * 3600 + 60),
        },
        FakeRepo {
            full_name: "acme/web",
            description: Some("Marketing site"),
            private: false,
            pushed_at: ago(21 * 86_400 + 600),
        },
        FakeRepo {
            full_name: "bob/cli",
            description: None,
            private: false,
            pushed_at: None,
        },
        FakeRepo {
            full_name: "acme/infra",
            description: Some("Terraform modules"),
            private: false,
            pushed_at: ago(40 * 86_400),
        },
    ];
    all.into_iter()
        .filter(|r| with_acme || !r.full_name.starts_with("acme/"))
        .collect()
}

/// `n` repos under one owner, more than the dialog shows at once.
fn many(n: usize) -> Vec<FakeRepo> {
    (1..=n)
        .map(|i| FakeRepo {
            full_name: format!("spread/repo-{i:02}").leak(),
            description: None,
            private: false,
            pushed_at: None,
        })
        .collect()
}

/// A command's default chord as the hint formats it.
fn hint_chord(id: &str) -> Option<String> {
    let cmd = keymap::command(id)?;
    keymap::effective_chord(cmd, &Default::default(), mac())
        .map(|c| keymap::format_chord(&c, mac()))
}

/// A fixture repo whose origin is a local bare repo at `remotes/<host>/<path>`, so nothing fetches
/// from the network while its URL still reads as that host's.
fn with_origin(sandbox: &Sandbox, name: &str, host_path: &str) -> PathBuf {
    let origin = sandbox.root.join("remotes").join(host_path);
    std::fs::create_dir_all(&origin).expect("create the origin");
    sandbox.git(&origin, &["init", "--bare", "--quiet"]);
    let repo = sandbox.fixture_repo(name, &[("README.md", "# fixture\n")]);
    sandbox.git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            &origin.display().to_string().replace('\\', "/"),
        ],
    );
    repo
}

/// Add project's recent-repos reads once none is in flight. Its cached query re-reads on a
/// reconnect or missed events, and gh logs those calls with Discover's.
fn add_reads(shell: &mut Shell) -> u64 {
    let deadline = Instant::now() + SETTLE;
    loop {
        let (started, settled) = shell.nav(|n, _, cx| {
            n.add_reads
                .as_ref()
                .map_or((0, true), |r| r.recents_reads(cx))
        });
        if settled || Instant::now() >= deadline {
            return started;
        }
        shell.wait(Duration::from_millis(100), |_| false);
    }
}

/// Reconnects plus missed-events gaps: each lets every cached query read once more.
fn links(shell: &mut Shell) -> u64 {
    shell.nav(|n, _, cx| {
        let c = n.connection.read(cx);
        c.live_generation().unwrap_or(0) + c.gaps()
    })
}

/// gh's repo reads since `base`, less those Add project's query started.
fn discover_reads(shell: &mut Shell, gh: &Path, (calls, add): (usize, u64)) -> usize {
    let add = add_reads(shell) - add;
    (repo_calls(gh) - calls).saturating_sub(add as usize)
}

fn owners(d: &Value) -> Value {
    discover(d)["owners"].clone()
}

fn reopen(shell: &mut Shell) -> (bool, Value) {
    shell.click("dashboard:discover");
    shell.wait(SETTLE, |d| !discover(d).is_null() && painted(d, "discover"))
}

/// Gone once its exit motion ends. The motion advances on drawn frames, and a test window draws
/// only when asked, so each poll draws one as the bridge's `ids` does.
fn closed(shell: &mut Shell) -> (bool, Value) {
    let deadline = Instant::now() + SETTLE;
    loop {
        shell.ask(json!({ "op": "ids" }));
        let (gone, d) = shell.wait(Duration::from_millis(100), |d| {
            discover(d).is_null() && !painted(d, "discover")
        });
        if gone || Instant::now() >= deadline {
            return (gone, d);
        }
    }
}

#[test]
fn gpui_discover() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.link_agent_bundle();
    let mut j = Journey::new("gpui_discover", &sandbox);
    let gh_state = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    // With claude missing, the server stops once the desktop's link drops; a stub keeps it up.
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::SESSION_LIFECYCLE);
    set_repos(&gh_state, &repos(true));
    // Upper case, as a hand-typed remote may be: the match ignores it.
    let api = with_origin(&sandbox, "api", "github.com/ACME/api.git");
    let web = with_origin(&sandbox, "web", "notgithub.com/acme/web.git");
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();

    j.step("with no projects and thoughts unset, Home is FirstRunBlank with Finish setup");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1280.0, 800.0);
    let (blank, d) = shell.wait(SETTLE, |d| {
        first_run(d)["finishSetup"] == json!(true) && painted(d, "firstrun:finish-setup")
    });
    j.guard(
        "the blank stands in for Home, with no greeting, search or graph under it",
        blank
            && painted(&d, "firstrun")
            && !painted(&d, "dashboard")
            && !painted(&d, "dashboard:hero-search")
            && d["shell"]["dashboard"]["home"].is_null(),
        json!({ "page": page(&d), "home": d["shell"]["dashboard"]["home"] }),
    );
    let f = first_run(&d).clone();
    j.guard(
        "the eyebrow names this build, and the hint shows project.open's and nav.settings' chords",
        f["version"] == json!(format!("Hyprlayer {APP_VERSION}"))
            && f["openChord"] == json!(hint_chord("project.open"))
            && f["settingsChord"] == json!(hint_chord("nav.settings"))
            && f["openChord"].is_string()
            && painted(&d, "firstrun:hint"),
        json!({ "chords": [f["openChord"].is_string(), f["settingsChord"].is_string()] }),
    );
    let offered: Vec<bool> = ["firstrun:open", "firstrun:clone", "firstrun:connect"]
        .iter()
        .map(|id| painted(&d, id))
        .collect();
    j.guard(
        "Open, Clone and Connect a server are offered",
        offered.iter().all(|p| *p),
        json!({ "painted": offered }),
    );
    shell.click("firstrun:finish-setup");
    let (wizard, d) = shell.wait(SETTLE, |d| {
        d["setup"]["done"].is_object() && d["setup"]["step"] == json!(2)
    });
    j.guard(
        "Finish setup opens setup at its first step",
        wizard && painted(&d, "setup-exit"),
        json!({ "step": d["setup"]["step"] }),
    );
    shell.click("setup-exit");
    shell.wait(SETTLE, |d| d["setup"].is_null() && painted(d, "firstrun"));
    shell.click("firstrun:clone");
    let (opened, d) = shell.wait(SETTLE, |d| add(d)["mode"] == json!("clone"));
    j.guard(
        "Clone opens Add project in clone mode, with no URL",
        opened && add(&d)["url"] == json!(""),
        json!({ "mode": add(&d)["mode"], "url": add(&d)["url"] }),
    );
    shut_add(&mut shell);
    shell.click("firstrun:connect");
    let d = shell.dump();
    j.guard(
        "Connect a server opens Settings",
        page(&d) == "settings",
        json!({ "page": page(&d) }),
    );
    shell.nav(|n, _, cx| n.go(Route::Home, cx));

    j.step("once thoughts and CLIs are set up, Home lists only Lead, then Finish setup goes");
    io.handle().block_on(async {
        let probe = j
            .call(&client, Request::ProbeDefaultThoughts {})
            .await
            .expect("probe_default_thoughts");
        j.call(
            &client,
            Request::InitThoughtsRepo {
                user: "e2e".into(),
                source: ThoughtsSource::Create {
                    path: text(&probe, "/default_path"),
                },
            },
        )
        .await
        .expect("init_thoughts_repo");
        client
            .update_agent_bundle()
            .await
            .expect("link agent bundle");
    });
    let (lead_only, d_lead) = shell.wait(SETTLE, |d| {
        first_run(d)["finishSetup"] == json!(true)
            && first_run(d)["setupSteps"] == json!(["Lead Engineer"])
            && painted(d, "firstrun:finish-setup")
    });
    j.guard(
        "missing optional agents beside Claude never count, and only Lead Engineer is left",
        lead_only && painted(&d_lead, "firstrun"),
        json!({ "setupSteps": first_run(&d_lead)["setupSteps"] }),
    );
    io.handle().block_on(async {
        let mut settings = client.get_app_settings().await.expect("get settings");
        settings
            .agent_control
            .lead
            .get_or_insert_with(Default::default)
            .harness = Some(hyprlayer_core::Harness::Claude);
        client
            .set_app_settings(settings)
            .await
            .expect("set lead harness");
    });
    let (gone, d) = shell.wait(SETTLE, |d| {
        first_run(d)["finishSetup"] == json!(false)
            && first_run(d)["setupSteps"] == json!([])
            && painted(d, "firstrun")
    });
    j.guard(
        "no Finish setup, and still no Home",
        gone && !painted(&d, "firstrun:finish-setup") && !painted(&d, "dashboard"),
        json!({
            "finishSetup": first_run(&d)["finishSetup"],
            "setupSteps": first_run(&d)["setupSteps"],
        }),
    );

    j.step("Open a project imports the picked folder, and Home replaces the blank");
    shell.click("firstrun:open");
    let (prompted, _) = shell.wait(SETTLE, |d| {
        add(d)["mode"] == json!("disk") && painted(d, "add-path")
    });
    let picked = sandbox.as_given(&api);
    j.alias(picked.display().to_string(), "$API");
    shell.fill("add-path", &picked.display().to_string());
    shell.wait(SETTLE, |d| add(d)["primary"]["enabled"] == json!(true));
    shell.click("add-next");
    shell.wait(SETTLE, |d| {
        add(d)["phase"] == json!("thoughts") && add(d)["primary"]["enabled"] == json!(true)
    });
    shell.click("add-submit");
    let (opened, d) = shell.wait(SETTLE, |d| page(d) == "board");
    let project = d["shell"]["route"]["project"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.alias(&project, "$API");
    j.guard(
        "Add project opens on disk, and the folder it's given opens as the project",
        prompted && opened && Path::new(&project).ends_with("api"),
        json!({ "prompted": prompted, "page": page(&d), "project": project }),
    );
    io.handle().block_on(async {
        j.call(
            &client,
            Request::ImportProject {
                path: sandbox.as_given(&web).display().to_string(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: None,
                bootstrap_user: None,
            },
        )
        .await
        .expect("import_project");
    });
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let (home, d) = shell.wait(SETTLE, |d| {
        painted(d, "dashboard:discover")
            && d["shell"]["dashboard"]["home"]["pills"]["projects"] == json!(2)
    });
    j.guard(
        "Home is back, with both projects and no blank",
        home && first_run(&d).is_null() && !painted(&d, "firstrun"),
        json!({ "firstRun": first_run(&d), "projects": d["shell"]["dashboard"]["home"]["pills"]["projects"] }),
    );

    j.step("Discover lists gh's repos by owner and marks the one a project already has");
    // Add project's recent repos read gh too; Discover's reads count from here.
    let added = add_reads(&mut shell);
    let base = (repo_calls(&gh_state), added);
    shell.click("dashboard:discover");
    let (listed, d) = shell.wait(SETTLE, |d| read_landed(d, 1) && !rows(d).is_empty());
    let gh_reads = discover_reads(&mut shell, &gh_state, base);
    j.guard(
        "one gh read lists every repo in gh's order",
        listed
            && gh_reads == 1
            && rows(&d)
                == [
                    "acme/api",
                    "jane/thoughts",
                    "acme/web",
                    "bob/cli",
                    "acme/infra",
                ]
            && rows(&d)
                .iter()
                .all(|r| painted(&d, &format!("discover:repo:{r}"))),
        json!({ "ghReads": gh_reads, "rows": rows(&d) }),
    );
    j.guard(
        "owners count their repos, most first, a tie in first-seen order, under All",
        owners(&d)
            == json!([
                { "name": "acme", "count": 3 },
                { "name": "jane", "count": 1 },
                { "name": "bob", "count": 1 },
            ])
            && discover(&d)["total"] == json!(5)
            && discover(&d)["owner"].is_null()
            && painted(&d, "discover:owner:-all")
            && painted(&d, "discover:owner:acme"),
        json!({ "owners": owners(&d), "total": discover(&d)["total"], "owner": discover(&d)["owner"] }),
    );
    let marks: Vec<Value> = rows(&d)
        .iter()
        .map(|r| json!([r, row(&d, r)["cloned"]]))
        .collect();
    j.guard(
        "acme/api is cloned by an upper-case origin; a notgithub.com origin marks nothing",
        row(&d, "acme/api")["cloned"] == json!(true)
            && rows(&d)
                .iter()
                .filter(|r| *r != "acme/api")
                .all(|r| row(&d, r)["cloned"] == json!(false))
            && discover(&d)["scoped"] == json!(5)
            && discover(&d)["cloned"] == json!(1)
            && painted(&d, "discover:cloned"),
        json!({ "marks": marks, "scoped": discover(&d)["scoped"], "cloned": discover(&d)["cloned"] }),
    );
    let ages: Vec<&str> = rows(&d)
        .iter()
        .map(|r| row(&d, r)["age"].as_str().unwrap_or("?"))
        .collect();
    j.guard(
        "rows carry the compact push age, blank without one, and mark the private repo",
        ages == ["2d", "5h", "3w", "", "1mo"]
            && row(&d, "acme/api")["private"] == json!(true)
            && row(&d, "acme/web")["private"] == json!(false),
        json!({ "agesMatch": ages == ["2d", "5h", "3w", "", "1mo"], "private": row(&d, "acme/api")["private"] }),
    );
    shell.hover("discover:repo:acme/web");
    let d = shell.dump();
    let swapped = |r: &str| {
        (
            painted(&d, &format!("discover:repo:{r}:clone")),
            painted(&d, &format!("discover:repo:{r}:age")),
        )
    };
    j.guard(
        "hovering a row swaps its age for Clone…, and only that row's",
        swapped("acme/web") == (true, false) && swapped("acme/infra") == (false, true),
        json!({ "hovered": swapped("acme/web"), "other": swapped("acme/infra") }),
    );

    j.step("an owner scopes the list and the filter narrows it within the owner");
    shell.click("discover:owner:acme");
    let d = shell.dump();
    j.guard(
        "acme alone, its count in the footer and its cloned mark",
        rows(&d) == ["acme/api", "acme/web", "acme/infra"]
            && discover(&d)["owner"] == json!("acme")
            && discover(&d)["scoped"] == json!(3)
            && discover(&d)["cloned"] == json!(1),
        json!({ "rows": rows(&d), "scoped": discover(&d)["scoped"] }),
    );
    shell.fill("discover:filter", "WEB");
    let d = shell.dump();
    j.guard(
        "the filter ignores case and the footer still counts the owner's repos",
        rows(&d) == ["acme/web"] && discover(&d)["scoped"] == json!(3),
        json!({ "rows": rows(&d), "scoped": discover(&d)["scoped"] }),
    );
    shell.fill("discover:filter", "terraform");
    let d = shell.dump();
    j.guard(
        "the filter reads descriptions too",
        rows(&d) == ["acme/infra"],
        json!({ "rows": rows(&d) }),
    );
    shell.fill("discover:filter", "   ");
    let d = shell.dump();
    j.guard(
        "a blank filter filters nothing",
        rows(&d) == ["acme/api", "acme/web", "acme/infra"],
        json!({ "rows": rows(&d) }),
    );
    shell.fill("discover:filter", "thoughts");
    let d = shell.dump();
    j.guard(
        "a repo outside the owner never matches, and the empty result says so",
        rows(&d).is_empty()
            && discover(&d)["body"] == json!({ "kind": "noMatch", "filter": "thoughts" })
            && painted(&d, "discover:no-match"),
        json!({ "body": discover(&d)["body"] }),
    );

    j.step("a cloned row can't be picked; another hands its URL to Add project and closes");
    shell.fill("discover:filter", "");
    // Clicks hit the last painted bounds: a stale frame puts acme/web over the backdrop.
    shell.wait(SETTLE, |d| {
        ["acme/api", "acme/web"]
            .iter()
            .all(|r| painted(d, &format!("discover:repo:{r}")))
    });
    let before = toast(&shell.dump()).clone();
    shell.click("discover:repo:acme/api");
    let d = shell.dump();
    j.guard(
        "the cloned row does nothing and the dialog stays",
        !discover(&d).is_null() && toast(&d) == &before,
        json!({ "open": !discover(&d).is_null(), "toast": toast(&d) }),
    );
    shell.click("discover:repo:acme/web");
    let (gone, _) = closed(&mut shell);
    let (added, d) = shell.wait(SETTLE, |d| add(d)["mode"] == json!("clone"));
    j.guard(
        "the pick opens Add project in clone mode with the repo's URL, and Discover closes",
        gone && added && add(&d)["url"] == json!("https://github.com/acme/web"),
        json!({ "url": add(&d)["url"], "open": !gone }),
    );
    shut_add(&mut shell);

    j.step("reopened, Discover starts over from the cache; Refresh reads gh again");
    let (open, d) = reopen(&mut shell);
    let gh_reads = discover_reads(&mut shell, &gh_state, base);
    j.guard(
        "All and no filter, from the cache: gh isn't asked again",
        open && discover(&d)["owner"].is_null()
            && rows(&d).len() == 5
            && gh_reads == 1
            && fetches(&d) == 1,
        json!({ "owner": discover(&d)["owner"], "rows": rows(&d).len(), "ghReads": gh_reads }),
    );
    let synced = discover(&d)["sync"]
        .as_str()
        .is_some_and(|s| s.starts_with("Synced ") && s.ends_with(" ago") || s == "Synced just now");
    j.guard(
        "the rail reads when it last synced",
        synced && painted(&d, "discover:refresh"),
        json!({ "synced": synced }),
    );
    shell.click("discover:owner:acme");
    set_repos(&gh_state, &repos(false));
    shell.click("discover:refresh");
    let (read, d) = shell.wait(SETTLE, |d| read_landed(d, 2));
    let gh_reads = discover_reads(&mut shell, &gh_state, base);
    j.guard(
        "a refresh without acme falls back to All",
        read && gh_reads == 2
            && discover(&d)["owner"].is_null()
            && rows(&d) == ["jane/thoughts", "bob/cli"],
        json!({ "ghReads": gh_reads, "owner": discover(&d)["owner"], "rows": rows(&d) }),
    );
    set_repos(&gh_state, &repos(true));
    shell.click("discover:refresh");
    let (read, d) = shell.wait(SETTLE, |d| read_landed(d, 3));
    j.guard(
        "acme coming back doesn't bring its selection back",
        read && discover(&d)["owner"].is_null() && rows(&d).len() == 5,
        json!({ "owner": discover(&d)["owner"], "rows": rows(&d).len() }),
    );
    let within = discover(&shell.dump())["focusWithin"] == json!(true);
    shell.key("escape");
    let (gone, _) = closed(&mut shell);
    j.guard(
        "after clicks off the filter focus stays in the dialog, and Escape closes it",
        within && gone,
        json!({ "focusWithin": within, "open": !gone }),
    );

    j.step("when gh lists nothing, Discover says how to sign in and Refresh stays, after waiting out a lost server");
    set_repos(&gh_state, &[]);
    let (add_before, links_before) = (add_reads(&mut shell), links(&mut shell));
    reopen(&mut shell);
    shell.link().cut(true);
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    shell.click("discover:refresh");
    let (waits, d) = shell.wait(SETTLE, |d| {
        d["shell"]["dashboard"]["recents"]["waiting"] == json!(true)
    });
    j.guard(
        "with the server gone, Refresh waits for it with its spinner and keeps the cached rows",
        lost && waits && discover(&d)["fetching"] == json!(true) && rows(&d).len() == 5,
        json!({ "lost": lost, "waiting": waits, "fetching": discover(&d)["fetching"] }),
    );
    shell.link().cut(false);
    let (back, _) = shell.wait(Duration::from_secs(60), |d| {
        d["connection"]["state"] == "connected"
    });
    let (read, d) = shell.wait(SETTLE, |d| read_landed(d, 4));
    j.guard(
        "back on the server, the waiting read lands: the signed-out note, a zero count and Refresh",
        back && read
            && discover(&d)["body"] == json!({ "kind": "empty" })
            && painted(&d, "discover:empty")
            && painted(&d, "discover:refresh")
            && discover(&d)["scoped"] == json!(0)
            && !painted(&d, "discover:cloned"),
        json!({ "body": discover(&d)["body"], "scoped": discover(&d)["scoped"] }),
    );
    let (add_after, links_after) = (add_reads(&mut shell), links(&mut shell));
    let extra = (add_after - add_before).saturating_sub(links_after - links_before);
    j.guard(
        "Add project's recent repos re-read at most once per reconnect or gap",
        links_after > links_before && extra == 0,
        json!({ "reconnected": links_after > links_before, "extraReads": extra }),
    );
    shell.click("discover:close");
    let (gone, _) = closed(&mut shell);
    j.guard("the close button closes it", gone, json!({ "open": !gone }));

    j.step("forty repos scroll in the list, under a fixed header, rail and footer");
    set_repos(&gh_state, &many(40));
    reopen(&mut shell);
    let (read, d) = shell.wait(SETTLE, |d| read_landed(d, 5));
    let (first, last) = (
        "discover:repo:spread/repo-01",
        "discover:repo:spread/repo-40",
    );
    let fixed = |d: &Value| {
        [
            "discover:filter",
            "discover:refresh",
            "discover:count",
            "discover:title",
        ]
        .map(|id| painted(d, id))
    };
    j.guard(
        "reopened after an empty list, all forty are read without Refresh; the first row and the chrome paint, the last sits below the fold",
        read && rows(&d).len() == 40
            && painted(&d, first)
            && !painted(&d, last)
            && fixed(&d).iter().all(|p| *p),
        json!({ "rows": rows(&d).len(), "first": painted(&d, first), "last": painted(&d, last), "chrome": fixed(&d) }),
    );
    let at = shell.bounds_of(first).map(|b| b.center());
    if let Some(at) = at {
        shell.scroll(at, -60.0);
    }
    let d = shell.dump();
    j.guard(
        "the wheel brings the last row in and the first out, and the chrome stays",
        painted(&d, last) && !painted(&d, first) && fixed(&d).iter().all(|p| *p),
        json!({ "first": painted(&d, first), "last": painted(&d, last), "chrome": fixed(&d) }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
