use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_core::{Harness, SessionEvent};
use hyprlayer_e2e::agent_stub::{lines, set_level};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value};
use hyprlayer_e2e::{codex_lead_stub, goal_stub, json, symlinks, text};
use hyprlayer_server::client::RpcClient;

const IO: Duration = Duration::from_secs(30);
const REFUSE_LINK: &str = "HYPRLAYER_REFUSE_LEAD_CODEX_LINK";
const USERS_LOGIN: &str = r#"{"stand-in":"the user's"}"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lead_codex_sign_in() {
    let mut sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let users = sandbox.home.join(".codex").join("auth.json");
    std::fs::create_dir_all(users.parent().expect("the user's codex home")).expect("make it");
    std::fs::write(&users, USERS_LOGIN).expect("the user's sign-in");
    let repos = ["demo", "second", "third"]
        .map(|name| sandbox.fixture_repo(name, &[("README.md", "# demo\n")]));
    sandbox.set_env(REFUSE_LINK, "1");
    let own_home = sandbox.app_data.join("codex-lead-sign-in");
    let mut j = Journey::new("lead_codex_sign_in", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let first = onboard_and_import(&mut j, &c, &sandbox, &repos[0]).await;
    let second = import(&mut j, &c, &sandbox, &repos[1]).await;
    let third = import(&mut j, &c, &sandbox, &repos[2]).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;

    j.step("a claude Lead moves to codex, whose own sign-in is not made yet");
    let claude = message_lead(&mut j, &c, &first, "E2E_LEAD")
        .await
        .expect("a claude Lead");
    j.alias(&claude, "$CLAUDE_LEAD");
    turns_done(&c, &claude, 1).await;
    set_harness(&mut j, &c, &first, Harness::Codex).await;
    let refused = message_lead(&mut j, &c, &first, "E2E_FIRST").await;
    let refusal = json!({
        "code": refused.as_ref().err(),
        "claudeSits": seated(&mut j, &c, &first).await == claude,
        "claudeLive": live(&c, &claude).await,
        "logins": codex_lead_stub::logins(&sandbox).len(),
        "usersKept": kept(&users),
    });
    j.guard(
        "the message is refused for want of the Lead's own sign-in, and the claude Lead stays",
        refusal
            == json!({ "code": "lead_codex_signed_out", "claudeSits": true, "claudeLive": true, "logins": 0, "usersKept": true }),
        refusal.clone(),
    );

    j.step("the person signs in once and sends again");
    let exit = sign_in(&c).await;
    let codex = message_lead(&mut j, &c, &first, "E2E_FIRST")
        .await
        .expect("a codex Lead");
    j.alias(&codex, "$CODEX_LEAD");
    turns_done(&c, &codex, 1).await;
    let started = json!({
        "exit": exit,
        "login": login_shapes(&sandbox, &own_home),
        "home": same_place(&launch_home(&sandbox, &codex), &own_home),
        "turns": turn_count(&c, &codex).await,
        "status": status(&mut j, &c, &codex).await,
        "usersKept": kept(&users),
    });
    j.guard(
        "codex signs in to the Lead's own home and nowhere else, and the Lead runs there",
        started
            == json!({ "exit": 0, "login": [{ "own": true, "file": true, "ended": null }], "home": true, "turns": 1, "status": { "own": true, "signedIn": true }, "usersKept": true }),
        started.clone(),
    );

    j.step("the Lead is stopped, then the server restarts, and it is messaged after each");
    stop(&mut j, &c, &codex).await;
    let again = message_lead(&mut j, &c, &first, "E2E_AGAIN").await;
    turns_done(&c, &codex, 2).await;
    server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let after = message_lead(&mut j, &c, &first, "E2E_RESTARTED").await;
    turns_done(&c, &codex, 3).await;
    let relaunched = json!({
        "sameLead": [again.as_ref() == Ok(&codex), after.as_ref() == Ok(&codex)],
        "turns": turn_count(&c, &codex).await,
        "logins": codex_lead_stub::logins(&sandbox).len(),
    });
    j.guard(
        "it resumes its conversation each time with no new sign-in",
        relaunched == json!({ "sameLead": [true, true], "turns": 3, "logins": 1 }),
        relaunched.clone(),
    );

    j.step("a second project starts its codex Lead");
    set_harness(&mut j, &c, &second, Harness::Codex).await;
    let other = message_lead(&mut j, &c, &second, "E2E_SECOND")
        .await
        .expect("a second codex Lead");
    j.alias(&other, "$SECOND_LEAD");
    turns_done(&c, &other, 1).await;
    let shared = json!({
        "home": same_place(&launch_home(&sandbox, &other), &own_home),
        "logins": codex_lead_stub::logins(&sandbox).len(),
    });
    j.guard(
        "it uses the same sign-in",
        shared == json!({ "home": true, "logins": 1 }),
        shared.clone(),
    );

    j.step("the first project replaces its codex Lead, and the old one is deleted");
    set_harness(&mut j, &c, &first, Harness::Claude).await;
    let between = message_lead(&mut j, &c, &first, "E2E_BETWEEN")
        .await
        .expect("a claude Lead again");
    j.alias(&between, "$CLAUDE_BETWEEN");
    turns_done(&c, &between, 1).await;
    stopped(&c, &codex).await;
    c.set_session_archived(codex.clone(), true)
        .await
        .expect("archive the old Lead");
    c.delete_session(codex.clone())
        .await
        .expect("delete the old Lead");
    set_harness(&mut j, &c, &first, Harness::Codex).await;
    let next = message_lead(&mut j, &c, &first, "E2E_NEXT")
        .await
        .expect("the next codex Lead");
    j.alias(&next, "$NEXT_LEAD");
    turns_done(&c, &next, 1).await;
    let replaced = json!({
        "newLead": next != codex,
        "home": same_place(&launch_home(&sandbox, &next), &own_home),
        "logins": codex_lead_stub::logins(&sandbox).len(),
    });
    j.guard(
        "the new Lead uses the sign-in the deleted one used",
        replaced == json!({ "newLead": true, "home": true, "logins": 1 }),
        replaced.clone(),
    );

    j.step("the Lead's sign-in expires mid-conversation");
    codex_lead_stub::expire_sign_in(&sandbox);
    let expired = message_lead(&mut j, &c, &first, "E2E_AFTER_EXPIRY").await;
    turns_done(&c, &next, 2).await;
    let asked = asks_for_sign_in(&c, &next).await;
    let exit = sign_in(&c).await;
    let restarted = c
        .restart_session_stream(next.clone(), None, None, None)
        .await
        .expect("restart the Lead");
    let resent = message_lead(&mut j, &c, &first, "E2E_AFTER_EXPIRY").await;
    turns_done(&c, &next, 3).await;
    drop(restarted);
    let renewed = json!({
        "reached": [expired.as_ref() == Ok(&next), resent.as_ref() == Ok(&next)],
        "asked": asked,
        "askedAfter": asks_for_sign_in(&c, &next).await,
        "exit": exit,
        "logins": login_shapes(&sandbox, &own_home),
        "usersKept": kept(&users),
    });
    j.guard(
        "its turn asks for a sign-in, and signing in again ends only the Lead's old one",
        renewed
            == json!({ "reached": [true, true], "asked": true, "askedAfter": false, "exit": 0, "logins": [{ "own": true, "file": true, "ended": null }, { "own": true, "file": true, "ended": "its own" }], "usersKept": true }),
        renewed.clone(),
    );

    j.step("the Lead's sign-in is gone when a stopped Lead is messaged");
    stop(&mut j, &c, &next).await;
    std::fs::remove_file(own_home.join("auth.json")).expect("sign the stand-in out");
    let refused = message_lead(&mut j, &c, &first, "E2E_SIGNED_OUT").await;
    let out = status(&mut j, &c, &next).await;
    let sits = seated(&mut j, &c, &first).await == next;
    let exit = sign_in(&c).await;
    let resent = message_lead(&mut j, &c, &first, "E2E_SIGNED_OUT").await;
    turns_done(&c, &next, 4).await;
    let signed_out = json!({
        "code": refused.as_ref().err(),
        "status": out,
        "leadSits": sits,
        "exit": exit,
        "resent": resent.as_ref() == Ok(&next),
        "turns": turn_count(&c, &next).await,
    });
    j.guard(
        "the message is refused, the Lead stays, and it resumes once signed in",
        signed_out
            == json!({ "code": "lead_codex_signed_out", "status": { "own": true, "signedIn": false }, "leadSits": true, "exit": 0, "resent": true, "turns": 4 }),
        signed_out.clone(),
    );

    j.step("links work from now on, as after turning on Developer Mode");
    server.shutdown(&c).await;
    sandbox.set_env(REFUSE_LINK, "0");
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let logins = codex_lead_stub::logins(&sandbox).len();
    let kept_on = message_lead(&mut j, &c, &first, "E2E_LINKS_WORK").await;
    turns_done(&c, &next, 5).await;
    set_harness(&mut j, &c, &third, Harness::Codex).await;
    let linked = message_lead(&mut j, &c, &third, "E2E_THIRD")
        .await
        .expect("a codex Lead with links");
    j.alias(&linked, "$LINKED_LEAD");
    turns_done(&c, &linked, 1).await;
    let link = launch_home(&sandbox, &linked).join("auth.json");
    let both = json!({
        "keptOn": kept_on.as_ref() == Ok(&next),
        "keptTurns": turn_count(&c, &next).await,
        "keptHome": same_place(&launch_home(&sandbox, &next), &own_home),
        "newFollowsUser": std::fs::read_link(&link).is_ok_and(|to| to == users),
        "newStatus": status(&mut j, &c, &linked).await,
        "newLogins": codex_lead_stub::logins(&sandbox).len() - logins,
        "ownKept": own_home.join("auth.json").is_file(),
        "usersKept": kept(&users),
    });
    j.guard(
        "a Lead with a conversation keeps its own sign-in, a new one uses the user's, and both stay signed in",
        both == json!({ "keptOn": true, "keptTurns": 5, "keptHome": true, "newFollowsUser": true, "newStatus": { "own": false, "signedIn": false }, "newLogins": 0, "ownKept": true, "usersKept": true }),
        both.clone(),
    );

    j.step("links are refused again, as after turning Developer Mode off");
    server.shutdown(&c).await;
    sandbox.set_env(REFUSE_LINK, "1");
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let still = message_lead(&mut j, &c, &third, "E2E_LINK_KEPT").await;
    turns_done(&c, &linked, 2).await;
    let good_link = json!({
        "sameLead": still.as_ref() == Ok(&linked),
        "turns": turn_count(&c, &linked).await,
        "followsUser": std::fs::read_link(&link).is_ok_and(|to| to == users),
        "status": status(&mut j, &c, &linked).await,
        "logins": codex_lead_stub::logins(&sandbox).len() - logins,
    });
    j.guard(
        "a Lead whose link is already made keeps the user's sign-in and is asked for nothing",
        good_link
            == json!({ "sameLead": true, "turns": 2, "followsUser": true, "status": { "own": false, "signedIn": false }, "logins": 0 }),
        good_link.clone(),
    );

    j.step("signing in again while the shared home already has a working login");
    let logins_before = codex_lead_stub::logins(&sandbox).len();
    let exit = sign_in(&c).await;
    let redundant = json!({
        "exit": exit,
        "newLogins": codex_lead_stub::logins(&sandbox).len() - logins_before,
        "ownKept": own_home.join("auth.json").is_file(),
        "usersKept": kept(&users),
    });
    j.guard(
        "it starts no second codex login and leaves the working login intact",
        redundant == json!({ "exit": 0, "newLogins": 0, "ownKept": true, "usersKept": true }),
        redundant.clone(),
    );

    j.step("two clients open sign-in at once, and a vanished client never blocks the next");
    std::fs::remove_file(own_home.join("auth.json")).expect("sign the stand-in out");
    codex_lead_stub::set_control(&sandbox, "login-hold");
    let logins_before = codex_lead_stub::logins(&sandbox).len();
    let vanished = server.client();
    let (vanished_tid, vanished_stream, _vanished_term) = vanished
        .spawn_lead_codex_sign_in_stream(100, 30)
        .await
        .expect("start the first attempt");
    wait_for_logins(&sandbox, logins_before + 1).await;
    let _ = vanished.cancel_stream(vanished_stream).await;
    drop(_vanished_term);
    drop(vanished);
    last_login_ended(&sandbox).await;

    let (first_tid, _first_stream, mut first_term) = c
        .spawn_lead_codex_sign_in_stream(100, 30)
        .await
        .expect("start after the vanished client");
    wait_for_logins(&sandbox, logins_before + 2).await;
    let joiner = server.client();
    let (joined_tid, joined_stream, joined_term) = joiner
        .spawn_lead_codex_sign_in_stream(100, 30)
        .await
        .expect("join the running sign-in");
    let _ = joiner.cancel_stream(joined_stream).await;
    drop(joined_term);
    let (rejoined_tid, _rejoined_stream, mut rejoined_term) = joiner
        .spawn_lead_codex_sign_in_stream(100, 30)
        .await
        .expect("rejoin the still-running sign-in");
    let logins_while_shared = codex_lead_stub::logins(&sandbox).len() - logins_before;
    codex_lead_stub::clear_control(&sandbox, "login-hold");
    let first_exit = wait_exit(&mut first_term).await;
    let rejoined_exit = wait_exit(&mut rejoined_term).await;
    let concurrent = json!({
        "freshAfterVanish": first_tid != vanished_tid,
        "joinedSame": joined_tid == first_tid && rejoined_tid == first_tid,
        "logins": logins_while_shared,
        "exits": [first_exit, rejoined_exit],
        "afterTotal": codex_lead_stub::logins(&sandbox).len() - logins_before,
        "ownKept": own_home.join("auth.json").is_file(),
    });
    j.guard(
        "the vanished attempt is cleared, concurrent callers join one terminal, and closing one keeps it running",
        concurrent
            == json!({ "freshAfterVanish": true, "joinedSame": true, "logins": 2, "exits": [0, 0], "afterTotal": 2, "ownKept": true }),
        concurrent.clone(),
    );

    j.step("a stale auth error from another Lead does not revoke a newer login after restart");
    message_lead(&mut j, &c, &first, "E2E_R1_WARM_A")
        .await
        .expect("warm A");
    turns_done(&c, &next, 6).await;
    message_lead(&mut j, &c, &second, "E2E_R1_WARM_B")
        .await
        .expect("warm B");
    turns_done(&c, &other, 2).await;
    codex_lead_stub::expire_sign_in(&sandbox);
    message_lead(&mut j, &c, &first, "E2E_R1_EXPIRE_A")
        .await
        .expect("expire A");
    turns_done(&c, &next, 7).await;
    message_lead(&mut j, &c, &second, "E2E_R1_EXPIRE_B")
        .await
        .expect("expire B");
    turns_done(&c, &other, 3).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    let logins_before = codex_lead_stub::logins(&sandbox).len();
    let sign_in_exit = sign_in(&c).await;
    let restarted = c
        .restart_session_stream(next.clone(), None, None, None)
        .await
        .expect("restart A");
    message_lead(&mut j, &c, &first, "E2E_R1_AFTER_A")
        .await
        .expect("after A");
    turns_done(&c, &next, 8).await;
    drop(restarted);
    server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let logins_after_restart = codex_lead_stub::logins(&sandbox).len();
    let stale_card_exit = sign_in(&c).await;
    let status_after = status(&mut j, &c, &other).await;
    let route1 = json!({
        "signInExit": sign_in_exit,
        "signInLogins": logins_after_restart - logins_before,
        "staleCardExit": stale_card_exit,
        "staleCardLogins": codex_lead_stub::logins(&sandbox).len() - logins_after_restart,
        "status": status_after,
        "ownKept": own_home.join("auth.json").is_file(),
    });
    j.guard(
        "an older Lead's stale auth error after restart never starts codex login over a newer login",
        route1
            == json!({
                "signInExit": 0,
                "signInLogins": 1,
                "staleCardExit": 0,
                "staleCardLogins": 0,
                "status": { "own": true, "signedIn": true },
                "ownKept": true,
            }),
        route1.clone(),
    );

    j.step(
        "cancelling sign-in after it saves the login does not cause the next press to replace it",
    );
    message_lead(&mut j, &c, &first, "E2E_R2_WARM")
        .await
        .expect("warm R2");
    turns_done(&c, &next, 9).await;
    codex_lead_stub::expire_sign_in(&sandbox);
    message_lead(&mut j, &c, &first, "E2E_R2_EXPIRE")
        .await
        .expect("expire R2");
    turns_done(&c, &next, 10).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    let auth_path = own_home.join("auth.json");
    let mtime_before = std::fs::metadata(&auth_path)
        .ok()
        .and_then(|meta| meta.modified().ok());
    codex_lead_stub::set_control(&sandbox, "login-hold-after-save");
    let logins_before = codex_lead_stub::logins(&sandbox).len();
    let cancelled = server.client();
    let (_, cancel_stream, cancel_term) = cancelled
        .spawn_lead_codex_sign_in_stream(100, 30)
        .await
        .expect("start sign-in that saves then cancels");
    wait_for_auth_newer(&auth_path, mtime_before).await;
    let _ = cancelled.cancel_stream(cancel_stream).await;
    drop(cancel_term);
    drop(cancelled);
    last_login_ended(&sandbox).await;
    codex_lead_stub::clear_control(&sandbox, "login-hold-after-save");
    let status_after_cancel = status(&mut j, &c, &next).await;
    let next_press_exit = sign_in(&c).await;
    let route2 = json!({
        "status": status_after_cancel,
        "nextPressExit": next_press_exit,
        "newLogins": codex_lead_stub::logins(&sandbox).len() - logins_before,
        "ownKept": auth_path.is_file(),
    });
    j.guard(
        "a login saved before cancel stays signed in and the next press starts no second codex login",
        route2
            == json!({
                "status": { "own": true, "signedIn": true },
                "nextPressExit": 0,
                "newLogins": 1,
                "ownKept": true,
            }),
        route2.clone(),
    );

    j.step("a late auth error from an older Lead process does not revoke a newer login");
    let restarted = c
        .restart_session_stream(next.clone(), None, None, None)
        .await
        .expect("restart A for R3");
    message_lead(&mut j, &c, &first, "E2E_R3_WARM_A")
        .await
        .expect("warm R3 A");
    turns_done(&c, &next, 11).await;
    drop(restarted);
    message_lead(&mut j, &c, &second, "E2E_R3_WARM_B")
        .await
        .expect("warm R3 B");
    turns_done(&c, &other, 4).await;
    codex_lead_stub::expire_sign_in(&sandbox);
    message_lead(&mut j, &c, &first, "E2E_R3_EXPIRE_A")
        .await
        .expect("expire R3 A");
    turns_done(&c, &next, 12).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    let logins_before = codex_lead_stub::logins(&sandbox).len();
    let sign_in_exit = sign_in(&c).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    codex_lead_stub::expire_sign_in(&sandbox);
    message_lead(&mut j, &c, &second, "E2E_R3_OLD_B_FAILS")
        .await
        .expect("old B fails");
    turns_done(&c, &other, 5).await;
    codex_lead_stub::clear_control(&sandbox, "expired");
    let status_before_restart = status(&mut j, &c, &next).await;
    let press_before_restart = sign_in(&c).await;
    let logins_before_restart = codex_lead_stub::logins(&sandbox).len() - logins_before;
    server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let status_after_restart = status(&mut j, &c, &next).await;
    let press_after_restart = sign_in(&c).await;
    let logins_after_restart = codex_lead_stub::logins(&sandbox).len() - logins_before;
    let route3 = json!({
        "signInExit": sign_in_exit,
        "statusBefore": status_before_restart,
        "pressBefore": press_before_restart,
        "loginsBefore": logins_before_restart,
        "statusAfter": status_after_restart,
        "pressAfter": press_after_restart,
        "loginsAfter": logins_after_restart,
    });
    j.guard(
        "a failure from an older Lead process never marks a newer shared login rejected",
        route3
            == json!({
                "signInExit": 0,
                "statusBefore": { "own": true, "signedIn": true },
                "pressBefore": 0,
                "loginsBefore": 1,
                "statusAfter": { "own": true, "signedIn": true },
                "pressAfter": 0,
                "loginsAfter": 1,
            }),
        route3.clone(),
    );

    j.step("a token refresh before refusal still gets a sign-in by the second press");
    message_lead(&mut j, &c, &first, "E2E_REFRESH_WARM")
        .await
        .expect("warm refresh");
    turns_done(&c, &next, 13).await;
    codex_lead_stub::expire_sign_in(&sandbox);
    codex_lead_stub::set_control(&sandbox, "refresh-on-unauthorized");
    message_lead(&mut j, &c, &first, "E2E_REFRESH_FAIL_1")
        .await
        .expect("refresh fail 1");
    turns_done(&c, &next, 14).await;
    let logins_before = codex_lead_stub::logins(&sandbox).len();
    let press1_exit = sign_in(&c).await;
    let logins_after_press1 = codex_lead_stub::logins(&sandbox).len() - logins_before;
    let restarted = c
        .restart_session_stream(next.clone(), None, None, None)
        .await
        .expect("restart after press 1");
    message_lead(&mut j, &c, &first, "E2E_REFRESH_FAIL_2")
        .await
        .expect("refresh fail 2");
    turns_done(&c, &next, 15).await;
    drop(restarted);
    let status_before_press2 = status(&mut j, &c, &next).await;
    let press2_exit = sign_in(&c).await;
    codex_lead_stub::clear_control(&sandbox, "refresh-on-unauthorized");
    let logins_after_press2 = codex_lead_stub::logins(&sandbox).len() - logins_before;
    let status_after_press2 = status(&mut j, &c, &next).await;
    let press3_exit = sign_in(&c).await;
    let logins_after_press3 = codex_lead_stub::logins(&sandbox).len() - logins_before;
    let refreshed_refusal = json!({
        "press1Exit": press1_exit,
        "loginsAfterPress1": logins_after_press1,
        "statusBeforePress2": status_before_press2,
        "press2Exit": press2_exit,
        "loginsAfterPress2": logins_after_press2,
        "statusAfterPress2": status_after_press2,
        "press3Exit": press3_exit,
        "loginsAfterPress3": logins_after_press3,
    });
    j.guard(
        "a refusal after a token refresh runs codex login on the second press and clears after",
        refreshed_refusal
            == json!({
                "press1Exit": 0,
                "loginsAfterPress1": 0,
                "statusBeforePress2": { "own": true, "signedIn": false },
                "press2Exit": 0,
                "loginsAfterPress2": 1,
                "statusAfterPress2": { "own": true, "signedIn": true },
                "press3Exit": 0,
                "loginsAfterPress3": 1,
            }),
        refreshed_refusal.clone(),
    );

    j.step("a clock set back behind auth.json still gets a sign-in by the second press");
    let restarted = c
        .restart_session_stream(next.clone(), None, None, None)
        .await
        .expect("restart for clock step");
    message_lead(&mut j, &c, &first, "E2E_CLOCK_WARM")
        .await
        .expect("warm clock");
    turns_done(&c, &next, 16).await;
    drop(restarted);
    let future = std::time::SystemTime::now() + Duration::from_secs(3600);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&auth_path)
        .expect("open stand-in auth.json")
        .set_modified(future)
        .expect("date stand-in auth.json ahead");
    codex_lead_stub::expire_sign_in(&sandbox);
    message_lead(&mut j, &c, &first, "E2E_CLOCK_FAIL_1")
        .await
        .expect("clock fail 1");
    turns_done(&c, &next, 17).await;
    let logins_before = codex_lead_stub::logins(&sandbox).len();
    let press1_exit = sign_in(&c).await;
    let logins_after_press1 = codex_lead_stub::logins(&sandbox).len() - logins_before;
    let restarted = c
        .restart_session_stream(next.clone(), None, None, None)
        .await
        .expect("restart clock fail 2");
    message_lead(&mut j, &c, &first, "E2E_CLOCK_FAIL_2")
        .await
        .expect("clock fail 2");
    turns_done(&c, &next, 18).await;
    drop(restarted);
    let status_before_press2 = status(&mut j, &c, &next).await;
    let press2_exit = sign_in(&c).await;
    let logins_after_press2 = codex_lead_stub::logins(&sandbox).len() - logins_before;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&auth_path)
        .expect("open stand-in auth.json after login")
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(3600))
        .expect("date stand-in auth.json ahead again");
    codex_lead_stub::expire_sign_in(&sandbox);
    server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    message_lead(&mut j, &c, &first, "E2E_CLOCK_RESTART_1")
        .await
        .expect("clock restart fail 1");
    turns_done(&c, &next, 19).await;
    let restart_press1_exit = sign_in(&c).await;
    let logins_after_restart_press1 = codex_lead_stub::logins(&sandbox).len() - logins_before;
    let restarted = c
        .restart_session_stream(next.clone(), None, None, None)
        .await
        .expect("restart clock fail after server restart");
    message_lead(&mut j, &c, &first, "E2E_CLOCK_RESTART_2")
        .await
        .expect("clock restart fail 2");
    turns_done(&c, &next, 20).await;
    drop(restarted);
    let restart_press2_exit = sign_in(&c).await;
    let logins_after_restart_press2 = codex_lead_stub::logins(&sandbox).len() - logins_before;
    let clock_step = json!({
        "press1Exit": press1_exit,
        "loginsAfterPress1": logins_after_press1,
        "statusBeforePress2": status_before_press2,
        "press2Exit": press2_exit,
        "loginsAfterPress2": logins_after_press2,
        "restartPress1Exit": restart_press1_exit,
        "loginsAfterRestartPress1": logins_after_restart_press1,
        "restartPress2Exit": restart_press2_exit,
        "loginsAfterRestartPress2": logins_after_restart_press2,
    });
    j.guard(
        "a refusal with auth.json dated ahead runs codex login by the second press, before and after restart",
        clock_step
            == json!({
                "press1Exit": 0,
                "loginsAfterPress1": 0,
                "statusBeforePress2": { "own": true, "signedIn": false },
                "press2Exit": 0,
                "loginsAfterPress2": 1,
                "restartPress1Exit": 0,
                "loginsAfterRestartPress1": 1,
                "restartPress2Exit": 0,
                "loginsAfterRestartPress2": 2,
            }),
        clock_step.clone(),
    );

    j.step("a settled press survives a server restart, and swapping the stand-in login by hand clears a refused mark");
    let restarted = c
        .restart_session_stream(next.clone(), None, None, None)
        .await
        .expect("restart for persisted press");
    message_lead(&mut j, &c, &first, "E2E_PERSIST_WARM")
        .await
        .expect("warm persist");
    turns_done(&c, &next, 21).await;
    drop(restarted);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&auth_path)
        .expect("open stand-in auth.json")
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(3600))
        .expect("date stand-in auth.json ahead");
    codex_lead_stub::expire_sign_in(&sandbox);
    message_lead(&mut j, &c, &first, "E2E_PERSIST_FAIL_1")
        .await
        .expect("persist fail 1");
    turns_done(&c, &next, 22).await;
    let logins_before = codex_lead_stub::logins(&sandbox).len();
    let persist_press1 = sign_in(&c).await;
    let logins_after_persist_press1 = codex_lead_stub::logins(&sandbox).len() - logins_before;
    server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    message_lead(&mut j, &c, &first, "E2E_PERSIST_FAIL_2")
        .await
        .expect("persist fail 2");
    turns_done(&c, &next, 23).await;
    server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let status_after_restart_refusal = status(&mut j, &c, &next).await;
    let swapped_body = r#"{"stand-in":"swapped-by-hand","version":2}"#;
    let swap_tmp = own_home.join("auth.json.swap");
    std::fs::write(&swap_tmp, swapped_body).expect("write stand-in swap");
    std::fs::rename(&swap_tmp, &auth_path).expect("swap stand-in auth.json");
    codex_lead_stub::clear_control(&sandbox, "expired");
    let status_after_swap = status(&mut j, &c, &next).await;
    let swap_press_exit = sign_in(&c).await;
    let logins_after_swap = codex_lead_stub::logins(&sandbox).len() - logins_before;
    let swap_kept = std::fs::read_to_string(&auth_path).is_ok_and(|raw| raw == swapped_body);
    message_lead(&mut j, &c, &first, "E2E_AFTER_SWAP")
        .await
        .expect("run after swap");
    turns_done(&c, &next, 24).await;
    let persist_and_swap = json!({
        "press1Exit": persist_press1,
        "loginsAfterPress1": logins_after_persist_press1,
        "statusAfterRestartRefusal": status_after_restart_refusal,
        "statusAfterSwap": status_after_swap,
        "swapPressExit": swap_press_exit,
        "loginsAfterSwap": logins_after_swap,
        "swapKept": swap_kept,
    });
    j.guard(
        "the press and its refusal survive server restarts, and swapping the stand-in file by hand clears the refusal so the next press keeps it",
        persist_and_swap
            == json!({
                "press1Exit": 0,
                "loginsAfterPress1": 0,
                "statusAfterRestartRefusal": { "own": true, "signedIn": false },
                "statusAfterSwap": { "own": true, "signedIn": true },
                "swapPressExit": 0,
                "loginsAfterSwap": 0,
                "swapKept": true,
            }),
        persist_and_swap.clone(),
    );

    j.step("the shared home is a link to the user's codex home");
    stop(&mut j, &c, &next).await;
    std::fs::remove_dir_all(&own_home).expect("remove the shared home");
    symlinks::folder_link(sandbox.home.join(".codex"), &own_home).expect("link the shared home");
    let logins_before = codex_lead_stub::logins(&sandbox).len();
    let login_err = c
        .spawn_lead_codex_sign_in_stream(100, 30)
        .await
        .err()
        .map(|e| e.code);
    let msg_err = message_lead(&mut j, &c, &first, "E2E_LINKED_HOME")
        .await
        .err();
    remove_folder_link(&own_home);
    let linked_home = json!({
        "loginCode": login_err,
        "msgCode": msg_err,
        "newLogins": codex_lead_stub::logins(&sandbox).len() - logins_before,
        "usersKept": kept(&users),
    });
    j.guard(
        "a linked shared home is refused before any login starts, leaving the user's sign-in intact",
        linked_home
            == json!({ "loginCode": "lead_codex_sign_in", "msgCode": "lead_codex_sign_in", "newLogins": 0, "usersKept": true }),
        linked_home.clone(),
    );

    j.step("the user's CODEX_HOME points at the shared sign-in folder");
    server.shutdown(&c).await;
    std::fs::create_dir_all(&own_home).expect("make the shared home");
    let shared_user_auth = own_home.join("auth.json");
    std::fs::write(&shared_user_auth, USERS_LOGIN).expect("user's login inside CODEX_HOME");
    sandbox.set_env("CODEX_HOME", own_home.to_string_lossy().as_ref());
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let logins_before = codex_lead_stub::logins(&sandbox).len();
    let same_dir_err = c
        .spawn_lead_codex_sign_in_stream(100, 30)
        .await
        .err()
        .map(|e| e.code);
    let same_dir = json!({
        "loginCode": same_dir_err,
        "newLogins": codex_lead_stub::logins(&sandbox).len() - logins_before,
        "usersKept": kept(&shared_user_auth),
    });
    j.guard(
        "a shared home resolving to the user's CODEX_HOME is refused before any login starts",
        same_dir == json!({ "loginCode": "lead_codex_sign_in", "newLogins": 0, "usersKept": true }),
        same_dir.clone(),
    );

    server.shutdown(&c).await;
    j.finish();
}

