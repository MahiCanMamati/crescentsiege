//! Login service checks on the running server (TST-007): ACC-004 lockouts and ACC-005A
//! playtest accounts.
use cs_bot::proto::LoginFailReason;

use super::*;

/// ACC-004, ACC-005A: with `auto_register` on, a refused auto-registration (a password the rules
/// refuse) is a failed login of that account name: past the account's failure limit even a valid
/// password is answered `rate_limited` and creates nothing.
#[tokio::test]
async fn acc_004_acc_005a_refused_auto_registrations_count_towards_the_account_lockout() {
    let _timed = Timed::start("acc_004_auto_register");
    let world = World::start_with(Content::new(), |config| {
        config.login.auto_register = true;
        config.login.account_fail_limit = 2;
    })
    .await;
    let mut bot = world.connect().unwrap();
    bot.hello(hello(Role::Login)).await.unwrap().unwrap();
    for _ in 0..2 {
        let fail = bot.login("Newcomer", "short").await.unwrap().unwrap_err();
        assert_eq!(fail.reason, LoginFailReason::BadCredentials);
    }
    let fail = bot.login("Newcomer", PASSWORD).await.unwrap().unwrap_err();
    assert_eq!(fail.reason, LoginFailReason::RateLimited, "{fail:?}");
    assert!(fail.retry_after.is_some_and(|secs| secs > 0), "{fail:?}");
    assert!(world.storage().list_accounts().unwrap().await.unwrap().is_empty());
    world.end().await;
}

/// ACC-002: a login that verified against a hash of older parameters replaces it only if storage
/// still holds that hash; when the password was changed meanwhile, the login is checked against
/// the new hash, so the old password then fails (`bad_credentials`) and the new hash stays.
#[tokio::test]
async fn acc_002_upgrade_racing_a_password_change_checks_the_new_password() {
    let _timed = Timed::start("acc_002_upgrade_race");
    let world = World::start_with(Content::new(), |config| {
        config.login.password_hash.memory_kib = 128;
        config.login.password_hash.iterations = 2;
    })
    .await;
    let older = cs_storage::PasswordHashConfig {
        memory_kib: 64,
        iterations: 1,
        ..world.server().config().login.password_hash
    };
    let hash = cs_storage::password::hash(PASSWORD, &older).unwrap();
    let account = world
        .storage()
        .create_account("Upgrader", hash)
        .unwrap()
        .await
        .unwrap()
        .id;
    let mut bot = world.connect().unwrap();
    bot.hello(hello(Role::Login)).await.unwrap().unwrap();

    world.server().hold_password_hashing_for_test(true);
    let login = tokio::spawn(async move {
        let answer = bot.login("Upgrader", PASSWORD).await.unwrap();
        (bot, answer)
    });
    timeout(WATCHDOG, async {
        while world.server().password_jobs_for_test() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the login is hashing");
    let replaced = cs_storage::password::hash("the new password", &older).unwrap();
    world
        .storage()
        .set_password_hash(account, replaced.clone())
        .unwrap()
        .await
        .unwrap();
    world.server().hold_password_hashing_for_test(false);
    let (_bot, answer) = timeout(WATCHDOG, login).await.unwrap().unwrap();
    let fail = answer.unwrap_err();
    assert_eq!(fail.reason, LoginFailReason::BadCredentials);
    let stored = world
        .storage()
        .get_account_password_hash(account)
        .unwrap()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.as_phc(), replaced.as_phc());
    world.end().await;
}
