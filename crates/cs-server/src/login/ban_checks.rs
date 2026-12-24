//! In-process checks of the login service (TST-007): ban notifications and `rate_limited` answers.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use cs_storage::{SqliteStorage, StorageConfig, StorageTaskConfig, spawn_storage_task};

use super::*;
use crate::config::ServerConfig;

/// ACC-006: a session acts only on ban notifications for its own account. One for another
/// account is ignored, even when the session's own account can no longer be read, so it never
/// ends the session as banned.
#[tokio::test]
async fn acc_006_another_accounts_ban_notification_never_bans_this_session() {
    let config = ServerConfig::load_with_env(None, &BTreeMap::new(), &[]).unwrap();
    let db = SqliteStorage::open_in_memory(StorageConfig::default(), Arc::new(SystemClock)).unwrap();
    let (storage, worker) = spawn_storage_task(db, StorageTaskConfig::default()).unwrap();
    let service = LoginService::new(config.login, storage.clone()).unwrap();
    let other = BanEvent {
        account: AccountId(41),
        until: None,
    };
    // Account 40 does not exist, so a storage check of it fails.
    assert_eq!(
        service
            .check_ban(AccountId(40), Ok(other))
            .await
            .map(|ban| ban.is_some()),
        Ok(false)
    );
    drop(service);
    drop(storage);
    worker.join().unwrap();
}

/// ACC-006: a ban whose end time has passed is over: its notification is ignored, and a storage
/// check (after the subscriber lagged) finds no ban in it.
#[tokio::test]
async fn acc_006_an_ended_ban_neither_notifies_nor_bans() {
    let config = ServerConfig::load_with_env(None, &BTreeMap::new(), &[]).unwrap();
    let db = SqliteStorage::open_in_memory(StorageConfig::default(), Arc::new(SystemClock)).unwrap();
    let hash_config = cs_storage::PasswordHashConfig {
        memory_kib: 19_456,
        iterations: 1,
        ..cs_storage::PasswordHashConfig::default()
    };
    let hash = password::hash("synthetic password", &hash_config).unwrap();
    let account = cs_storage::Storage::create_account(&db, "Target", &hash)
        .unwrap()
        .id;
    let (storage, worker) = spawn_storage_task(db, StorageTaskConfig::default()).unwrap();
    let service = LoginService::new(config.login, storage.clone()).unwrap();
    let ended = BanEvent {
        account,
        until: Some(now() - 60),
    };
    storage
        .ban_account(account, ended.until, None)
        .unwrap()
        .await
        .unwrap();
    assert!(!ended.active());
    assert_eq!(
        service
            .check_ban(account, Ok(ended))
            .await
            .map(|ban| ban.is_some()),
        Ok(false)
    );
    let lagged = service
        .check_ban(account, Err(broadcast::error::RecvError::Lagged(1)))
        .await;
    assert_eq!(lagged.map(|ban| ban.is_some()), Ok(false));
    drop(service);
    drop(storage);
    worker.join().unwrap();
}

/// ACC-004: `rate_limited` carries the time left in whole seconds, rounded up, so a client that
/// waits that long is not refused again.
#[test]
fn acc_004_rate_limited_rounds_the_time_left_up_to_whole_seconds() {
    let retry = |duration: Duration| rate_limited(duration).retry_after;
    assert_eq!(retry(Duration::from_secs(900)), Some(900));
    assert_eq!(retry(Duration::from_millis(1_500)), Some(2));
    assert_eq!(retry(Duration::from_millis(1)), Some(1));
    assert_eq!(
        retry(Duration::from_secs(u64::from(u32::MAX) + 5)),
        Some(u32::MAX)
    );
    assert_eq!(
        rate_limited(Duration::from_secs(3)).reason,
        LoginFailReason::RateLimited
    );
}
