use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyprlayer_client::autostart;
use hyprlayer_client::kept_server;
use hyprlayer_client::server_version::{MIN_SERVER_VERSION, SERVER_VERSION};
use hyprlayer_client::supervisor::{self, Outcome};
use hyprlayer_client::swap_record::SwapRecord;
use hyprlayer_core::store::Db;
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, json, server_binary, text};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::streams::StreamStartOpts;
use tokio::process::{Child, Command};

const ROUNDS: usize = 20;
const TARGET_VERSION: &str = "99.0.0";
const BAD_VERSION: &str = "99.0.1";
const OLDER_VERSION: &str = MIN_SERVER_VERSION;
const REPLACED_VERSION: &str = "0.1.0";
const STARTUP: Duration = Duration::from_secs(60);
const SHUTDOWN: Duration = Duration::from_secs(30);
const IO: Duration = Duration::from_secs(20);
const FAST_DB_FAILURE: Duration = Duration::from_millis(500);

const FAKE_CLAUDE: &str = r#"#!/bin/sh
sid=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id|--resume) sid="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[]}\n' "$sid"
turn=0
while IFS= read -r line; do
  case "$line" in *'"type":"user"'*) ;; *) continue ;; esac
  turn=$((turn + 1))
  case "$line" in
    *ASK_PERMISSION*)
      printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"echo hi"}}}\n' "$turn"
      IFS= read -r _ || break
      ;;
  esac
  printf '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"%s","num_turns":%s,"total_cost_usd":0,"usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}\n' "$sid" "$turn"
done
"#;

struct Victim {
    child: Child,
    stderr: PathBuf,
}

impl Victim {
    async fn start(sandbox: &Sandbox, log: &str) -> (Self, Arc<RpcClient>) {
        let stderr = sandbox.logs.join(format!("{log}.log"));
        let mut command = Command::new(server_binary());
        command
            .arg("serve")
            .env_clear()
            .envs(sandbox.server_env())
            .current_dir(&sandbox.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&stderr).expect("create the victim stderr log"))
            .kill_on_drop(true);
        let child = command.spawn().expect("spawn the victim server");
        child
            .id()
            .into_iter()
            .for_each(|pid| sandbox.ends_with_test(pid));
        let mut victim = Self { child, stderr };
        let socket = sandbox.socket();
        let started = Instant::now();
        let client = loop {
            if let Some(status) = victim.child.try_wait().expect("poll the victim server") {
                let tail = std::fs::read_to_string(&victim.stderr).unwrap_or_default();
                panic!("victim server exited before listening ({status}): {tail}");
            }
            if let Ok(client) = RpcClient::connect_socket(&socket).await {
                break client;
            }
            assert!(
                started.elapsed() < STARTUP,
                "victim server did not listen on {} within {STARTUP:?}",
                socket.display()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        (victim, client)
    }

    // WHY: initiates termination without waiting for exit so the next open races the Windows exit window.
    fn start_crash(&mut self) {
        let _ = self.child.start_kill();
    }

    async fn reap(mut self) {
        let _ = tokio::time::timeout(SHUTDOWN, self.child.wait()).await;
    }
}

impl Drop for Victim {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.start_kill();
            let deadline = Instant::now() + Duration::from_secs(10);
            while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

// windows: POSIX ftruncate succeeds on mapped files; only Win32 SetEndOfFile rejects a user-mapped section view on -shm.
#[cfg(windows)]
mod shm_map {
    use std::ffi::c_void;
    use std::fs::OpenOptions;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::time::Duration;

    const PAGE_READONLY: u32 = 0x02;
    const FILE_MAP_READ: u32 = 0x0004;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileMappingW(
            hfile: *mut c_void,
            attrs: *const c_void,
            protect: u32,
            max_high: u32,
            max_low: u32,
            name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(
            hmap: *mut c_void,
            access: u32,
            off_high: u32,
            off_low: u32,
            bytes: usize,
        ) -> *mut c_void;
        fn UnmapViewOfFile(base: *const c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    pub struct MappedShm {
        _file: std::fs::File,
        mapping: *mut c_void,
        view: *mut c_void,
    }

    // SAFETY: `MappedShm` owns unique OS handles released once in `Drop`.
    unsafe impl Send for MappedShm {}

    impl MappedShm {
        pub fn open(shm_path: &Path) -> Self {
            let file = OpenOptions::new()
                .read(true)
                .open(shm_path)
                .expect("open -shm file to map");
            // SAFETY: `file` stays open while `mapping` exists and the handle is checked for null.
            let mapping = unsafe {
                CreateFileMappingW(
                    file.as_raw_handle(),
                    std::ptr::null(),
                    PAGE_READONLY,
                    0,
                    0,
                    std::ptr::null(),
                )
            };
            assert!(
                !mapping.is_null(),
                "CreateFileMappingW failed on {}",
                shm_path.display()
            );
            // SAFETY: `mapping` is a valid non-null section handle created above.
            let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0) };
            assert!(
                !view.is_null(),
                "MapViewOfFile failed on {}",
                shm_path.display()
            );
            Self {
                _file: file,
                mapping,
                view,
            }
        }
    }

    impl Drop for MappedShm {
        fn drop(&mut self) {
            // SAFETY: `view` and `mapping` came from `MapViewOfFile`/`CreateFileMappingW` and are released once here.
            unsafe {
                UnmapViewOfFile(self.view);
                CloseHandle(self.mapping);
            }
        }
    }

    pub fn hold_transient_view(shm_path: &Path, hold: Duration) -> std::thread::JoinHandle<()> {
        let mapped = MappedShm::open(shm_path);
        std::thread::spawn(move || {
            std::thread::sleep(hold);
            drop(mapped);
        })
    }
}

#[cfg(not(windows))]
fn hold_transient_view(_shm_path: &Path, _hold: Duration) -> std::thread::JoinHandle<()> {
    std::thread::spawn(|| {})
}

#[cfg(windows)]
fn hold_transient_view(shm_path: &Path, hold: Duration) -> std::thread::JoinHandle<()> {
    shm_map::hold_transient_view(shm_path, hold)
}

fn sandbox_process_env(sandbox: &Sandbox) {
    for dir in [
        sandbox.home.join(".config"),
        sandbox.home.join("AppData").join("Roaming"),
        sandbox.home.join("AppData").join("Local"),
    ] {
        std::fs::create_dir_all(&dir).expect("create sandbox env dir");
    }
    let borrowed = [
        ("HOME", sandbox.home.as_os_str()),
        ("USERPROFILE", sandbox.home.as_os_str()),
        ("GIT_CONFIG_NOSYSTEM", OsStr::new("1")),
        ("HYPRLAYER_NO_AUTOSTART", OsStr::new("1")),
    ];
    let owned = [
        ("XDG_CONFIG_HOME", sandbox.home.join(".config")),
        ("XDG_RUNTIME_DIR", sandbox.root.join("run")),
        ("APPDATA", sandbox.home.join("AppData").join("Roaming")),
        ("LOCALAPPDATA", sandbox.home.join("AppData").join("Local")),
        ("GIT_CONFIG_GLOBAL", sandbox.home.join(".gitconfig")),
    ];
    // SAFETY: nextest runs each scenario in its own process, and this runs before the Tokio runtime spawns any thread.
    unsafe {
        for (key, value) in borrowed {
            std::env::set_var(key, value);
        }
        for (key, value) in &owned {
            std::env::set_var(key, value);
        }
    }
}

// windows: Win32 named-pipe server PID and process wait use kernel32 handles.
#[cfg(windows)]
mod server_proc {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::time::Instant;

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_OBJECT_0: u32 = 0;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetNamedPipeServerProcessId(pipe: *mut c_void, server_process_id: *mut u32) -> i32;
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    pub struct ProcessHandle(*mut c_void);

