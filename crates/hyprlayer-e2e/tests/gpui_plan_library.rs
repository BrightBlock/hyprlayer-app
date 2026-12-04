//! The aside's Plan header action (`PlanAside`'s `headerAction`): a thoughts plan opens in the Library
//! at that doc with its project to go back to, as `openDoc` does; a plan outside thoughts opens as
//! a doc tab. Needs `--features gpui`.

use std::time::Duration;

use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::plans::{plan_session, shared_thoughts, PLAN};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);

fn tabs(dump: &Value) -> Vec<&Value> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .collect()
}

fn view<'a>(dump: &'a Value, kind: &str) -> &'a Value {
    if kind == "plan" {
        return &dump["shell"]["aside"]["plan"];
    }
    tabs(dump)
        .into_iter()
        .find(|t| t["kind"] == kind)
        .map_or(&Value::Null, |t| &t["view"])
}

fn library(dump: &Value) -> &Value {
    &dump["shell"]["library"]
}

#[test]
fn gpui_plan_library() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_plan_library", &sandbox);
    let outside = "# Outside plan\n\n## Phase 1: Only\n\n- [ ] A task\n";
    let repo = sandbox.fixture_repo(
        "demo",
        &[("README.md", "# demo\n"), ("plans/outside.md", outside)],
    );
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Plan links"));
    let ws = text(&created, "/item/id");
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    let plan = shared.join("plans").join("counter.md");
    std::fs::create_dir_all(plan.parent().expect("a plans dir")).expect("create the plans dir");
    std::fs::write(&plan, PLAN).expect("write the plan");
    let plan_path = plan.display().to_string();
    let outside_path = repo.join("plans").join("outside.md").display().to_string();
    let plan_id = io.handle().block_on(async {
        for (path, role) in [(&plan_path, "plan"), (&outside_path, "reference")] {
            j.call(
                &client,
                Request::AttachWorkstreamDoc {
                    id: ws.clone(),
                    doc_path: path.clone(),
                    role: role.into(),
                },
            )
            .await
            .expect("attach_workstream_doc");
        }
        let deadline = tokio::time::Instant::now() + SETTLE;
        loop {
            if let Ok(doc) = client.get_doc(plan_path.clone()).await {
                if !doc.meta.backend.is_empty() {
                    break doc.meta.id;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the plan is never indexed"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    j.alias(&plan_id, "$PLAN_ID");
    let (thoughts_session, outside_session) = io.handle().block_on(async {
        let a = plan_session(&mut j, &client, &ws, &plan_path, "$PLAN_SESSION").await;
        let b = plan_session(&mut j, &client, &ws, &outside_path, "$OUTSIDE_SESSION").await;
        (a, b)
    });
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 900.0);

    j.step("a plan chip opens the Library at its doc, with the project to go back to");
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let ws_row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &ws_row));
    shell.click(&ws_row);
    // A tab carrying both docs, as a plan-stage tab carries its plan; chips are per tab.
    let carrier = shell.seed_doc_tab(&ws, &[(&plan_path, "plan"), (&outside_path, "reference")]);
    shell.show_tab(carrier);
    let chip = format!("plan-chip:{plan_path}");
    shell.wait(SETTLE, |d| painted(d, &chip));
    shell.click(&chip);
    let (landed, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("library")
            && library(d)["selected"] == json!(plan_id)
            && library(d)["detail"]["loaded"] == json!(true)
    });
    j.guard(
        "the chip opens the Library unscoped with the plan selected and loaded",
        landed && library(&d)["scope"].is_null() && library(&d)["box"] == json!("all"),
        json!({ "route": d["shell"]["route"], "selected": library(&d)["selected"], "scope": library(&d)["scope"] }),
    );
    j.guard(
        "the crumb goes back to the project and names the plan",
        library(&d)["breadcrumb"]
            == json!({
                "back": { "path": project, "label": "demo" },
                "segments": ["Library", "All thoughts", "Counter plan"],
            }),
        json!({ "breadcrumb": library(&d)["breadcrumb"] }),
    );

    j.step("the aside's Plan panel offers Open in Library");
    shell.click("rail-projects");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    shell.wait(SETTLE, |d| painted(d, &ws_row));
    shell.click(&ws_row);
    shell.show_plan(&ws, &thoughts_session);
    let (ready, d) = shell.wait(SETTLE, |d| {
        view(d, "plan")["indexed"] == json!(true) && painted(d, "plan-open-doc")
    });
    j.guard(
        "the indexed plan's header carries the Open in Library action",
        ready,
        json!({ "indexed": view(&d, "plan")["indexed"], "action": painted(&d, "plan-open-doc") }),
    );
    shell.click("plan-open-doc");
    let (again, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("library") && library(d)["selected"] == json!(plan_id)
    });
    j.guard(
        "it lands on the same doc",
        again,
        json!({ "route": d["shell"]["route"], "selected": library(&d)["selected"] }),
    );

    j.step("a plan outside thoughts opens as a doc tab");
    shell.click("rail-projects");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    shell.wait(SETTLE, |d| painted(d, &ws_row));
    shell.click(&ws_row);
    // A `reference` doc takes the doc chip.
    let outside_chip = format!("doc-chip:{outside_path}");
    shell.show_tab(carrier);
    shell.wait(SETTLE, |d| painted(d, &outside_chip));
    shell.show_plan(&ws, &outside_session);
    let (file, d) = shell.wait(SETTLE, |d| {
        view(d, "plan")["file"] == json!("outside.md") && painted(d, "plan-open-doc")
    });
    let indexed = Some(view(&d, "plan")["indexed"].clone());
    j.guard(
        "its header says Open file, since the doc is not indexed",
        file && indexed == Some(json!(false)),
        json!({ "indexed": indexed }),
    );
    shell.click("plan-open-doc");
    let (opened, d) = shell.wait(SETTLE, |d| {
        tabs(d)
            .iter()
            .any(|t| t["kind"] == json!("doc") && t["key"] == json!(outside_path))
    });
    j.guard(
        "Open file opens the doc tab on that path and stays on the workstream",
        opened && d["shell"]["route"]["page"] == json!("workstream"),
        json!({ "page": d["shell"]["route"]["page"], "kinds": tabs(&d).iter().map(|t| t["kind"].clone()).collect::<Vec<_>>() }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
