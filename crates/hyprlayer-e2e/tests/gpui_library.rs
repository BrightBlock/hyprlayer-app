//! `library_mail`'s mailboxes through the GPUI Library page: the empty shelf, every box's count,
//! a type and a status box, the filter popover, search, the row menu's read toggle, the project
//! scope, and `nav.projectDocs`. Needs `--features gpui`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_core::index::indexer::{SortKey, ThoughtQuery};
use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);

/// (file under `shared/`, frontmatter body, which project): the seed docs are rewritten too.
const DOCS: [(&str, &str, &str); 6] = [
    (
        "plans/alpha-plan.md",
        "title: Alpha plan\ntype: plan\nstatus: draft\nticket: POR-1\nauthor: demo",
        "demo",
    ),
    (
        "plans/shipped-plan.md",
        "title: Shipped plan\ntype: plan\nstatus: implemented",
        "demo",
    ),
    (
        "research/audit.md",
        "title: Audit\ntype: research\nstatus: active",
        "demo",
    ),
    (
        "handoffs/paused.md",
        "title: Paused\ntype: handoff\nstatus: active",
        "demo",
    ),
    (
        "notes/old-note.md",
        "title: Old note\ntype: note\nstatus: archived",
        "demo",
    ),
    (
        "prs/pr-one.md",
        "title: PR one\ntype: pr\nstatus: implemented\nauthor: sam",
        "other",
    ),
];

fn library(dump: &Value) -> &Value {
    &dump["shell"]["library"]
}

fn rows(dump: &Value) -> Vec<String> {
    library(dump)["list"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["title"].as_str().map(str::to_string))
        .collect()
}

fn row<'a>(dump: &'a Value, id: &str) -> &'a Value {
    library(dump)["list"]["rows"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["id"].as_str() == Some(id)))
        .unwrap_or(&Value::Null)
}

fn sorted(mut titles: Vec<String>) -> Vec<String> {
    titles.sort();
    titles
}

fn titles(names: &[&str]) -> Vec<String> {
    sorted(names.iter().map(|s| s.to_string()).collect())
}

/// The list matches `want` once the box or filter it reads has settled.
fn lists(dump: &Value, want: &[&str]) -> bool {
    sorted(rows(dump)) == titles(want)
        && library(dump)["list"]["total"].as_u64() == Some(want.len() as u64)
}

fn counts(dump: &Value) -> Value {
    library(dump)["counts"].clone()
}

async fn create_seed(j: &mut Journey, client: &RpcClient, project: &str, title: &str) -> String {
    let created = j
        .call(
            client,
            Request::CreateDoc {
                input: CreateDocumentRequest {
                    project_repo_path: Some(project.to_string()),
                    scope: "shared".into(),
                    doc_type: "note".into(),
                    title: title.into(),
                    date: "2026-01-01".into(),
                    ticket: None,
                    tags: vec![],
                },
            },
        )
        .await
        .expect("create_doc");
    text(&created, "/id")
}

async fn resolve(j: &mut Journey, client: &RpcClient, id: &str) -> PathBuf {
    let resolved = j
        .call(client, Request::ResolveDocPath { id: id.to_string() })
        .await
        .expect("resolve_doc_path");
    PathBuf::from(text(&resolved, ""))
}