    // SAFETY: `ProcessHandle` owns a unique Win32 process handle closed once in `Drop`.
    unsafe impl Send for ProcessHandle {}

    impl Drop for ProcessHandle {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid non-null handle returned by `OpenProcess`.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    pub async fn capture(socket: &Path) -> Option<ProcessHandle> {
        let pipe = hyprlayer_server::socket::connect(socket).await.ok()?;
        let mut pid: u32 = 0;
        // SAFETY: `pipe` is a live named-pipe handle and `pid` is valid writable storage.
        let ok = unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) };
        drop(pipe);
        if ok == 0 || pid == 0 {
            return None;
        }
        // SAFETY: `OpenProcess` returns null on failure, checked immediately below.
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        (!handle.is_null()).then_some(ProcessHandle(handle))
    }

    impl ProcessHandle {
        fn raw(&self) -> *mut c_void {
            self.0
        }
    }

    pub async fn wait_exit(handle: ProcessHandle, deadline: Instant, label: &str) {
        let label = label.to_string();
        tokio::task::spawn_blocking(move || {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(u32::MAX as u128) as u32;
            // SAFETY: `handle` owns a valid process handle with `SYNCHRONIZE` access.
            let wait = unsafe { WaitForSingleObject(handle.raw(), remaining) };
            assert_eq!(
                wait, WAIT_OBJECT_0,
                "{label} process did not exit before deadline (WaitForSingleObject={wait})"
            );
        })
        .await
        .expect("join Windows process wait");
    }
}

// windows: Unix sockets use peer_cred and libc::kill; Windows uses server_proc above.
#[cfg(unix)]
mod server_proc {
    use std::path::Path;
    use std::time::{Duration, Instant};

    pub struct ProcessHandle(i32);

    pub async fn capture(socket: &Path) -> Option<ProcessHandle> {
        let stream = hyprlayer_server::socket::connect(socket).await.ok()?;
        let pid = stream.peer_cred().ok()?.pid()?;
        Some(ProcessHandle(pid))
    }