fn kept(users: &Path) -> bool {
    std::fs::symlink_metadata(users).is_ok_and(|meta| meta.is_file())
        && std::fs::read_to_string(users).is_ok_and(|login| login == USERS_LOGIN)
}

fn same_place(a: &Path, b: &Path) -> bool {
    std::fs::canonicalize(a)
        .and_then(|a| Ok(a == std::fs::canonicalize(b)?))
        .unwrap_or(false)
}

fn login_shapes(sandbox: &Sandbox, own_home: &Path) -> Vec<Value> {
    codex_lead_stub::logins(sandbox)
        .iter()
        .map(|login| {
            json!({
                "own": same_place(Path::new(&text(login, "/home")), own_home),
                "file": login["argv"].to_string().contains("cli_auth_credentials_store='file'"),
                "ended": login["ended"],
            })
        })
        .collect()
}

async fn sign_in(c: &RpcClient) -> Option<i32> {
    let (_, _, mut terminal) = c
        .spawn_lead_codex_sign_in_stream(100, 30)
        .await
        .expect("open the sign-in");
    wait_exit(&mut terminal).await
}

async fn wait_exit(terminal: &mut hyprlayer_server::client::TerminalStream) -> Option<i32> {
    tokio::time::timeout(IO, async {
        while let Some(event) = terminal.recv().await {
            if let hyprlayer_core::models::TerminalEvent::Exited { code } = event {
                return code;
            }
        }
        None
    })
    .await
    .expect("the sign-in ends")
}