fn write(path: &Path, frontmatter: &str) {
    std::fs::create_dir_all(path.parent().expect("a doc's dir")).expect("make the type dir");
    std::fs::write(path, format!("---\n{frontmatter}\n---\n\nSeeded body.\n"))
        .unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// Polls off the transcript until the server counts `want` unread docs.
async fn await_unread(client: &RpcClient, want: u32) -> bool {
    let deadline = tokio::time::Instant::now() + SETTLE;
    loop {
        let query = ThoughtQuery {
            limit: Some(100),
            ..ThoughtQuery::default()
        };
        if client
            .query_docs(query)
            .await
            .is_ok_and(|r| r.unread == want)
        {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Polls off the transcript until every title is indexed; their ids by title.
async fn await_titles(client: &RpcClient, want: &[&str]) -> Option<Vec<(String, String)>> {
    let deadline = tokio::time::Instant::now() + SETTLE;
    loop {
        let query = ThoughtQuery {
            sort: SortKey::Title,
            limit: Some(100),
            ..ThoughtQuery::default()
        };
        if let Ok(result) = client.query_docs(query).await {
            let found: Vec<(String, String)> = result
                .items
                .iter()
                .filter_map(|d| d.fm.title.clone().map(|t| (t, d.id.clone())))
                .filter(|(t, _)| want.contains(&t.as_str()))
                .collect();
            if found.len() == want.len() {
                return Some(found);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[test]
fn gpui_library() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_library", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let other_repo = sandbox.fixture_repo("other", &[("README.md", "# other\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let other = io.handle().block_on(async {
        let imported = j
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
        text(&imported, "/path")
    });
    let thoughts_of = |path: &str| {
        io.handle()
            .block_on(client.get_bootstrap())
            .ok()
            .and_then(|b| b.projects.into_iter().find(|p| p.path == path))
            .and_then(|p| p.thoughts_project)
            .expect("the project's thoughts name")
    };
    let (demo_name, other_name) = (thoughts_of(&project), thoughts_of(&other));
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 1200.0);

    j.step("an empty library shows the empty shelf");
    shell.wait(SETTLE, |d| painted(d, "rail-library"));
    shell.click("rail-library");
    let (blank, d) = shell.wait(SETTLE, |d| painted(d, "library-blank"));
    j.guard(
        "with no docs the page is the blank state, its New thought action shown",
        blank && painted(&d, "library-blank-new") && !painted(&d, "library-nav"),
        json!({ "route": d["shell"]["route"], "blank": library(&d)["blank"] }),
    );

    j.step("at 1180 wide and the largest text the empty shelf still shows all it says");
    let shelf = [
        "library-blank-title",
        "library-blank-new",
        "library-blank:/research_codebase",
        "library-blank:/create_plan",
    ];
    let sizes = |shell: &mut Shell| shelf.map(|id| shell.bounds_of(id).map(|b| b.size));
    let normal = sizes(&mut shell);
    shell.resize(1180.0, 1200.0);
    for _ in 0..4 {
        shell.chord("view.zoomIn");
    }
    let largest = sizes(&mut shell);
    shell.chord("view.zoomReset");
    shell.resize(1400.0, 1200.0);
    let zoomed = (normal[1].zip(largest[1])).map_or(f32::MAX, |(n, l)| l.width / n.width);
    let cut: Vec<&str> = shelf
        .iter()
        .zip(normal.iter().zip(&largest))
        .skip(1)
        .filter(|(_, sizes)| match sizes {
            (Some(normal), Some(largest)) => {
                let whole = zoomed * 0.98;
                largest.width < normal.width * whole || largest.height < normal.height * whole
            }
            _ => true,
        })
        .map(|(id, _)| *id)
        .collect();
    j.guard(
        "its title is there and none of its buttons is cut off",
        largest[0].is_some() && cut.is_empty(),
        json!({ "cut": cut }),
    );

    j.step("seeded docs replace the blank state with the boxes");
    let ids = io.handle().block_on(async {
        let demo_seed = create_seed(&mut j, &client, &project, "Demo seed").await;
        let other_seed = create_seed(&mut j, &client, &other, "Other seed").await;
        let demo_path = resolve(&mut j, &client, &demo_seed).await;
        let other_path = resolve(&mut j, &client, &other_seed).await;
        let shared = |p: &Path| {
            p.ancestors()
                .nth(2)
                .expect("<shared>/<type>/<file>")
                .to_path_buf()
        };
        let (demo_shared, other_shared) = (shared(&demo_path), shared(&other_path));
        let write_all = || {
            write(
                &demo_path,
                "title: Demo seed\ntype: note\nstatus: draft\nauthor: demo",
            );
            write(
                &other_path,
                "title: Other seed\ntype: note\nstatus: active\nauthor: sam",
            );
            DOCS.iter().for_each(|(file, fm, which)| {
                let root = if *which == "demo" {
                    &demo_shared
                } else {
                    &other_shared
                };
                write(&root.join(file), fm);
            });
        };
        write_all();
        let ids = await_titles(
            &client,
            &[
                "Demo seed",
                "Other seed",
                "Alpha plan",
                "Shipped plan",
                "Audit",
                "Paused",
                "Old note",
                "PR one",
            ],
        )
        .await
        .expect("every seeded doc is indexed");
        // A root's first scan stamps its read baseline after the docs it found, so rewrite past it.
        tokio::time::sleep(Duration::from_millis(20)).await;
        write_all();
        assert!(
            await_unread(&client, ids.len() as u32).await,
            "every seeded doc reads as new"
        );
        let audit = ids
            .iter()
            .find(|(t, _)| t == "Audit")
            .expect("audit")
            .1
            .clone();
        j.call(&client, Request::MarkDocRead { id: audit })
            .await
            .expect("mark_doc_read");
        ids
    });
    for (title, id) in &ids {
        j.alias(id, format!("${}", title.to_uppercase().replace(' ', "_")));
    }
    let id_of = |title: &str| {
        ids.iter()
            .find(|(t, _)| t == title)
            .map(|(_, id)| id.clone())
            .expect("a seeded title")
    };
    let everything = [
        "Demo seed",
        "Other seed",
        "Alpha plan",
        "Shipped plan",
        "Audit",
        "Paused",
        "Old note",
        "PR one",
    ];
    let all_counts = json!({
        "all": 8, "new": 7, "drafts": 2,
        "plan": 2, "research": 1, "handoff": 1, "note": 3, "pr": 1,
        "implemented": 2, "archived": 1,
    });
    let (frame, d) = shell.wait(SETTLE, |d| lists(d, &everything) && counts(d) == all_counts);
    j.guard(
        "All thoughts lists all eight, and each box counts the list it opens",
        frame
            && painted(&d, "library-nav")
            && painted(&d, "library-box:all")
            && !painted(&d, "library-blank"),
        json!({ "counts": counts(&d), "rows": sorted(rows(&d)) }),
    );
    j.guard(
        "the header reads All thoughts with the spread and the new count, and nothing is selected",
        library(&d)["list"]["title"] == json!("All thoughts")
            && library(&d)["list"]["subtitle"] == json!("8 across 2 projects · 7 new")
            && painted(&d, "library-empty"),
        json!({ "title": library(&d)["list"]["title"], "subtitle": library(&d)["list"]["subtitle"] }),
    );
    j.guard(
        "the breadcrumb is Library › All thoughts",
        library(&d)["breadcrumb"]
            == json!({ "back": null, "segments": ["Library", "All thoughts"] }),
        json!({ "breadcrumb": library(&d)["breadcrumb"] }),
    );

    j.step("a type box lists only its type");
    shell.click("library-box:plan");
    let (plans, d) = shell.wait(SETTLE, |d| lists(d, &["Alpha plan", "Shipped plan"]));
    j.guard(
        "Plans lists the two plans under its own title",
        plans
            && library(&d)["box"] == json!("plan")
            && library(&d)["list"]["title"] == json!("Plans")
            && library(&d)["breadcrumb"]["segments"] == json!(["Library", "Plans"]),
        json!({ "rows": sorted(rows(&d)), "box": library(&d)["box"] }),
    );

    j.step("a status box lists only its status");
    shell.click("library-box:implemented");
    let (shipped, d) = shell.wait(SETTLE, |d| lists(d, &["Shipped plan", "PR one"]));
    j.guard(
        "Implemented lists the implemented plan and PR",
        shipped && library(&d)["list"]["title"] == json!("Implemented"),
        json!({ "rows": sorted(rows(&d)) }),
    );

    j.step("the filter popover narrows the list and the counts");
    shell.click("library-box:all");
    shell.wait(SETTLE, |d| lists(d, &everything));
    shell.click("library-filter");
    let (open, d) = shell.wait(SETTLE, |d| painted(d, "library-filters"));
    j.guard(
        "Filter opens the popover with type, status, scope, author and tag",
        open && [
            "library-filter-type",
            "library-filter-status",
            "library-filter-scope",
            "library-filter-author",
            "library-filter-tag",
            "library-filters-clear",
        ]
        .iter()
        .all(|id| painted(&d, id)),
        json!({}),
    );
    shell.click("library-filter-author");
    shell.wait(SETTLE, |d| painted(d, "library-filter-author:sam"));
    shell.click("library-filter-author:sam");
    let (by_sam, d) = shell.wait(SETTLE, |d| {
        lists(d, &["Other seed", "PR one"]) && counts(d)["all"] == json!(2)
    });
    j.guard(
        "author sam keeps sam's two docs, and the nav's counts follow the filter",
        by_sam && library(&d)["filters"]["author"] == json!("sam"),
        json!({ "rows": sorted(rows(&d)), "counts": counts(&d), "filters": library(&d)["filters"] }),
    );
    shell.click("library-filters-clear");
    let (cleared, d) = shell.wait(SETTLE, |d| lists(d, &everything) && counts(d) == all_counts);
    j.guard(
        "Clear filters brings every doc back",
        cleared && library(&d)["filters"]["author"].is_null(),
        json!({ "filters": library(&d)["filters"] }),
    );
    shell.key("escape");

    j.step("search narrows by text");
    shell.fill("library-search", "audit");
    let (found, d) = shell.wait(SETTLE, |d| lists(d, &["Audit"]));
    j.guard(
        "typing audit lists the audit alone",
        found && library(&d)["q"] == json!("audit"),
        json!({ "rows": rows(&d), "q": library(&d)["q"] }),
    );
    shell.fill("library-search", "");
    shell.wait(SETTLE, |d| lists(d, &everything));

    j.step("the row menu marks a doc read, then unread");
    let alpha = id_of("Alpha plan");
    let alpha_row = format!("library-row:{alpha}");
    let menu = shell.right_click(&alpha_row);
    let (shown, d) = shell.wait(SETTLE, |d| painted(d, "library-menu:read"));
    j.guard(
        "right-clicking an unread row offers Mark as read",
        menu && shown && library(&d)["menu"] == json!({ "id": alpha, "unread": true }),
        json!({ "menu": library(&d)["menu"] }),
    );
    shell.click("library-menu:read");
    let (read, d) = shell.wait(SETTLE, |d| {
        row(d, &alpha)["unread"] == json!(false) && counts(d)["new"] == json!(6)
    });
    let server_read = io
        .handle()
        .block_on(client.query_docs(ThoughtQuery {
            unread_only: true,
            ..ThoughtQuery::default()
        }))
        .map(|r| r.items.iter().all(|i| i.id != alpha))
        .unwrap_or(false);
    j.guard(
        "the row reads as read, New drops to 6, and the server agrees",
        read && server_read && library(&d)["menu"].is_null(),
        json!({ "unread": row(&d, &alpha)["unread"], "new": counts(&d)["new"] }),
    );
    shell.right_click(&alpha_row);
    shell.wait(SETTLE, |d| painted(d, "library-menu:read"));
    let d = shell.dump();
    let offers_unread = library(&d)["menu"]["unread"] == json!(false);
    shell.click("library-menu:read");
    let (unread, d) = shell.wait(SETTLE, |d| {
        row(d, &alpha)["unread"] == json!(true) && counts(d)["new"] == json!(7)
    });
    j.guard(
        "a read row offers Mark as unread, which brings New back to 7",
        offers_unread && unread,
        json!({ "unread": row(&d, &alpha)["unread"], "new": counts(&d)["new"] }),
    );

    j.step("the project scope narrows the list and the counts");
    shell.click("library-scope");
    let picker_row = format!("library-picker:{demo_name}");
    let (picker, d) = shell.wait(SETTLE, |d| {
        painted(d, "library-picker") && painted(d, &picker_row)
    });
    j.guard(
        "the scope button opens the picker with All projects and both projects",
        picker
            && painted(&d, "library-picker:all")
            && painted(&d, &format!("library-picker:{other_name}")),
        json!({ "picker": library(&d)["picker"] }),
    );
    shell.click(&picker_row);
    let demo_counts = json!({
        "all": 6, "new": 5, "drafts": 2,
        "plan": 2, "research": 1, "handoff": 1, "note": 2, "pr": 0,
        "implemented": 1, "archived": 1,
    });
    let demo_docs = [
        "Demo seed",
        "Alpha plan",
        "Shipped plan",
        "Audit",
        "Paused",
        "Old note",
    ];
    let (scoped, d) = shell.wait(SETTLE, |d| lists(d, &demo_docs) && counts(d) == demo_counts);
    j.guard(
        "scoping to demo lists its six docs and counts only them",
        scoped && library(&d)["scope"] == json!(demo_name) && !painted(&d, "library-picker"),
        json!({ "scope": library(&d)["scope"], "counts": counts(&d) }),
    );
    shell.click(&format!("library-project:{other_name}"));
    let (other_scoped, d) = shell.wait(SETTLE, |d| lists(d, &["Other seed", "PR one"]));
    j.guard(
        "the nav's project row scopes to the other project",
        other_scoped && library(&d)["scope"] == json!(other_name),
        json!({ "scope": library(&d)["scope"] }),
    );

    j.step("nav.projectDocs opens the shown project's docs");
    let project_row = format!("projects:{project}");
    shell.click(&project_row);
    shell.wait(SETTLE, |d| d["shell"]["route"]["page"] == json!("board"));
    let (_, handled) = shell.chord("nav.projectDocs");
    let (opened, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("library") && lists(d, &demo_docs)
    });
    j.guard(
        "the chord opens the Library scoped to demo, with a crumb back to it",
        handled
            && opened
            && library(&d)["scope"] == json!(demo_name)
            && library(&d)["breadcrumb"]["back"]["path"] == json!(project)
            && library(&d)["breadcrumb"]["segments"] == json!(["Library", "All thoughts"]),
        json!({ "breadcrumb": library(&d)["breadcrumb"] }),
    );

    j.step("the title bar carries the Library's crumb, with the open doc at its end");
    let bar = |d: &Value| {
        json!({
            "back": painted(d, "breadcrumb-back"),
            "library": painted(d, "breadcrumb-library"),
            "box": painted(d, "breadcrumb-box"),
            "doc": painted(d, "breadcrumb-doc"),
        })
    };
    shell.click(&alpha_row);
    let (crumbed, d) = shell.wait(SETTLE, |d| painted(d, "breadcrumb-doc"));
    j.guard(
        "it paints the project, Library, the box and the doc, as `Root.tsx` lays them out",
        crumbed
            && painted(&d, "breadcrumb-back")
            && painted(&d, "breadcrumb-library")
            && painted(&d, "breadcrumb-box")
            && library(&d)["breadcrumb"]["segments"]
                == json!(["Library", "All thoughts", "Alpha plan"]),
        json!({ "bar": bar(&d), "segments": library(&d)["breadcrumb"]["segments"] }),
    );
    shell.click("breadcrumb-box");
    let (cleared, d) = shell.wait(SETTLE, |d| library(d)["selected"].is_null());
    j.guard(
        "the box crumb drops the open doc",
        cleared && painted(&d, "breadcrumb-box") && !painted(&d, "breadcrumb-doc"),
        json!({ "selected": library(&d)["selected"], "bar": bar(&d) }),
    );

    j.step("a narrow window gives the Library's nav a drawer");
    shell.resize(880.0, 1200.0);
    let (narrow, d) = shell.wait(SETTLE, |d| d["shell"]["narrow"] == json!(true));
    let docked = painted(&d, "library-nav");
    // `listWidth={narrow ? SIDE_PANEL_MIN : listWidth}`, and no separator in the overlay layout.
    let list_w = shell
        .bounds_of("library-list")
        .map(|b| f32::from(b.size.width) + 1.0);
    let separator = painted(&d, "library-separator");
    j.guard(
        "narrow, the list sits at SIDE_PANEL_MIN with no separator to drag",
        narrow && list_w == Some(220.0) && !separator,
        json!({ "listWidth": list_w, "separator": separator }),
    );
    shell.chord("view.toggleProjectSidebar");
    let (opened, d) = shell.wait(SETTLE, |d| d["shell"]["drawer"] == json!("library"));
    j.guard(
        "narrow, the page drops its nav column and the sidebar toggle opens it over the page",
        narrow
            && !docked
            && opened
            && painted(&d, "library-nav")
            && painted(&d, "drawer-scrim"),
        json!({ "dockedWhenNarrow": docked, "drawer": d["shell"]["drawer"], "nav": painted(&d, "library-nav") }),
    );
    shell.click("library-box:plan");
    let (picked, d) = shell.wait(SETTLE, |d| library(d)["box"] == json!("plan"));
    j.guard(
        "picking a box from the drawer closes it, as `LibraryView`'s effect does",
        picked && d["shell"]["drawer"].is_null() && !painted(&d, "library-nav"),
        json!({ "box": library(&d)["box"], "drawer": d["shell"]["drawer"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