    pub async fn wait_exit(handle: ProcessHandle, deadline: Instant, label: &str) {
        while Instant::now() < deadline {
            let mut status = 0;
            // SAFETY: non-blocking wait on `handle.0` reaps a direct child if it exited.
            let waited = unsafe { libc::waitpid(handle.0, &mut status, libc::WNOHANG) };
            if waited == handle.0 {
                return;
            }
            if waited == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
            {
                // SAFETY: signal 0 only probes whether a non-child process `handle.0` still exists.
                let alive = unsafe { libc::kill(handle.0, 0) } == 0
                    || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
                if !alive {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{label} process {} did not exit before deadline", handle.0);
    }
}

fn kept_exes_free(app_data: &Path) -> bool {
    // WHY: macOS can kill a binary's next launch (Code Signature Invalid) once it was opened for writing.
    if cfg!(target_os = "macos") {
        return true;
    }
    kept_server::versions(app_data)
        .into_iter()
        .filter_map(|v| kept_server::find(app_data, &v))
        .all(|exe| std::fs::OpenOptions::new().write(true).open(&exe).is_ok())
}

async fn stop_client_server(sandbox: &Sandbox, client: Arc<RpcClient>) {
    let socket = sandbox.socket();
    let proc_handle = server_proc::capture(&socket).await;
    client
        .request_shutdown()
        .await
        .expect("request respawned server shutdown");
    drop(client);
    let deadline = Instant::now() + SHUTDOWN;
    if let Some(handle) = proc_handle {
        server_proc::wait_exit(handle, deadline, "respawned server").await;
    }
    while Instant::now() < deadline {
        let pipe_gone = hyprlayer_server::socket::connect(&socket).await.is_err();
        let lock_free = std::fs::OpenOptions::new()
            .write(true)
            .open(sandbox.app_data.join(".runtime.lock"))
            .is_ok_and(|file| file.try_lock().is_ok());
        if pipe_gone && lock_free && kept_exes_free(&sandbox.app_data) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("respawned server did not release the profile and kept executables within {SHUTDOWN:?}");
}

async fn recv_ask(events: &mut EventStream<SessionEvent>) {
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            if matches!(event, SessionEvent::PermissionAsk { .. }) {
                return;
            }
        }
    })
    .await;
}

async fn park_sessions(
    client: &RpcClient,
    ws: &str,
    count: usize,
) -> Vec<EventStream<SessionEvent>> {
    let mut streams = Vec::with_capacity(count);
    for _ in 0..count {
        let (session, _, _, mut events) = client
            .start_stage_session_stream(
                ws.to_string(),
                Stage::General,
                "ASK_PERMISSION first".into(),
                vec![],
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..Default::default()
                },
            )
            .await
            .expect("start_stage_session_stream");
        client
            .call(Request::LaunchAndConverse {
                session_id: session.id,
            })
            .await
            .expect("launch_and_converse");
        recv_ask(&mut events).await;
        streams.push(events);
    }
    streams
}

async fn seed_workstream(j: &mut Journey, sandbox: &Sandbox) -> String {
    sandbox.stage_tool("claude", FAKE_CLAUDE);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let (victim, client) = Victim::start(sandbox, "seed").await;
    let project = onboard_and_import(j, &client, sandbox, &repo).await;
    let view = create_workstream(j, &client, &project, "Crash Respawn").await;
    let ws = text(&view, "/item/id");
    stop_client_server(sandbox, client).await;
    victim.reap().await;
    ws
}

fn write_swap(app_data: &Path, target: &str, replaced: &str, path: PathBuf) {
    SwapRecord {
        target: target.to_string(),
        replaced: Some(replaced.to_string()),
        path: Some(path),
        failed: false,
    }
    .write(app_data)
    .expect("write swap record");
}

#[test]
fn crash_respawn() {
    let _ = server_binary();
    let sandbox = Sandbox::new();
    sandbox_process_env(&sandbox);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build the test runtime");
    runtime.block_on(run(sandbox));
}

async fn run(sandbox: Sandbox) {
    let mut j = Journey::new("crash_respawn", &sandbox);
    let ws = seed_workstream(&mut j, &sandbox).await;
    let db_path = sandbox.app_data.join("hyprlayer.db");
    let shm_path = sandbox.app_data.join("hyprlayer.db-shm");
    let socket = sandbox.socket();

    j.step("opening the database inside a crashed server's exit window succeeds");
    let mut opened = 0usize;
    let mut ioerr_1546 = 0usize;
    let mut other_errors = Vec::new();
    for round in 0..ROUNDS {
        let (mut victim, client) = Victim::start(&sandbox, &format!("db-{round}")).await;
        let streams = park_sessions(&client, &ws, 3).await;
        drop(streams);
        drop(client);
        let t0 = Instant::now();
        victim.start_crash();
        while RpcClient::connect_socket(&socket).await.is_ok()
            && t0.elapsed() < Duration::from_secs(10)
        {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        match Db::open(&db_path) {
            Ok(db) => {
                drop(db);
                opened += 1;
            }
            Err(e) => {
                let is_1546 = matches!(
                    &e,
                    hyprlayer_core::CoreError::Db(rusqlite::Error::SqliteFailure(err, _))
                        if err.extended_code == rusqlite::ffi::SQLITE_IOERR_TRUNCATE
                );
                if is_1546 {
                    ioerr_1546 += 1;
                } else {
                    other_errors.push(format!("round {round}: {e}"));
                }
            }
        }
        victim.reap().await;
    }
    println!(
        "crash_respawn exit-window loop: opened={opened}/{ROUNDS}, ioerr_1546={ioerr_1546}/{ROUNDS}, other={other_errors:?}"
    );
    j.guard(
        "every database open inside the crashed server's exit window succeeds",
        opened == ROUNDS && ioerr_1546 == 0 && other_errors.is_empty(),
        json!({ "opened": opened, "rounds": ROUNDS, "ioerr1546": ioerr_1546 }),
    );

    j.step("supervisor respawn while a crashed server's -shm mapping is still exiting connects without marking the version failed");
    let (mut victim, client) = Victim::start(&sandbox, "respawn-shm").await;
    let streams = park_sessions(&client, &ws, 3).await;
    drop(streams);
    drop(client);
    victim.start_crash();
    victim.reap().await;
    write_swap(
        &sandbox.app_data,
        TARGET_VERSION,
        REPLACED_VERSION,
        server_binary().to_path_buf(),
    );
    let holder = hold_transient_view(&shm_path, Duration::from_millis(1500));
    let outcome =
        supervisor::connect_or_spawn(&sandbox.app_config, &sandbox.app_data, &sandbox.logs).await;
    holder.join().expect("join transient -shm holder");
    let marked_failed = SwapRecord::read(&sandbox.app_data).is_some_and(|r| r.failed);
    let connected = match outcome {
        Outcome::Connected { client, .. } => {
            let ok = client.call(Request::ListAllWorkstreams {}).await.is_ok();
            stop_client_server(&sandbox, client).await;
            ok
        }
        Outcome::Blocked { title, error } => {
            println!(
                "crash_respawn respawn blocked: {title}: {} / {}",
                error.code, error.message
            );
            false
        }
    };
    j.guard(
        "the respawned server starts normally and the swap record stays unfailed",
        connected && !marked_failed,
        json!({ "connected": connected, "markedFailed": marked_failed }),
    );

    j.step(
        "a genuinely bad server version is still marked failed and rolls back to the kept server",
    );
    let build = hyprlayer_server::executable_sha256(server_binary()).expect("hash server binary");
    kept_server::keep(&sandbox.app_data, TARGET_VERSION, server_binary(), &build)
        .expect("keep the good server");
    let bad_bin = sandbox.write_script(
        &sandbox.root.join("bad-server"),
        "#!/bin/sh\necho 'broken server build' >&2\nexit 1\n",
    );
    write_swap(
        &sandbox.app_data,
        BAD_VERSION,
        TARGET_VERSION,
        bad_bin.clone(),
    );
    let outcome =
        supervisor::connect_or_spawn(&sandbox.app_config, &sandbox.app_data, &sandbox.logs).await;
    let marked_failed =
        SwapRecord::read(&sandbox.app_data).is_some_and(|r| r.target == BAD_VERSION && r.failed);
    let rolled_back = match outcome {
        Outcome::Connected { client, .. } => {
            let ok = client.call(Request::ListAllWorkstreams {}).await.is_ok();
            stop_client_server(&sandbox, client).await;
            ok
        }
        Outcome::Blocked { .. } => false,
    };
    j.guard(
        "the bad version is marked failed and the kept server serves instead",
        marked_failed && rolled_back,
        json!({ "markedFailed": marked_failed, "rolledBack": rolled_back }),
    );

    j.step(
        "starting with no swap record falls back to the kept older server and points autostart at it",
    );
    SwapRecord::remove(&sandbox.app_data);
    kept_server::keep(&sandbox.app_data, OLDER_VERSION, server_binary(), &build)
        .expect("keep the older server");
    let launcher = autostart::launcher(&sandbox.app_data);
    let autostart_dir = launcher.parent().expect("autostart dir").to_path_buf();
    std::fs::create_dir_all(&autostart_dir).expect("create autostart dir");
    std::fs::write(&launcher, "#!/bin/sh\n").expect("seed autostart launcher");
    autostart::point(&sandbox.app_data, &bad_bin).expect("seed autostart target");
    let first_connected =
        match supervisor::connect_or_spawn(&sandbox.app_config, &sandbox.app_data, &sandbox.logs)
            .await
        {
            Outcome::Connected { client, .. } => {
                let ok = client.call(Request::ListAllWorkstreams {}).await.is_ok();
                stop_client_server(&sandbox, client).await;
                ok
            }
            Outcome::Blocked { .. } => false,
        };
    let recorded = SwapRecord::read(&sandbox.app_data).is_some_and(|r| {
        r.target == SERVER_VERSION && r.replaced.as_deref() == Some(OLDER_VERSION) && r.failed
    });
    let autostart_pointed =
        autostart::target(&sandbox.app_data) == kept_server::find(&sandbox.app_data, OLDER_VERSION);
    let second_connected =
        match supervisor::connect_or_spawn(&sandbox.app_config, &sandbox.app_data, &sandbox.logs)
            .await
        {
            Outcome::Connected { client, .. } => {
                let ok = client.call(Request::ListAllWorkstreams {}).await.is_ok();
                stop_client_server(&sandbox, client).await;
                ok
            }
            Outcome::Blocked { .. } => false,
        };
    j.guard(
        "the kept older server serves, the failed build is recorded, autostart moves to it, and a second start reuses it",
        first_connected && recorded && autostart_pointed && second_connected,
        json!({
            "connected": first_connected,
            "recorded": recorded,
            "autostartPointed": autostart_pointed,
            "secondConnected": second_connected,
        }),
    );

    j.step(
        "when both the own build and the kept fallback fail with no record, no failed record is left and autostart points back",
    );
    SwapRecord::remove(&sandbox.app_data);
    let bad_build = hyprlayer_server::executable_sha256(&bad_bin).expect("hash broken server");
    kept_server::keep(&sandbox.app_data, OLDER_VERSION, &bad_bin, &bad_build)
        .expect("keep the broken fallback");
    let initial_target = sandbox.root.join("initial-server");
    autostart::point(&sandbox.app_data, &initial_target).expect("seed initial autostart target");
    let both_blocked = matches!(
        supervisor::connect_or_spawn(&sandbox.app_config, &sandbox.app_data, &sandbox.logs).await,
        Outcome::Blocked { .. }
    );
    let no_record = SwapRecord::read(&sandbox.app_data).is_none();
    let autostart_restored =
        autostart::target(&sandbox.app_data).as_deref() == Some(initial_target.as_path());
    let may_update = supervisor::may_update_local(&sandbox.app_data, OLDER_VERSION);
    let _ = std::fs::remove_dir_all(&autostart_dir);
    j.guard(
        "both failures leave no failed record and restore autostart so the profile is not pinned",
        both_blocked && no_record && autostart_restored && may_update,
        json!({
            "blocked": both_blocked,
            "noRecord": no_record,
            "autostartRestored": autostart_restored,
            "mayUpdate": may_update,
        }),
    );

    j.step("any other database error fails immediately without waiting");
    let corrupt_path = sandbox.root.join("corrupt.db");
    std::fs::write(&corrupt_path, b"not a sqlite database\n").expect("write corrupt db");
    let started = Instant::now();
    let corrupt_err = Db::open(&corrupt_path).is_err();
    let elapsed = started.elapsed();
    let failed_fast = elapsed < FAST_DB_FAILURE;
    println!("crash_respawn: corrupt db open returned err={corrupt_err} in {elapsed:?}");
    j.guard(
        "a corrupt database fails at once",
        corrupt_err && failed_fast,
        json!({ "error": corrupt_err, "failedFast": failed_fast }),
    );

    j.finish();
}

// windows: POSIX ftruncate succeeds on mapped files; only Win32 SetEndOfFile rejects a user-mapped section view with SQLITE_IOERR_TRUNCATE.
#[cfg(windows)]
#[test]
fn bounded_wait_on_mapped_shm() {
    let _ = server_binary();
    let sandbox = Sandbox::new();
    sandbox_process_env(&sandbox);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build the test runtime");
    runtime.block_on(async move {
        let (mut victim, client) = Victim::start(&sandbox, "bounded-shm").await;
        drop(client);
        victim.start_crash();
        victim.reap().await;

        let db_path = sandbox.app_data.join("hyprlayer.db");
        let shm_path = sandbox.app_data.join("hyprlayer.db-shm");
        let mapped = shm_map::MappedShm::open(&shm_path);
        let started = Instant::now();
        let res = Db::open(&db_path);
        let elapsed = started.elapsed();
        drop(mapped);
        let is_1546 = matches!(
            res,
            Err(hyprlayer_core::CoreError::Db(rusqlite::Error::SqliteFailure(err, _)))
                if err.extended_code == rusqlite::ffi::SQLITE_IOERR_TRUNCATE
        );
        println!("bounded_wait_on_mapped_shm: is_1546={is_1546}, elapsed={elapsed:?}");
        assert!(
            is_1546,
            "expected SQLITE_IOERR_TRUNCATE while -shm stays mapped"
        );
        assert!(
            elapsed >= Duration::from_secs(4) && elapsed < Duration::from_secs(8),
            "expected bounded retry wait around 5s, got {elapsed:?}"
        );
    });
}

// windows: remote host targets are Linux x86_64 or macOS arm64 and require POSIX sh.
#[cfg(unix)]
#[test]
fn remote_fallback_without_record() {
    use hyprlayer_client::hosts::Host;
    use hyprlayer_client::provision::{self, StopFor};
    use hyprlayer_client::ssh::{PROMPT_TIMEOUT, Ssh, SshSetup};

    let _ = server_binary();
    let sandbox = Sandbox::new();
    sandbox_process_env(&sandbox);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build the test runtime");
    runtime.block_on(async move {
        let remote_home = sandbox.root.join("rh");
        let remote_config = sandbox.root.join("rc");
        let remote_data = sandbox.root.join("rd");
        let remote_logs = sandbox.root.join("rl");
        for dir in [&remote_home, &remote_config, &remote_data, &remote_logs] {
            std::fs::create_dir_all(dir).expect("create remote dir");
        }
        let slots = remote_home.join(".hyprlayer").join("server");
        let autostart_dir = slots.join("autostart");
        std::fs::create_dir_all(&autostart_dir).expect("create remote autostart dir");
        std::fs::write(autostart_dir.join("start"), "#!/bin/sh\n").expect("seed remote launcher");

        let broken_relay = format!(
            "#!/bin/sh\necho '{}: {} (exit status: 1); the server said: broken build' >&2\nexit 1\n",
            hyprlayer_server::RELAY_FAILED,
            hyprlayer_server::RELAY_EXITED,
        );
        let stage_broken = |version: &str| {
            let dir = slots.join(version);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create version dir");
            hyprlayer_core::process::write_executable(&dir.join("hyprlayer-server"), &broken_relay)
                .expect("write broken remote server");
        };
        let stage_working = |version: &str| {
            let dir = slots.join(version);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create version dir");
            hyprlayer_core::process::copy_executable(
                server_binary(),
                &dir.join("hyprlayer-server"),
            )
            .expect("copy working remote server");
        };
        let fake_ssh = sandbox.root.join("remote-ssh");
        hyprlayer_core::process::write_executable(
            &fake_ssh,
            format!(
                "#!/bin/sh\n\
                 for a in \"$@\"; do [ \"$a\" = \"-G\" ] && exit 1; done\n\
                 for last; do :; done\n\
                 unset {}\n\
                 export HOME='{}'\n\
                 export HYPRLAYER_APP_CONFIG_DIR='{}'\n\
                 export HYPRLAYER_APP_DATA_DIR='{}'\n\
                 export HYPRLAYER_LOG_DIR='{}'\n\
                 exec /bin/sh -c \"$last\"\n",
                hyprlayer_core::runtime::agent_control::AGENT_ENV.join(" "),
                remote_home.display(),
                remote_config.display(),
                remote_data.display(),
                remote_logs.display(),
            ),
        )
        .expect("write fake ssh");
        let ssh = Ssh::new(SshSetup {
            program: fake_ssh,
            askpass: None,
            socket_dir: sandbox.given.clone(),
            control_dir: None,
            prompt_timeout: PROMPT_TIMEOUT,
        })
        .batch();
        let host = Host {
            destination: "e2e-remote".into(),
            label: "Remote box".into(),
        };
        let shutdown_remote = |client: Arc<RpcClient>| {
            let data = remote_data.clone();
            async move {
                let socket = hyprlayer_server::socket::socket_path(&data);
                let proc_handle = server_proc::capture(&socket).await;
                client
                    .request_shutdown()
                    .await
                    .expect("stop remote server");
                drop(client);
                let deadline = Instant::now() + SHUTDOWN;
                if let Some(handle) = proc_handle {
                    server_proc::wait_exit(handle, deadline, "remote server").await;
                }
                while Instant::now() < deadline {
                    let socket_gone = hyprlayer_server::socket::connect(&socket).await.is_err();
                    let lock_free = std::fs::OpenOptions::new()
                        .write(true)
                        .open(data.join(".runtime.lock"))
                        .is_ok_and(|file| file.try_lock().is_ok());
                    if socket_gone && lock_free {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                panic!("remote server did not release profile within {SHUTDOWN:?}");
            }
        };

        stage_broken(SERVER_VERSION);
        stage_working(OLDER_VERSION);
        stage_working(REPLACED_VERSION);
        std::fs::write(autostart_dir.join("target"), SERVER_VERSION).expect("seed target");
        let swap_path = slots.join("swap");
        let _ = std::fs::remove_file(&swap_path);

        let noisy_script = "#!/bin/sh\necho 'shell startup banner'\n";
        hyprlayer_core::process::write_executable(
            &slots.join(SERVER_VERSION).join("hyprlayer-server"),
            noisy_script,
        )
        .expect("write noisy remote server");
        match supervisor::connect_remote(&host, &sandbox.app_data, &ssh).await {
            Outcome::Blocked { error, .. } => {
                assert_eq!(error.code, "remote_command_failed");
            }
            Outcome::Connected { .. } => {
                panic!("shell startup noise must not trigger fallback");
            }
        }
        assert!(
            !swap_path.exists(),
            "protocol noise must not write a swap record"
        );
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            SERVER_VERSION
        );

        stage_broken(SERVER_VERSION);
        match supervisor::connect_remote(&host, &sandbox.app_data, &ssh).await {
            Outcome::Connected { client, .. } => {
                assert!(
                    client.call(Request::ListAllWorkstreams {}).await.is_ok(),
                    "remote fallback server answers"
                );
                shutdown_remote(client).await;
            }
            Outcome::Blocked { title, error } => {
                panic!(
                    "expected remote fallback to {OLDER_VERSION}, got {title}: {}: {}",
                    error.code, error.message
                );
            }
        }
        let swap_text = std::fs::read_to_string(&swap_path).expect("remote swap record written");
        let parsed = SwapRecord::parse(&swap_text).expect("valid swap record");
        assert_eq!(parsed.target, SERVER_VERSION);
        assert_eq!(parsed.replaced.as_deref(), Some(OLDER_VERSION));
        assert!(parsed.failed);
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            OLDER_VERSION
        );

        let _ = std::fs::remove_dir_all(slots.join(OLDER_VERSION));
        let _ = std::fs::remove_file(&swap_path);
        std::fs::write(autostart_dir.join("target"), SERVER_VERSION).expect("reset target");
        match supervisor::connect_remote(&host, &sandbox.app_data, &ssh).await {
            Outcome::Blocked { error, .. } => {
                assert_eq!(error.code, "remote_command_failed");
            }
            Outcome::Connected { .. } => {
                panic!("remote must not fall back to {REPLACED_VERSION} below MIN_SERVER_VERSION");
            }
        }
        assert!(
            !swap_path.exists(),
            "no swap record written when only a too-old version is installed"
        );
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            SERVER_VERSION
        );

        stage_broken(OLDER_VERSION);
        let _ = std::fs::remove_file(&swap_path);
        std::fs::write(autostart_dir.join("target"), SERVER_VERSION).expect("reset target");
        match supervisor::connect_remote(&host, &sandbox.app_data, &ssh).await {
            Outcome::Blocked { .. } => {}
            Outcome::Connected { .. } => {
                panic!("expected blocked when both remote builds fail");
            }
        }
        assert!(
            !swap_path.exists(),
            "synthesized remote swap record is removed when fallback fails too"
        );
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            SERVER_VERSION
        );

        stage_working(SERVER_VERSION);
        match supervisor::connect_remote(&host, &sandbox.app_data, &ssh).await {
            Outcome::Connected { client, .. } => {
                assert!(
                    client.call(Request::ListAllWorkstreams {}).await.is_ok(),
                    "own remote build starts once working again"
                );
                shutdown_remote(client).await;
            }
            Outcome::Blocked { title, error } => {
                panic!(
                    "own remote build should start after failed fallback reverted, got {title}: {}: {}",
                    error.code, error.message
                );
            }
        }

        let stage_stop_only = |reported_version: Option<&str>| {
            let dir = slots.join(SERVER_VERSION);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create version dir");
            let status_cmd = match reported_version {
                Some(v) => format!(
                    "out=\"$('{}' status)\" || exit $?; \
                     printf '%s\\n' \"$out\" | sed 's/^version .*/version {v}/'; exit 0",
                    server_binary().display()
                ),
                None => format!(
                    "out=\"$('{}' status)\" || exit $?; \
                     printf '%s\\n' \"$out\" | grep -v '^version '; exit 0",
                    server_binary().display()
                ),
            };
            let script = format!(
                "#!/bin/sh\n\
                 case \"$1\" in\n\
                 status) {status_cmd};;\n\
                 stop) exec '{}' \"$@\";;\n\
                 *) echo '{}: {} (exit status: 1); the server said: broken build' >&2; exit 1;;\n\
                 esac\n",
                server_binary().display(),
                hyprlayer_server::RELAY_FAILED,
                hyprlayer_server::RELAY_EXITED,
            );
            hyprlayer_core::process::write_executable(&dir.join("hyprlayer-server"), &script)
                .expect("write stop-only remote server");
        };
        let start_remote_older = || {
            let bin = slots.join(OLDER_VERSION).join("hyprlayer-server");
            let data = remote_data.clone();
            let config = remote_config.clone();
            let logs = remote_logs.clone();
            async move {
                let mut cmd = std::process::Command::new(&bin);
                cmd.arg("serve")
                    .env("HYPRLAYER_APP_CONFIG_DIR", &config)
                    .env("HYPRLAYER_APP_DATA_DIR", &data)
                    .env("HYPRLAYER_LOG_DIR", &logs)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                for key in hyprlayer_core::runtime::agent_control::AGENT_ENV {
                    cmd.env_remove(key);
                }
                let mut child = cmd.spawn().expect("spawn remote older server");
                let socket = hyprlayer_server::socket::socket_path(&data);
                let started = Instant::now();
                while started.elapsed() < SHUTDOWN {
                    if let Ok(client) = RpcClient::connect_socket(&socket).await {
                        drop(client);
                        return child;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                let _ = child.kill();
                let _ = child.wait();
                panic!("remote older server did not start listening");
            }
        };

        stage_working(OLDER_VERSION);
        let mut older_child = start_remote_older().await;
        let status_out = std::process::Command::new(server_binary())
            .arg("status")
            .env("HYPRLAYER_APP_CONFIG_DIR", &remote_config)
            .env("HYPRLAYER_APP_DATA_DIR", &remote_data)
            .env("HYPRLAYER_LOG_DIR", &remote_logs)
            .output()
            .expect("run real status");
        assert!(status_out.status.success(), "real status exits 0");
        assert!(
            String::from_utf8_lossy(&status_out.stdout)
                .lines()
                .any(|line| line.trim() == format!("version {SERVER_VERSION}")),
            "real status prints running server version: {}",
            String::from_utf8_lossy(&status_out.stdout)
        );

        stage_stop_only(None);
        let _ = std::fs::remove_file(&swap_path);
        std::fs::write(autostart_dir.join("target"), OLDER_VERSION).expect("seed target");
        provision::update(
            &host,
            &sandbox.app_data,
            |_| {},
            &ssh,
            StopFor::Update {
                when_idle: false,
                running: None,
            },
        )
        .await
        .expect("update with unknown running version stops server");
        let _ = older_child.wait();
        let parsed = SwapRecord::parse(
            &std::fs::read_to_string(&swap_path).expect("swap written by update"),
        )
        .expect("valid swap record");
        assert_eq!(parsed.target, SERVER_VERSION);
        assert_eq!(parsed.replaced.as_deref(), Some(OLDER_VERSION));
        assert!(!parsed.failed);
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            SERVER_VERSION
        );
        match supervisor::connect_remote(&host, &sandbox.app_data, &ssh).await {
            Outcome::Connected { client, .. } => {
                assert!(
                    client.call(Request::ListAllWorkstreams {}).await.is_ok(),
                    "rollback after unknown-running update serves"
                );
                shutdown_remote(client).await;
            }
            Outcome::Blocked { title, error } => {
                panic!(
                    "expected rollback to {OLDER_VERSION} after unknown-running update, got {title}: {}: {}",
                    error.code, error.message
                );
            }
        }
        let parsed = SwapRecord::parse(
            &std::fs::read_to_string(&swap_path).expect("swap after rollback"),
        )
        .expect("valid swap record");
        assert!(parsed.failed);
        assert_eq!(parsed.replaced.as_deref(), Some(OLDER_VERSION));
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            OLDER_VERSION
        );

        let mut older_child = start_remote_older().await;
        stage_stop_only(Some(OLDER_VERSION));
        let _ = std::fs::remove_file(&swap_path);
        provision::update(
            &host,
            &sandbox.app_data,
            |_| {},
            &ssh,
            StopFor::Update {
                when_idle: false,
                running: Some(REPLACED_VERSION.to_string()),
            },
        )
        .await
        .expect("update reads live version from status");
        let _ = older_child.wait();
        let parsed = SwapRecord::parse(
            &std::fs::read_to_string(&swap_path).expect("swap written with live version"),
        )
        .expect("valid swap record");
        assert_eq!(
            parsed.replaced.as_deref(),
            Some(OLDER_VERSION),
            "stop_script prefers live running version over stale caller version"
        );

        let mut older_child = start_remote_older().await;
        stage_stop_only(Some("0.10.2"));
        let _ = std::fs::remove_file(&swap_path);
        provision::update(
            &host,
            &sandbox.app_data,
            |_| {},
            &ssh,
            StopFor::Update {
                when_idle: false,
                running: None,
            },
        )
        .await
        .expect("update reads below-minimum live version for refused host");
        let _ = older_child.wait();
        let parsed = SwapRecord::parse(
            &std::fs::read_to_string(&swap_path).expect("swap written for refused host"),
        )
        .expect("valid swap record");
        assert_eq!(
            parsed.replaced.as_deref(),
            Some("0.10.2"),
            "stop_script records the live too-old version when running is None"
        );

        stage_broken(SERVER_VERSION);
        std::fs::write(&swap_path, format!("target={SERVER_VERSION}\n"))
            .expect("seed swap without replaced");
        std::fs::write(autostart_dir.join("target"), SERVER_VERSION).expect("seed target");
        match supervisor::connect_remote(&host, &sandbox.app_data, &ssh).await {
            Outcome::Connected { client, .. } => {
                assert!(
                    client.call(Request::ListAllWorkstreams {}).await.is_ok(),
                    "legacy swap record without replaced still recovers via newest_older_usable"
                );
                shutdown_remote(client).await;
            }
            Outcome::Blocked { title, error } => {
                panic!(
                    "expected recovery from swap record without replaced, got {title}: {}: {}",
                    error.code, error.message
                );
            }
        }
        let parsed = SwapRecord::parse(
            &std::fs::read_to_string(&swap_path).expect("swap after recovery"),
        )
        .expect("valid swap record");
        assert!(parsed.failed);
        assert_eq!(parsed.replaced.as_deref(), Some(OLDER_VERSION));
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            OLDER_VERSION
        );

        std::fs::write(&swap_path, format!("target={SERVER_VERSION}\nfailed\n"))
            .expect("seed stuck #732 swap without replaced");
        std::fs::write(autostart_dir.join("target"), SERVER_VERSION).expect("seed target");
        match supervisor::connect_remote(&host, &sandbox.app_data, &ssh).await {
            Outcome::Connected { client, .. } => {
                assert!(
                    client.call(Request::ListAllWorkstreams {}).await.is_ok(),
                    "host already stuck by #732 recovers via newest_older_usable"
                );
                shutdown_remote(client).await;
            }
            Outcome::Blocked { title, error } => {
                panic!(
                    "expected recovery from already-failed swap without replaced, got {title}: {}: {}",
                    error.code, error.message
                );
            }
        }
        let parsed = SwapRecord::parse(
            &std::fs::read_to_string(&swap_path).expect("swap after stuck recovery"),
        )
        .expect("valid swap record");
        assert!(parsed.failed);
        assert_eq!(parsed.replaced.as_deref(), Some(OLDER_VERSION));
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            OLDER_VERSION
        );
    });
}

