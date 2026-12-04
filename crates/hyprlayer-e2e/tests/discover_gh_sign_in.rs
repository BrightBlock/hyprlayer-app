//! Discover lists the user's repositories as soon as `gh` can answer: installed and signed in
//! while the server runs, with nobody restarting it or pressing Re-detect.
#![cfg(unix)] // windows: not yet ported: its stub gh is a `#!/bin/sh` script

use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;

const GH: &str = r#"#!/bin/sh
if [ "$1" = --version ]; then echo "gh version 2.81.0 (2026-01-01)"; exit 0; fi
if [ -f "$0.signed-in" ]; then
  echo '[{"full_name":"e2e/aurora","html_url":"https://github.com/e2e/aurora"}]'
  exit 0
fi
echo "To get started with GitHub CLI, please run:  gh auth login" >&2
exit 4
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discover_gh_sign_in() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("discover_gh_sign_in", &sandbox);

    j.step("Discover is empty while gh is not installed");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    expect_repos(&mut j, &client, "no gh, no repositories", &[]).await;

    j.step("gh is installed while the server runs, not yet signed in");
    let gh = sandbox.install_absent("gh", GH);
    expect_repos(&mut j, &client, "signed out, no repositories", &[]).await;

    j.step("the user signs in and Discover reads again");
    let signed_in = gh.with_file_name("gh.signed-in");
    std::fs::write(&signed_in, "").expect("sign in");
    expect_repos(
        &mut j,
        &client,
        "the repositories are listed",
        &["e2e/aurora"],
    )
    .await;

    j.step("signing out and back in is seen both ways");
    std::fs::remove_file(&signed_in).expect("sign out");
    expect_repos(&mut j, &client, "signed out again", &[]).await;
    std::fs::write(&signed_in, "").expect("sign back in");
    expect_repos(&mut j, &client, "listed again", &["e2e/aurora"]).await;

    j.finish();
}

async fn expect_repos(j: &mut Journey, client: &RpcClient, guard: &str, expected: &[&str]) {
    let repos = j
        .call(client, Request::ListRecentRepos {})
        .await
        .expect("list_recent_repos");
    let names: Vec<String> = repos
        .as_array()
        .into_iter()
        .flatten()
        .map(|repo: &Value| text(repo, "/nameWithOwner"))
        .collect();
    j.guard(guard, names == expected, json!({ "repos": names }));
}
