//! The GPUI Add project wizard (`AddProjectDialog`) against the real server, driven by clicks and
//! typing: clone, open from disk (repository, plain folder, git set up), create with GitHub, and
//! the failures that keep the dialog open. GitHub is `fake_gh`. Needs `--features gpui`.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use hyprlayer_desktop::features::projects::{Mode, browse, path as browse_path};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, mac, page, painted};
use hyprlayer_e2e::fake_gh::{self, OWNER};
use hyprlayer_e2e::flows::onboard;
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);

fn add(d: &Value) -> &Value {
    &d["shell"]["addProject"]
}

fn phase(d: &Value) -> &str {
    add(d)["phase"].as_str().unwrap_or_default()
}

fn open_at(d: &Value, path: &str) -> bool {
    add(d).is_null() && page(d) == "board" && d["shell"]["route"]["project"] == json!(path)
}

fn select_all() -> &'static str {
    if mac() { "cmd-a" } else { "ctrl-a" }
}

/// Clicks a field and replaces its text, as a user selecting all and typing would.
fn fill(shell: &mut Shell, id: &str, text: &str) -> bool {
    let clicked = shell.click(id);
    shell.key(select_all());
    shell.type_text(text);
    clicked
}

fn primary(d: &Value) -> (&str, bool) {
    let p = &add(d)["primary"];
    (
        p["label"].as_str().unwrap_or_default(),
        p["enabled"] == json!(true),
    )
}

fn git(sandbox: &Sandbox, dir: &Path, args: &[&str]) -> String {
    sandbox.git(dir, args)
}