// windows: remote host targets are Linux x86_64 or macOS arm64 and require POSIX sh.
#[cfg(unix)]
#[test]
fn remote_slow_start_and_busy_do_not_fall_back() {
    use hyprlayer_client::hosts::Host;
    use hyprlayer_client::ssh::{PROMPT_TIMEOUT, Ssh, SshSetup};

    let _ = server_binary();
    let sandbox = Sandbox::new();
    sandbox_process_env(&sandbox);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build the test runtime");
    runtime.block_on(async move {
        let remote_home = sandbox.root.join("rh");
        let remote_config = sandbox.root.join("rc");
        let remote_data = sandbox.root.join("rd");
        let remote_logs = sandbox.root.join("rl");
        for dir in [&remote_home, &remote_config, &remote_data, &remote_logs] {
            std::fs::create_dir_all(dir).expect("create remote dir");
        }
        let slots = remote_home.join(".hyprlayer").join("server");
        let autostart_dir = slots.join("autostart");
        std::fs::create_dir_all(&autostart_dir).expect("create remote autostart dir");
        std::fs::write(autostart_dir.join("start"), "#!/bin/sh\n").expect("seed remote launcher");
        let swap_path = slots.join("swap");
        let older_started = slots.join("older-started");

        let stage_real = |version: &str| {
            let dir = slots.join(version);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create version dir");
            hyprlayer_core::process::copy_executable(
                server_binary(),
                &dir.join("hyprlayer-server"),
            )
            .expect("copy real remote server");
        };
        let older_dir = slots.join(OLDER_VERSION);
        std::fs::create_dir_all(&older_dir).expect("create older dir");
        hyprlayer_core::process::write_executable(
            &older_dir.join("hyprlayer-server"),
            format!(
                "#!/bin/sh\ntouch '{}'\nexec '{}' \"$@\"\n",
                older_started.display(),
                server_binary().display()
            ),
        )
        .expect("write marker older server");

        let env_file = sandbox.root.join("remote-env.sh");
        let set_remote_env = |relay_wait_ms: u64, start_delay_ms: u64| {
            std::fs::write(
                &env_file,
                format!(
                    "export HYPRLAYER_RELAY_WAIT_MS={relay_wait_ms}\n\
                     export HYPRLAYER_SERVER_START_DELAY_MS={start_delay_ms}\n"
                ),
            )
            .expect("write remote env");
        };
        let fake_ssh = sandbox.root.join("remote-ssh");
        hyprlayer_core::process::write_executable(
            &fake_ssh,
            format!(
                "#!/bin/sh\n\
                 for a in \"$@\"; do [ \"$a\" = \"-G\" ] && exit 1; done\n\
                 for last; do :; done\n\
                 unset {}\n\
                 export HOME='{}'\n\
                 export HYPRLAYER_APP_CONFIG_DIR='{}'\n\
                 export HYPRLAYER_APP_DATA_DIR='{}'\n\
                 export HYPRLAYER_LOG_DIR='{}'\n\
                 [ -f '{}' ] && . '{}'\n\
                 exec /bin/sh -c \"$last\"\n",
                hyprlayer_core::runtime::agent_control::AGENT_ENV.join(" "),
                remote_home.display(),
                remote_config.display(),
                remote_data.display(),
                remote_logs.display(),
                env_file.display(),
                env_file.display(),
            ),
        )
        .expect("write fake ssh");
        let ssh = Ssh::new(SshSetup {
            program: fake_ssh,
            askpass: None,
            socket_dir: sandbox.given.clone(),
            control_dir: None,
            prompt_timeout: PROMPT_TIMEOUT,
        })
        .batch();
        let host = Host {
            destination: "e2e-slow".into(),
            label: "Slow remote box".into(),
        };
        let stop_remote_server = || {
            let data = remote_data.clone();
            let config = remote_config.clone();
            let logs = remote_logs.clone();
            async move {
                let socket = hyprlayer_server::socket::socket_path(&data);
                let deadline = Instant::now() + Duration::from_secs(15);
                let mut proc_handle = None;
                while Instant::now() < deadline {
                    if let Ok(client) = RpcClient::connect_socket(&socket).await {
                        proc_handle = server_proc::capture(&socket).await;
                        let _ = client.request_shutdown().await;
                        drop(client);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                let _ = std::process::Command::new(server_binary())
                    .arg("stop")
                    .env("HYPRLAYER_APP_CONFIG_DIR", &config)
                    .env("HYPRLAYER_APP_DATA_DIR", &data)
                    .env("HYPRLAYER_LOG_DIR", &logs)
                    .output();
                let wait_end = Instant::now() + SHUTDOWN;
                if let Some(handle) = proc_handle {
                    server_proc::wait_exit(handle, wait_end, "slow remote server").await;
                }
                while Instant::now() < wait_end {
                    let socket_gone = hyprlayer_server::socket::connect(&socket).await.is_err();
                    let lock_free = std::fs::OpenOptions::new()
                        .write(true)
                        .open(data.join(".runtime.lock"))
                        .map_or(true, |file| file.try_lock().is_ok());
                    if socket_gone && lock_free {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                panic!("remote server did not stop cleanly");
            }
        };

        stage_real(SERVER_VERSION);
        set_remote_env(1000, 3000);
        let _ = std::fs::remove_file(&swap_path);
        let _ = std::fs::remove_file(&older_started);
        std::fs::write(autostart_dir.join("target"), SERVER_VERSION).expect("seed target");

        let probe = supervisor::probe_remote(&host, &sandbox.app_data, &ssh).await;
        assert!(!probe.ok, "slow start times out probe_remote");
        assert_eq!(
            probe.error.as_ref().map(|e| e.code.as_str()),
            Some("remote_command_failed"),
            "slow start reports remote_command_failed, not remote_cli_missing: {:?}",
            probe.error
        );
        assert!(
            !swap_path.exists(),
            "slow start must not write a swap record"
        );
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            SERVER_VERSION
        );
        assert!(
            !older_started.exists(),
            "slow start must not launch a fallback server beside the starting one"
        );

        set_remote_env(10000, 0);
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut recovered = false;
        while Instant::now() < deadline {
            if supervisor::probe_remote(&host, &sandbox.app_data, &ssh)
                .await
                .ok
            {
                recovered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(recovered, "slow-starting remote server finishes and serves");
        assert!(!older_started.exists(), "fallback server was never started");
        stop_remote_server().await;

        let unfailed = SwapRecord {
            target: SERVER_VERSION.to_string(),
            replaced: Some(OLDER_VERSION.to_string()),
            path: None,
            failed: false,
        };
        std::fs::write(&swap_path, unfailed.render()).expect("seed unfailed swap");
        std::fs::write(autostart_dir.join("target"), SERVER_VERSION).expect("seed target");
        set_remote_env(1000, 3000);
        let probe = supervisor::probe_remote(&host, &sandbox.app_data, &ssh).await;
        assert!(!probe.ok);
        assert_eq!(
            SwapRecord::parse(&std::fs::read_to_string(&swap_path).expect("read swap")),
            Some(unfailed.clone()),
            "slow start leaves an existing unfailed swap record unchanged"
        );
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            SERVER_VERSION
        );
        assert!(!older_started.exists());
        stop_remote_server().await;

        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(remote_data.join(".runtime.lock"))
            .expect("open remote runtime lock");
        lock_file.lock().expect("hold remote runtime lock");

        let _ = std::fs::remove_file(&swap_path);
        std::fs::write(autostart_dir.join("target"), SERVER_VERSION).expect("seed target");
        set_remote_env(1200, 0);
        let probe = supervisor::probe_remote(&host, &sandbox.app_data, &ssh).await;
        assert!(!probe.ok);
        assert_eq!(
            probe.error.as_ref().map(|e| e.code.as_str()),
            Some("remote_command_failed"),
            "runtime_in_use timeout reports remote_command_failed: {:?}",
            probe.error
        );
        assert!(!swap_path.exists(), "runtime_in_use writes no swap record");
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            SERVER_VERSION
        );
        assert!(!older_started.exists(), "runtime_in_use starts no fallback");

        std::fs::write(&swap_path, unfailed.render()).expect("seed unfailed swap");
        let probe = supervisor::probe_remote(&host, &sandbox.app_data, &ssh).await;
        assert!(!probe.ok);
        assert_eq!(
            SwapRecord::parse(&std::fs::read_to_string(&swap_path).expect("read swap")),
            Some(unfailed),
            "runtime_in_use leaves existing swap record unchanged"
        );
        assert_eq!(
            std::fs::read_to_string(autostart_dir.join("target")).expect("read autostart target"),
            SERVER_VERSION
        );
        assert!(!older_started.exists());
        drop(lock_file);

        let _ = std::fs::remove_file(&swap_path);
        let server_slot_bin = slots.join(SERVER_VERSION).join("hyprlayer-server");
        let _ = std::fs::remove_file(&server_slot_bin);
        hyprlayer_core::process::write_executable(&server_slot_bin, "#!/bin/sh\nexit 0\n")
            .expect("write clean-eof relay");
        let probe = supervisor::probe_remote(&host, &sandbox.app_data, &ssh).await;
        assert!(!probe.ok);
        assert!(
            !swap_path.exists(),
            "stopping-server EOF writes no swap record"
        );
        assert!(!older_started.exists());

        let _ = std::fs::remove_file(&server_slot_bin);
        hyprlayer_core::process::write_executable(
            &server_slot_bin,
            format!(
                "#!/bin/sh\necho '{}: Connection reset by peer (os error 104)' >&2\nexit 1\n",
                hyprlayer_server::RELAY_FAILED
            ),
        )
        .expect("write reset relay");
        let probe = supervisor::probe_remote(&host, &sandbox.app_data, &ssh).await;
        assert!(!probe.ok);
        assert!(
            !swap_path.exists(),
            "indistinguishable relay error writes no swap record"
        );
        assert!(!older_started.exists());
    });
}

#[test]
fn local_slow_start_without_record_keeps_running() {
    let bin = server_binary().to_path_buf();
    let sandbox = Sandbox::new();
    sandbox_process_env(&sandbox);
    // SAFETY: nextest runs each test in its own process, and this runs before the Tokio runtime spawns any thread.
    unsafe {
        std::env::set_var("HYPRLAYER_SERVER_BIN", &bin);
        std::env::set_var("HYPRLAYER_SPAWN_WAIT_MS", "1000");
        std::env::set_var("HYPRLAYER_SERVER_START_DELAY_MS", "3000");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build the test runtime");
    runtime.block_on(async move {
        let build = hyprlayer_server::executable_sha256(&bin).expect("hash server binary");
        kept_server::keep(&sandbox.app_data, OLDER_VERSION, &bin, &build)
            .expect("keep older server");
        let launcher = autostart::launcher(&sandbox.app_data);
        std::fs::create_dir_all(launcher.parent().expect("autostart dir"))
            .expect("create autostart dir");
        std::fs::write(&launcher, "#!/bin/sh\n").expect("seed autostart launcher");
        let initial_target = sandbox.root.join("initial-local-server");
        autostart::point(&sandbox.app_data, &initial_target).expect("seed autostart target");
        SwapRecord::remove(&sandbox.app_data);

        let outcome =
            supervisor::connect_or_spawn(&sandbox.app_config, &sandbox.app_data, &sandbox.logs)
                .await;
        assert!(
            matches!(outcome, Outcome::Blocked { .. }),
            "local slow start times out cleanly without falling back"
        );
        assert!(
            SwapRecord::read(&sandbox.app_data).is_none(),
            "local slow start without a record writes no swap record"
        );
        assert_eq!(
            autostart::target(&sandbox.app_data).as_deref(),
            Some(initial_target.as_path()),
            "local slow start leaves autostart target unchanged"
        );

        let deadline = Instant::now() + Duration::from_secs(15);
        let client = loop {
            if let Ok(client) = RpcClient::connect_socket(&sandbox.socket()).await {
                break client;
            }
            assert!(
                Instant::now() < deadline,
                "slow-starting local server was killed instead of left running to finish startup"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert!(
            client.call(Request::ListAllWorkstreams {}).await.is_ok(),
            "still-running local server answers once its slow startup finishes"
        );
        stop_client_server(&sandbox, client).await;
    });
}
