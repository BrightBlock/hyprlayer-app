//! A hand-run parity capture: FirstRunBlank with and without Finish setup, and Discover loading,
//! listing, scoped to an owner and empty, drawn offscreen by the real Metal renderer at 1400x860 and
//! 1180x620 in the dark theme. Each PNG has a JSON of the tracked `firstrun*` and `discover*` bounds
//! beside it, in `target/parity/gpui_discover/`. Run with `--run-ignored only`.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{px, size, AnyWindowHandle, AppContext as _, Entity, HeadlessAppContext};
use gpui_component::Root;
use hyprlayer_core::runtime::projects::ThoughtsSource;
use hyprlayer_desktop::appearance::ThemeMode;
use hyprlayer_desktop::desktop::Desktop;
use hyprlayer_desktop::drive;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::shell;
use hyprlayer_e2e::desktop::proxied_config;
use hyprlayer_e2e::fake_gh::{self, set_repos, FakeRepo};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_ui::track::Tracker;

const SIZES: [(f32, f32); 2] = [(1400.0, 860.0), (1180.0, 620.0)];
const SETTLE: Duration = Duration::from_secs(30);

/// The fixture the Tauri side's container stub serves too.
fn repos() -> Vec<FakeRepo> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs();
    let ago = |secs: u64| Some(rfc3339(now - secs));
    let repo = |full_name, description, private, pushed_at| FakeRepo {
        full_name,
        description,
        private,
        pushed_at,
    };
    vec![
        repo("acme/api", Some("Public API"), true, ago(2 * 86_400 + 600)),
        repo("jane/thoughts", None, false, ago(5 * 3600 + 60)),
        repo(
            "acme/web",
            Some("Marketing site"),
            false,
            ago(21 * 86_400 + 600),
        ),
        repo("bob/cli", None, false, None),
        repo(
            "acme/infra",
            Some("Terraform modules"),
            false,
            ago(40 * 86_400),
        ),
    ]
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

fn with_origin(sandbox: &Sandbox, name: &str, host_path: &str) -> PathBuf {
    let origin = sandbox.root.join("remotes").join(host_path);
    std::fs::create_dir_all(&origin).expect("create the origin");
    sandbox.git(&origin, &["init", "--bare", "--quiet"]);
    let repo = sandbox.fixture_repo(name, &[("README.md", "# fixture\n")]);
    let url = origin.display().to_string();
    sandbox.git(&repo, &["remote", "add", "origin", &url]);
    repo
}

struct Capture {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    desktop: Entity<Desktop>,
    out: PathBuf,
    width: u32,
}

impl Capture {
    fn dump(&mut self) -> Value {
        self.cx.run_until_parked();
        let desktop = self.desktop.clone();
        self.cx.update(|cx| desktop.read(cx).dump(cx))
    }