fn has_branch(sandbox: &Sandbox, bare: &Path, branch: &str) -> bool {
    bare.is_dir()
        && !git(
            sandbox,
            bare,
            &[
                "for-each-ref",
                "--format=%(refname)",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_empty()
}

fn source(io: &Io, client: &RpcClient, path: &str) -> Option<&'static str> {
    io.handle()
        .block_on(client.get_project(path.to_string()))
        .ok()
        .flatten()
        .map(|p| p.project.source.as_str())
}

#[test]
fn gpui_add_project() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_add_project", &sandbox);
    let gh = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));

    let upstream = sandbox.fixture_repo("upstream", &[("README.md", "# upstream\n")]);
    let bare = sandbox.home.join("remotes").join("upstream.git");
    std::fs::create_dir_all(bare.parent().expect("remotes dir")).expect("create remotes");
    git(
        &sandbox,
        &sandbox.home,
        &[
            "clone",
            "--quiet",
            "--bare",
            &upstream.display().to_string(),
            &bare.display().to_string(),
        ],
    );
    let demo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let notes = sandbox.home.join("notes");
    let fresh = sandbox.home.join("fresh");
    for (dir, file) in [(&notes, "notes.md"), (&fresh, "draft.md")] {
        std::fs::create_dir_all(dir).expect("create a plain folder");
        std::fs::write(dir.join(file), "# draft\n").expect("write a file");
    }
    let clones = sandbox.home.join("clones");
    let made = sandbox.home.join("made");
    let path = |p: &Path| p.display().to_string();

    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle().block_on(onboard(&mut j, &client));
    let root = io
        .handle()
        .block_on(client.get_bootstrap())
        .map(|b| b.default_repos_root)
        .unwrap_or_default();
    j.alias(&root, "$REPOS_ROOT");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1440.0, 1100.0);
    shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, "projects")
    });

    j.step("the sidebar's add button opens the wizard on Clone, at the server's repos root");
    std::fs::write(gh.join("SLOW_REPOS"), "4").expect("hold the recent repos read");
    shell.click("projects-add");
    // Location arrives with the bootstrap read.
    let (opened, d) = shell.wait(SETTLE, |d| {
        phase(d) == "repository"
            && add(d)["mode"] == json!("clone")
            && painted(d, "add-url")
            && add(d)["location"] == json!(root)
    });
    j.guard(
        "step 1 of 2, Clone selected, Location prefilled with the server's root, Next disabled",
        opened
            && add(&d)["location"] == json!(root)
            && add(&d)["subtitle"] == json!("Step 1 of 2 · Repository")
            && primary(&d) == ("Next", false),
        json!({
            "subtitle": add(&d)["subtitle"],
            "location": add(&d)["location"],
            "primary": add(&d)["primary"],
        }),
    );
    let (spinning, _) = shell.wait(SETTLE, |d| painted(d, "add-recents-loading:spinner"));
    std::fs::remove_file(gh.join("SLOW_REPOS")).expect("let the repos read through");
    j.guard(
        "while the recent repos load, their row turns Spinner's glyph",
        spinning,
        json!({ "spinning": spinning }),
    );

    j.step("a clone of a URL that does not exist shows its error and the dialog stays");
    let typed = fill(
        &mut shell,
        "add-url",
        &path(&sandbox.home.join("nowhere.git")),
    );
    let (ready, _) = shell.wait(SETTLE, |d| primary(d) == ("Next", true));
    shell.click("add-next");
    let (step2, d) = shell.wait(SETTLE, |d| {
        phase(d) == "thoughts" && painted(d, "add-profile") && primary(d).1
    });
    j.guard(
        "the typed URL enables Next, which reaches the Thoughts step with Clone repo",
        typed && ready && step2 && primary(&d).0 == "Clone repo",
        json!({
            "subtitle": add(&d)["subtitle"],
            "folder": add(&d)["folder"],
            "primary": add(&d)["primary"],
        }),
    );
    shell.click("add-submit");
    let (failed, d) = shell.wait(SETTLE, |d| {
        add(d)["error"].is_string() && add(d)["pending"] == json!(false)
    });
    j.guard(
        "the clone fails in place: an error note, still on Thoughts, nothing added",
        failed && phase(&d) == "thoughts" && painted(&d, "add-error") && page(&d) == "home",
        json!({ "phase": phase(&d), "error": add(&d)["error"].is_string() }),
    );
    shell.click("add-back");
    let (back, d) = shell.wait(SETTLE, |d| phase(d) == "repository");
    j.guard(
        "Back returns to the repository step with the error cleared and the URL kept",
        back && add(&d)["error"].is_null()
            && add(&d)["url"].as_str().is_some_and(|u| !u.is_empty()),
        json!({ "phase": phase(&d), "error": add(&d)["error"] }),
    );

    j.step("a clone of a local bare repository lands in the chosen location and opens");
    fill(&mut shell, "add-url", &path(&bare));
    fill(&mut shell, "add-location", &path(&clones));
    shell.wait(SETTLE, |d| primary(d) == ("Next", true));
    shell.click("add-next");
    let (step2, d) = shell.wait(SETTLE, |d| phase(d) == "thoughts" && primary(d).1);
    j.guard(
        "Thoughts names the auto folder after the repository",
        step2 && add(&d)["folder"] == json!("upstream (new)"),
        json!({ "folder": add(&d)["folder"], "primary": add(&d)["primary"] }),
    );
    shell.click("add-submit");
    let cloned = path(&clones.join("upstream"));
    let (done, d) = shell.wait(SETTLE, |d| open_at(d, &cloned));
    j.guard(
        "the dialog closes onto the new project, a clone with upstream's README",
        done && source(&io, &client, &cloned) == Some("clone")
            && sandbox
                .read(&clones.join("upstream").join("README.md"))
                .as_deref()
                == Some("# upstream\n"),
        json!({ "route": d["shell"]["route"], "source": source(&io, &client, &cloned) }),
    );
    let (docked, _) = shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    j.guard(
        "its board shows the Lead dock without a restart",
        docked,
        json!({ "leadDock": docked }),
    );

    j.step("project.open opens the wizard on disk; a git repository imports in place");
    let (_, chord) = shell.chord("project.open");
    let (disk, _) = shell.wait(SETTLE, |d| {
        add(d)["mode"] == json!("disk") && painted(d, "add-path")
    });
    fill(&mut shell, "add-path", &path(&demo));
    let (probed, d) = shell.wait(SETTLE, |d| add(d)["probe"] == json!("ready"));
    j.guard(
        "the path is probed as a repository and Next is enabled",
        chord && disk && probed && primary(&d) == ("Next", true),
        json!({ "probe": add(&d)["probe"], "primary": add(&d)["primary"] }),
    );
    shell.click("add-next");
    shell.wait(SETTLE, |d| phase(d) == "thoughts" && primary(d).1);
    let label = primary(&shell.dump()).0.to_string();
    shell.click("add-submit");
    let demo_path = path(&demo);
    let (done, d) = shell.wait(SETTLE, |d| open_at(d, &demo_path));
    j.guard(
        "Add project imports it in place and opens it",
        done && label == "Add project" && source(&io, &client, &demo_path) == Some("disk"),
        json!({ "label": label, "route": d["shell"]["route"] }),
    );

    j.step("a bare repository is refused at the repository step");
    shell.chord("project.open");
    shell.wait(SETTLE, |d| painted(d, "add-path"));
    fill(&mut shell, "add-path", &path(&bare));
    let (probed, d) = shell.wait(SETTLE, |d| add(d)["probe"] == json!("bare"));
    j.guard(
        "the bare warning shows and Next stays disabled",
        probed
            && phase(&d) == "repository"
            && primary(&d) == ("Next", false)
            && add(&d)["note"]
                == json!("This is a bare repository. Choose a normal working copy instead."),
        json!({ "note": add(&d)["note"], "primary": add(&d)["primary"] }),
    );
    shell.click("add-next");
    let still = phase(&shell.dump()) == "repository";
    shell.click("add-cancel");
    let (closed, d) = shell.wait(SETTLE, |d| add(d).is_null());
    j.guard(
        "a click on the disabled Next does nothing, and Cancel closes the dialog",
        still && closed && page(&d) == "board",
        json!({ "page": page(&d) }),
    );

    j.step("a repository Browse picks is probed as a typed one is");
    shell.chord("project.open");
    shell.wait(SETTLE, |d| painted(d, "add-path"));
    shell.click("add-path");
    let picked = path(&upstream);
    shell.nav(move |n, window, cx| {
        let input = n
            .add_dialog
            .as_ref()
            .and_then(|a| a.upgrade())
            .map(|a| a.read(cx).path_input());
        if let Some(input) = input {
            browse_path::pick(&input, picked, window, cx);
        }
    });
    let (probed, d) = shell.wait(SETTLE, |d| add(d)["probe"] == json!("ready"));
    j.guard(
        "the picked path is probed as a repository and Next is enabled",
        probed && primary(&d) == ("Next", true) && add(&d)["note"].is_null(),
        json!({ "probe": add(&d)["probe"], "primary": add(&d)["primary"] }),
    );
    shell.click("add-cancel");
    shell.wait(SETTLE, |d| add(d).is_null());

    j.step("a plain folder adds as a folder, with no repository made");
    shell.chord("project.open");
    shell.wait(SETTLE, |d| painted(d, "add-path"));
    fill(&mut shell, "add-path", &path(&notes));
    let (probed, d) = shell.wait(SETTLE, |d| add(d)["probe"] == json!("nonGit"));
    j.guard(
        "step 1 offers it as a local folder with Add folder, and no thoughts step",
        probed
            && add(&d)["subtitle"] == json!("Local folder")
            && primary(&d) == ("Add folder", true)
            && painted(&d, "add-submit")
            && painted(&d, "add-setup-git")
            && add(&d)["note"] == json!("Added as a plain folder. No git, no thoughts."),
        json!({ "subtitle": add(&d)["subtitle"], "primary": add(&d)["primary"], "note": add(&d)["note"] }),
    );
    shell.click("add-submit");
    let notes_path = path(&notes);
    let (done, d) = shell.wait(SETTLE, |d| open_at(d, &notes_path));
    j.guard(
        "it opens as a folder project and no .git was made",
        done && source(&io, &client, &notes_path) == Some("folder") && !notes.join(".git").exists(),
        json!({ "route": d["shell"]["route"], "source": source(&io, &client, &notes_path) }),
    );

    j.step("Set up a git repository initializes the folder on the chosen branch");
    shell.chord("project.open");
    shell.wait(SETTLE, |d| painted(d, "add-path"));
    fill(&mut shell, "add-path", &path(&fresh));
    shell.wait(SETTLE, |d| add(d)["probe"] == json!("nonGit"));
    shell.click("add-setup-git");
    let (offered, d) = shell.wait(SETTLE, |d| painted(d, "add-init-branch"));
    j.guard(
        "turning it on shows Initial branch and goes back to the two-step flow",
        offered
            && add(&d)["subtitle"] == json!("Step 1 of 2 · Repository")
            && primary(&d) == ("Next", true),
        json!({ "subtitle": add(&d)["subtitle"], "primary": add(&d)["primary"] }),
    );
    fill(&mut shell, "add-init-branch", "trunk");
    shell.click("add-next");
    shell.wait(SETTLE, |d| phase(d) == "thoughts" && primary(d).1);
    let label = primary(&shell.dump()).0.to_string();
    shell.click("add-submit");
    let fresh_path = path(&fresh);
    let (done, _) = shell.wait(SETTLE, |d| open_at(d, &fresh_path));
    let head = fresh
        .join(".git")
        .exists()
        .then(|| git(&sandbox, &fresh, &["symbolic-ref", "--short", "HEAD"]));
    j.guard(
        "Initialize & add makes a repository whose branch is trunk",
        done && label == "Initialize & add" && head.as_deref() == Some("trunk"),
        json!({ "label": label, "head": head }),
    );

    j.step("create new with README, .gitignore and GitHub: it opens, and origin has the branch");
    shell.click("projects-add");
    shell.wait(SETTLE, |d| painted(d, "add-mode-create"));
    shell.click("add-mode-create");
    let (signed_in, d) = shell.wait(SETTLE, |d| {
        add(d)["owners"] == json!("ready") && painted(d, "add-github") && painted(d, "add-name")
    });
    j.guard(
        "Create new offers GitHub, signed in as the stub's account",
        signed_in && add(&d)["github"] == json!(null),
        json!({ "owners": add(&d)["owners"], "primary": add(&d)["primary"] }),
    );
    fill(&mut shell, "add-name", "aurora");
    fill(&mut shell, "add-create-location", &path(&made));
    shell.click("add-gitignore");
    shell.wait(SETTLE, |d| painted(d, "add-gitignore-template"));
    shell.click("add-gitignore-template");
    let (opened, _) = shell.wait(SETTLE, |d| painted(d, "add-gitignore-template:rust"));
    shell.key("escape");
    let (shut, d) = shell.wait(SETTLE, |d| !painted(d, "add-gitignore-template:rust"));
    j.guard(
        "Escape closes the open template list and keeps the wizard",
        opened && shut && painted(&d, "add-project") && add(&d)["name"] == json!("aurora"),
        json!({ "name": add(&d)["name"] }),
    );
    shell.click("add-gitignore-template");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, "add-gitignore-template:rust"));
    shell.click("add-gitignore-template:rust");
    let (ready, d) = shell.wait(SETTLE, |d| {
        add(d)["github"] == json!(format!("{OWNER}/aurora"))
            && add(d)["gitignore"] == json!("rust")
            && primary(d) == ("Next", true)
    });
    j.guard(
        "the name targets the stub's account, and the .gitignore list offers and takes Rust",
        listed && ready,
        json!({
            "github": add(&d)["github"],
            "gitignore": add(&d)["gitignore"],
            "primary": add(&d)["primary"],
        }),
    );
    shell.click("add-next");
    let (step2, d) = shell.wait(SETTLE, |d| phase(d) == "thoughts" && primary(d).1);
    j.guard(
        "Thoughts shows the project, its GitHub repository and the new folder",
        step2 && add(&d)["folder"] == json!("aurora (new)") && primary(&d).0 == "Create project",
        json!({ "folder": add(&d)["folder"], "primary": add(&d)["primary"] }),
    );
    shell.click("add-submit");
    let aurora = made.join("aurora");
    let aurora_path = path(&aurora);
    let (done, d) = shell.wait(SETTLE, |d| open_at(d, &aurora_path));
    let remote = fake_gh::remote(&gh, OWNER, "aurora");
    j.guard(
        "the project opens with README and .gitignore, and main is pushed to its GitHub remote",
        done && aurora.join("README.md").is_file()
            && sandbox
                .read(&aurora.join(".gitignore"))
                .is_some_and(|g| g.contains("target/"))
            && has_branch(&sandbox, &remote, "main"),
        json!({
            "route": d["shell"]["route"],
            "readme": aurora.join("README.md").is_file(),
            "rustGitignore": sandbox
                .read(&aurora.join(".gitignore"))
                .is_some_and(|g| g.contains("target/")),
            "pushed": has_branch(&sandbox, &remote, "main"),
        }),
    );

    j.step("a failed GitHub step leaves the project local; a retry under a new name publishes it");
    shell.click("projects-add");
    shell.wait(SETTLE, |d| painted(d, "add-mode-create"));
    shell.click("add-mode-create");
    shell.wait(SETTLE, |d| {
        add(d)["owners"] == json!("ready") && painted(d, "add-name")
    });
    fill(&mut shell, "add-name", "borealis");
    fill(&mut shell, "add-create-location", &path(&made));
    shell.wait(SETTLE, |d| primary(d) == ("Next", true));
    shell.click("add-next");
    shell.wait(SETTLE, |d| phase(d) == "thoughts" && primary(d).1);
    std::fs::write(gh.join("FAIL"), "").expect("fail gh");
    shell.click("add-submit");
    // Progress events and the reply travel apart; wait for the last step's.
    let (stalled, d) = shell.wait(SETTLE, |d| {
        phase(d) == "stalled" && add(d)["progress"]["push"] == json!("skipped")
    });
    let borealis = made.join("borealis");
    let progress = add(&d)["progress"].clone();
    j.guard(
        "the panel says local only: the local steps done, GitHub failed, the push skipped",
        stalled
            && add(&d)["subtitle"] == json!("borealis · local only")
            && progress
                == json!({
                    "folder": "done",
                    "repository": "done",
                    "commit": "done",
                    "thoughts": "done",
                    "githubRepo": "failed",
                    "push": "skipped",
                })
            && add(&d)["githubError"].is_string()
            && painted(&d, "add-retry")
            && borealis.join(".git").is_dir(),
        json!({ "subtitle": add(&d)["subtitle"], "progress": progress }),
    );
    std::fs::remove_file(gh.join("FAIL")).expect("let gh through");
    fill(&mut shell, "add-retry-name", "borealis-2");
    shell.click("add-retry");
    let borealis_path = path(&borealis);
    let (done, d) = shell.wait(SETTLE, |d| open_at(d, &borealis_path));
    let renamed = fake_gh::remote(&gh, OWNER, "borealis-2");
    j.guard(
        "the retry publishes under the edited name and opens the project",
        done && has_branch(&sandbox, &renamed, "main")
            && !fake_gh::remote(&gh, OWNER, "borealis").exists(),
        json!({ "route": d["shell"]["route"], "pushed": has_branch(&sandbox, &renamed, "main") }),
    );

    j.step("Enter in the stalled panel's name submits the form again");
    shell.click("projects-add");
    shell.wait(SETTLE, |d| painted(d, "add-mode-create"));
    shell.click("add-mode-create");
    shell.wait(SETTLE, |d| {
        add(d)["owners"] == json!("ready") && painted(d, "add-name")
    });
    fill(&mut shell, "add-name", "cosmos");
    fill(&mut shell, "add-create-location", &path(&made));
    shell.wait(SETTLE, |d| primary(d) == ("Next", true));
    shell.click("add-next");
    shell.wait(SETTLE, |d| phase(d) == "thoughts" && primary(d).1);
    std::fs::write(gh.join("FAIL"), "").expect("fail gh");
    shell.click("add-submit");
    let (stalled, _) = shell.wait(SETTLE, |d| {
        phase(d) == "stalled" && add(d)["progress"]["push"] == json!("skipped")
    });
    std::fs::remove_file(gh.join("FAIL")).expect("let gh through");
    shell.click("add-retry-name");
    shell.key("enter");
    // The folder from the first create is taken, so the resend fails on step 2.
    let (resent, d) = shell.wait(SETTLE, |d| {
        phase(d) == "thoughts" && add(d)["error"].is_string()
    });
    j.guard(
        "create_project goes out again and its refusal shows on the Thoughts step",
        stalled && resent && painted(&d, "add-error"),
        json!({ "phase": phase(&d), "error": add(&d)["error"].is_string() }),
    );
    shell.key("escape");
    shell.wait(SETTLE, |d| add(d).is_null());

    j.step("the server picker lists the server's folders, filters, descends and hands one back");
    // Browse opens it only for a remote host, which this sandbox is not, so it is opened directly.
    let chosen = Rc::new(RefCell::new(None::<String>));
    for n in 0..30 {
        std::fs::write(sandbox.home.join("code").join(format!("note-{n:02}")), "")
            .expect("write a file beside the repositories");
    }
    let start = format!("{}/", path(&sandbox.home.join("code")));
    let start_text = start.clone();
    let picked = chosen.clone();
    shell.nav(move |_, window, cx| {
        let pick: browse::Pick = Rc::new(move |p, _, _| *picked.borrow_mut() = Some(p));
        // The picker reads Navigation, so it opens once this update is done.
        let nav = cx.entity();
        window.defer(cx, move |window, cx| {
            browse::open("Choose where to clone", Some(start), nav, pick, window, cx)
        });
    });
    let (listed, _) = shell.wait(SETTLE, |d| {
        painted(d, "browse:demo") && painted(d, "browse:upstream")
    });
    let [folder, file] = ["browse:demo", "browse:note-00"]
        .map(|id| shell.bounds_of(id).map(|b| f32::from(b.size.height)));
    j.guard(
        "in a folder with more files than fit, a file's row is as tall as a folder's",
        folder.is_some() && file == folder,
        json!({ "sameHeight": file == folder }),
    );
    fill(&mut shell, "browse-path", &format!("{}de", start_text));
    let (filtered, _) = shell.wait(SETTLE, |d| {
        painted(d, "browse:demo") && !painted(d, "browse:upstream")
    });
    shell.click("browse:demo");
    let (descended, _) = shell.wait(SETTLE, |d| {
        !painted(d, "browse:demo") && painted(d, "browse-choose")
    });
    shell.click("browse-choose");
    let (closed, _) = shell.wait(SETTLE, |d| !painted(d, "browse-choose"));
    let got = chosen.borrow().clone();
    j.guard(
        "both repositories list, \"de\" leaves demo, a click opens it, and Choose returns it",
        listed
            && filtered
            && descended
            && closed
            && got
                .as_deref()
                .is_some_and(|p| Path::new(p).ends_with(Path::new("code").join("demo"))),
        json!({ "chosen": got }),
    );

    j.step("Cancel discards the draft");
    shell.click("projects-add");
    shell.wait(SETTLE, |d| painted(d, "add-url"));
    fill(&mut shell, "add-url", "https://example.invalid/draft.git");
    shell.click("add-cancel");
    let (closed, _) = shell.wait(SETTLE, |d| add(d).is_null());
    shell.click("projects-add");
    let (reopened, d) = shell.wait(SETTLE, |d| painted(d, "add-url"));
    j.guard(
        "reopened, the wizard starts over on Clone with an empty URL",
        closed && reopened && add(&d)["mode"] == json!("clone") && add(&d)["url"] == json!(""),
        json!({ "mode": add(&d)["mode"], "url": add(&d)["url"] }),
    );

    j.step("an opener's URL starts Clone filled in, as a Discover pick does");
    shell.click("add-cancel");
    shell.wait(SETTLE, |d| add(d).is_null());
    let seeded = path(&bare);
    let url = seeded.clone();
    shell.nav(move |n, window, cx| n.add_project(Mode::Clone, Some(url), window, cx));
    let (filled, d) = shell.wait(SETTLE, |d| {
        painted(d, "add-url") && primary(d) == ("Next", true)
    });
    j.guard(
        "the Repository URL holds the pick and Next is ready",
        filled && add(&d)["mode"] == json!("clone") && add(&d)["url"] == json!(seeded),
        json!({ "mode": add(&d)["mode"], "url": add(&d)["url"] }),
    );
    shell.click("add-cancel");
    shell.wait(SETTLE, |d| add(d).is_null());

    j.step("a repository imported by another client shows its Lead dock");
    let outside = sandbox.fixture_repo("outside", &[("README.md", "# outside\n")]);
    let outside_path = io
        .handle()
        .block_on(client.import_project(path(&outside), None, None, None, None, None))
        .map(|p| p.path)
        .unwrap_or_default();
    let row = format!("projects:{outside_path}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let (docked, d) = shell.wait(SETTLE, |d| {
        open_at(d, &outside_path) && painted(d, "lead-dock")
    });
    j.guard(
        "the projects change that lists it refreshes the Leads too",
        listed && docked,
        json!({ "listed": listed, "leadDock": painted(&d, "lead-dock") }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