async fn wait_for_logins(sandbox: &Sandbox, expected: usize) {
    let deadline = tokio::time::Instant::now() + IO;
    while codex_lead_stub::logins(sandbox).len() < expected
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_auth_newer(path: &Path, before: Option<std::time::SystemTime>) {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let modified = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
        if modified.is_some_and(|after| before.is_none_or(|prev| after > prev)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

// WHY: a held login gives up by itself after 30 s, so a longer wait would not show that the cancel ended it.
async fn last_login_ended(sandbox: &Sandbox) {
    let pid = codex_lead_stub::logins(sandbox)
        .last()
        .and_then(|login| login["pid"].as_u64())
        .and_then(|pid| u32::try_from(pid).ok())
        .expect("a login that started");
    let deadline = tokio::time::Instant::now() + IO / 2;
    while hyprlayer_e2e::shell::alive(pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the cancelled login still runs"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn remove_folder_link(path: &Path) {
    #[cfg(windows)]
    let _ = std::fs::remove_dir(path);
    #[cfg(unix)]
    let _ = std::fs::remove_file(path);
}

async fn status(j: &mut Journey, c: &RpcClient, session_id: &str) -> Value {
    j.call(
        c,
        Request::GetLeadCodexSignIn {
            session_id: session_id.to_string(),
        },
    )
    .await
    .expect("get_lead_codex_sign_in")
}

fn launch_home(sandbox: &Sandbox, id: &str) -> PathBuf {
    let log = sandbox
        .root
        .join("agent-control")
        .join(id)
        .join("launches.jsonl");
    lines(&log)
        .last()
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .map(|launch| PathBuf::from(text(&launch, "/codexHome")))
        .unwrap_or_default()
}

async fn import(j: &mut Journey, c: &RpcClient, sandbox: &Sandbox, repo: &Path) -> String {
    let project = j
        .call(
            c,
            Request::ImportProject {
                path: sandbox.as_given(repo).display().to_string(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: None,
                bootstrap_user: None,
            },
        )
        .await
        .expect("import_project");
    text(&project, "/path")
}

async fn message_lead(
    j: &mut Journey,
    c: &RpcClient,
    project: &str,
    message: &str,
) -> Result<String, String> {
    j.call(
        c,
        Request::MessageLead {
            project_path: project.to_string(),
            text: message.into(),
        },
    )
    .await
    .map(|id| text(&id, ""))
    .map_err(|e| e.code.to_string())
}

async fn set_harness(j: &mut Journey, c: &RpcClient, project: &str, harness: Harness) {
    j.call(
        c,
        Request::SetLeadHarness {
            project_path: project.to_string(),
            harness: Some(harness),
        },
    )
    .await
    .expect("set_lead_harness");
}

async fn seated(j: &mut Journey, c: &RpcClient, project: &str) -> String {
    let leads = j.call(c, Request::ListLeads {}).await.expect("list_leads");
    leads
        .as_array()
        .into_iter()
        .flatten()
        .find(|lead| lead["projectPath"] == project)
        .map(|lead| text(lead, "/sessionId"))
        .unwrap_or_default()
}

async fn stop(j: &mut Journey, c: &RpcClient, session_id: &str) {
    j.call(
        c,
        Request::KillSession {
            session_id: session_id.to_string(),
        },
    )
    .await
    .expect("stop the Lead");
    stopped(c, session_id).await;
}

async fn stopped(c: &RpcClient, session_id: &str) {
    let deadline = tokio::time::Instant::now() + IO;
    while live(c, session_id).await && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn live(c: &RpcClient, session_id: &str) -> bool {
    c.list_active_sessions()
        .await
        .expect("list_active_sessions")
        .iter()
        .any(|active| active.session.id == session_id)
}

async fn events(c: &RpcClient, session_id: &str) -> Vec<SessionEvent> {
    c.get_session_log(session_id.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .map(|entry| entry.event)
        .collect()
}

async fn turn_count(c: &RpcClient, session_id: &str) -> usize {
    events(c, session_id)
        .await
        .iter()
        .filter(|e| matches!(e, SessionEvent::TurnDone { .. }))
        .count()
}

async fn turns_done(c: &RpcClient, session_id: &str, turns: usize) {
    let deadline = tokio::time::Instant::now() + IO;
    while turn_count(c, session_id).await < turns && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn asks_for_sign_in(c: &RpcClient, session_id: &str) -> bool {
    events(c, session_id)
        .await
        .iter()
        .rev()
        .find_map(|e| match e {
            SessionEvent::AssistantText { auth_required, .. } => Some(*auth_required),
            _ => None,
        })
        .unwrap_or(false)
}