    fn wait(&mut self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + SETTLE;
        loop {
            let d = self.dump();
            if done(&d) {
                return d;
            }
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(50));
            self.cx.advance_clock(Duration::from_millis(50));
        }
    }

    /// Past the dialog's entrance and the hover fades.
    fn settle(&mut self) {
        for _ in 0..10 {
            self.cx.advance_clock(Duration::from_millis(50));
            self.cx.run_until_parked();
        }
    }

    fn click(&mut self, id: &str) {
        self.draw();
        let bounds = self.cx.update(|cx| Tracker::find(cx, id));
        let bounds = bounds.unwrap_or_else(|| panic!("{id} is painted"));
        let _ = self.cx.update_window(self.window, |_, window, cx| {
            drive::click(window, bounds.center(), cx)
        });
        self.cx.run_until_parked();
    }

    fn draw(&mut self) {
        self.cx.run_until_parked();
        let _ = self.cx.update_window(self.window, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    /// The PNG, and the painted `firstrun*`/`discover*` bounds beside it.
    fn shot(&mut self, name: &str) {
        self.settle();
        self.draw();
        let image = self
            .cx
            .capture_screenshot(self.window)
            .expect("render offscreen");
        let path = self.out.join(format!("{name}.png"));
        image.save(&path).expect("save the png");
        let bounds: serde_json::Map<String, Value> = self.cx.update(|cx| {
            Tracker::ids(cx)
                .into_iter()
                .filter(|(id, _)| id.starts_with("firstrun") || id.starts_with("discover"))
                .map(|(id, b)| {
                    let v = [b.origin.x, b.origin.y, b.size.width, b.size.height]
                        .map(|p| (f32::from(p) * 10.0).round() / 10.0);
                    (id.to_string(), json!(v))
                })
                .collect()
        });
        let state = self.dump();
        let dashboard = &state["shell"]["dashboard"];
        let record = json!({
            "window": state["bounds"],
            "bounds": bounds,
            "firstRun": dashboard["firstRun"],
            "discover": dashboard["discover"],
        });
        std::fs::write(
            self.out.join(format!("{name}.json")),
            serde_json::to_string_pretty(&record).expect("json"),
        )
        .expect("write the bounds");
        eprintln!("captured {}", path.display());
    }

    /// `shot` named for this run's width.
    fn sized(&mut self, name: &str) {
        let width = self.width;
        self.shot(&format!("{name}-{width}"));
    }
}

fn discover(d: &Value) -> &Value {
    &d["shell"]["dashboard"]["discover"]
}

#[test]
#[ignore = "hand-run parity capture"]
fn gpui_discover_capture() {
    // A headless window keeps its first size, so each size is a run of its own.
    SIZES.into_iter().for_each(run);
}

fn run((w, h): (f32, f32)) {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_discover_capture", &sandbox);
    let gh_state = sandbox.root.join("gh-state");
    std::fs::create_dir_all(&gh_state).expect("create the gh state dir");
    sandbox.stage_tool("gh", &fake_gh::script(&gh_state));
    set_repos(&gh_state, &repos());
    let api = with_origin(&sandbox, "api", "github.com/acme/api.git");
    let web = with_origin(&sandbox, "web", "notgithub.com/acme/web.git");
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();

    let mut cx = HeadlessAppContext::with_platform(
        Arc::new(gpui_apple::AppleTextSystem::new()),
        Arc::new(hyprlayer_ui::icon::Assets),
        || {
            Ok(Some(Box::new(
                gpui_apple::metal_renderer::MetalHeadlessRenderer::new()?,
            )))
        },
    );
    cx.allow_parking();
    cx.update(shell::init);
    let config = proxied_config(&io, &sandbox);
    let mut desktop = None;
    let window = cx
        .open_window(size(px(w), px(h)), |window, cx| {
            let view = cx.new(|cx| Desktop::new(config, io.clone(), window, cx));
            desktop = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("open the window");
    let desktop = desktop.expect("the window builds its root view");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = root.join("target/parity/gpui_discover");
    std::fs::create_dir_all(&out).expect("create the capture dir");
    let mut c = Capture {
        cx,
        window: window.into(),
        desktop,
        out,
        width: w as u32,
    };
    let nav = c.cx.update(|cx| c.desktop.read(cx).navigation.clone());
    c.cx.update(|cx| {
        nav.update(cx, |n, cx| {
            n.set_appearance(|a| a.set_theme(ThemeMode::Dark), cx)
        })
    });

    c.wait("the blank offers Finish setup", |d| {
        d["shell"]["dashboard"]["firstRun"]["finishSetup"] == json!(true)
    });
    c.sized("firstrun-setup");

    io.handle().block_on(async {
        let probe = j
            .call(&client, Request::ProbeDefaultThoughts {})
            .await
            .expect("probe_default_thoughts");
        let path = text(&probe, "/default_path");
        let source = ThoughtsSource::Create { path };
        let init = Request::InitThoughtsRepo {
            user: "verify".into(),
            source,
        };
        j.call(&client, init).await.expect("init_thoughts_repo");
    });
    c.wait("Finish setup goes", |d| {
        d["shell"]["dashboard"]["firstRun"]["finishSetup"] == json!(false)
    });
    c.sized("firstrun");

    io.handle().block_on(async {
        for repo in [&api, &web] {
            let import = Request::ImportProject {
                path: sandbox.as_given(repo).display().to_string(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: None,
                bootstrap_user: None,
            };
            j.call(&client, import).await.expect("import_project");
        }
    });
    c.wait("Home shows both projects", |d| {
        d["shell"]["dashboard"]["home"]["pills"]["projects"] == json!(2)
    });

    std::fs::write(gh_state.join("SLOW_REPOS"), "6").expect("slow gh");
    c.click("dashboard:discover");
    c.wait("Discover loads", |d| {
        discover(d)["body"]["kind"] == json!("loading")
    });
    c.sized("discover-loading");
    std::fs::remove_file(gh_state.join("SLOW_REPOS")).expect("fast gh");
    c.wait("Discover lists", |d| {
        discover(d)["body"]["kind"] == json!("rows") && discover(d)["fetching"] == json!(false)
    });
    c.sized("discover");
    c.click("discover:owner:acme");
    c.sized("discover-acme");
    c.click("discover:owner:all");
    set_repos(&gh_state, &[]);
    c.click("discover:refresh");
    c.wait("gh lists nothing", |d| {
        discover(d)["body"]["kind"] == json!("empty") && discover(d)["fetching"] == json!(false)
    });
    c.sized("discover-empty");
    drop(server);
}
