//! Configuration key checks: declared ranges (ARCH-061, ARCH-062), the log settings handed to the
//! platform (ARCH-120, OPS-033) and the redaction of secret bytes (ARCH-063, ARCH-123).

use super::*;

fn load_in(dir: &Path, text: &str) -> Result<ServerConfig, ConfigError> {
    let path = dir.join("server.toml");
    fs::write(&path, text).unwrap();
    ServerConfig::load_with_env(Some(&path), &BTreeMap::new(), &[])
}

fn load_toml(text: &str) -> Result<ServerConfig, ConfigError> {
    load_in(tempfile::tempdir().unwrap().path(), text)
}

/// ARCH-061, ARCH-062, LIM-004: `limits.blocklist_poll_interval` is declared up to 366 days; the
/// bound itself loads and a day past it is refused at start-up.
#[test]
fn arch_062_lim_004_blocklist_poll_interval_loads_up_to_its_declared_366_days() {
    let cfg = load_toml("[limits]\nblocklist_poll_interval = \"366d\"\n").unwrap();
    assert_eq!(
        cfg.limits.blocklist_poll_interval,
        Duration::from_secs(366 * 86_400)
    );
    let cfg = load_toml("[limits]\nblocklist_poll_interval = \"2d\"\n").unwrap();
    assert_eq!(
        cfg.limits.blocklist_poll_interval,
        Duration::from_secs(2 * 86_400)
    );
    assert!(load_toml("[limits]\nblocklist_poll_interval = \"367d\"\n").is_err());
}

/// ARCH-063, ARCH-123: secret bytes print as the `<redacted>` marker in both `Debug` and `Display`,
/// never as their contents, and the contents stay reachable to the code that uses them.
#[test]
fn arch_123_secret_bytes_print_as_the_redacted_marker() {
    let secret = RedactedBytes::new(b"key-material-9".to_vec());
    assert_eq!(format!("{secret:?}"), "<redacted>");
    assert_eq!(format!("{secret}"), "<redacted>");
    assert_eq!(format!("[{secret:?}|{secret}]"), "[<redacted>|<redacted>]");
    assert_eq!(secret.expose_bytes(), b"key-material-9");
}

/// ARCH-120, OPS-033: every `[log]` key reaches the platform's log settings, the administrative
/// commands' settings differ only by the `-admin` prefix, and the audit files use the same
/// directory, size limit and `-audit` prefix with their own queue and days.
#[test]
fn arch_120_ops_033_every_log_key_reaches_the_platform_and_audit_settings() {
    let home = tempfile::tempdir().unwrap();
    let cfg = load_in(
        home.path(),
        r#"
[log]
level = "debug"
filter = "cs_server=trace"
console = false
dir = "synthetic-logs"
file_prefix = "realm"
max_file_mib = 3
max_files = 7
queue_lines = 1000
audit_queue_lines = 2000
audit_days = 30
"#,
    )
    .unwrap();
    // A relative `dir` resolves beside the configuration file.
    let dir = home.path().join("synthetic-logs");
    let platform = cfg.log.to_platform();
    assert_eq!(platform.level, "debug");
    assert_eq!(platform.filter.as_deref(), Some("cs_server=trace"));
    assert!(!platform.console);
    assert_eq!(platform.file_dir.as_deref(), Some(dir.as_path()));
    assert_eq!(platform.file_prefix, "realm");
    assert_eq!(platform.max_file_bytes, 3 * 1024 * 1024);
    assert_eq!(platform.max_files, 7);
    assert_eq!(platform.queue_lines, 1000);
    assert_eq!(
        platform.ring_buffer_lines,
        LogSettings::default().ring_buffer_lines
    );

    let admin = cfg.log.to_platform_for_admin();
    assert_eq!(admin.file_prefix, "realm-admin");
    assert_eq!(admin.level, "debug");
    assert_eq!(admin.filter.as_deref(), Some("cs_server=trace"));
    assert!(!admin.console);
    assert_eq!(admin.file_dir.as_deref(), Some(dir.as_path()));
    assert_eq!(admin.max_file_bytes, 3 * 1024 * 1024);
    assert_eq!(admin.max_files, 7);
    assert_eq!(admin.queue_lines, 1000);

    let audit = cfg.log.audit();
    assert_eq!(audit.queue_lines, 2000);
    let files = audit.files.unwrap();
    assert_eq!(files.dir, dir);
    assert_eq!(files.prefix, "realm-audit");
    assert_eq!(files.max_file_bytes, 3 * 1024 * 1024);
    assert_eq!(files.days, 30);

    let defaults = load_toml("").unwrap();
    assert!(defaults.log.audit().files.is_none(), "no dir, no audit files");
    assert_eq!(defaults.log.to_platform().level, "info");
    assert_eq!(defaults.log.to_platform().filter, None, "an empty filter is none");
    let blank = load_toml("[log]\nfilter = \"  \"\n").unwrap();
    assert_eq!(blank.log.filter, None, "a blank filter is none");
}

/// ARCH-092, ACC-002: Argon2id has configurable parameters; each `login.argon2_*` key reaches them.
#[test]
fn arch_092_acc_002_every_argon2_key_reaches_the_password_hash_parameters() {
    let cfg = load_toml(
        "[login]\nargon2_memory_kib = 20000\nargon2_iterations = 4\nargon2_parallelism = 2\nargon2_salt_bytes = 24\n",
    )
    .unwrap();
    let hash = &cfg.login.password_hash;
    assert_eq!(
        (hash.memory_kib, hash.iterations, hash.parallelism, hash.salt_len),
        (20_000, 4, 2, 24)
    );
}

/// ARCH-062: each lower bound of a pair of keys may equal its
/// upper bound, and one above it is refused at start-up naming both keys.
#[test]
fn arch_062_each_lower_bound_may_equal_its_upper_bound_but_never_exceed_it() {
    for (section, low, high, equal, above) in [
        (
            "login",
            "account_name_min_chars",
            "account_name_max_chars",
            ("12", "12"),
            ("13", "12"),
        ),
        (
            "login",
            "password_min_bytes",
            "password_max_bytes",
            ("40", "40"),
            ("41", "40"),
        ),
        (
            "storage",
            "initial_retry_backoff",
            "max_retry_backoff",
            ("\"2s\"", "\"2s\""),
            ("\"2001ms\"", "\"2s\""),
        ),
        (
            "world",
            "save_retry_initial",
            "save_retry_max",
            ("\"30s\"", "\"30s\""),
            ("\"31s\"", "\"30s\""),
        ),
    ] {
        let text = |(a, b): (&str, &str)| format!("[{section}]\n{low} = {a}\n{high} = {b}\n");
        load_toml(&text(equal)).unwrap_or_else(|error| panic!("{low} = {high}: {error}"));
        let refused = load_toml(&text(above)).err().map(|error| error.to_string());
        assert!(
            refused.as_deref().is_some_and(|text| text.contains(low)),
            "{low} above {high}: {refused:?}"
        );
        load_toml(&text((equal.0, above.0))).unwrap_or_else(|error| panic!("{low} below {high}: {error}"));
    }
    let reserved = |reserved: u32, capacity: u32| {
        load_toml(&format!(
            "[accounts]\nhash_reserved = {reserved}\n[login]\nhash_queue_capacity = {capacity}\n"
        ))
    };
    reserved(32, 32).unwrap();
    reserved(31, 32).unwrap();
    let refused = reserved(33, 32).unwrap_err().to_string();
    assert!(refused.contains("accounts.hash_reserved"), "{refused}");
}

/// WAR-113, ARCH-062: a `war.schedule` entry that cannot be read (weekday 7) refuses the server's
/// configuration at load, naming the entry's problem; the same entry with weekday 0 loads.
#[test]
fn war_113_an_unreadable_war_schedule_entry_refuses_the_configuration() {
    let text = |weekday: u8| {
        format!(
            "[war]\nschedule = {{ entries = [{{ war = 1, weekdays = [{weekday}], start = '12:00', end = '13:00' }}] }}\n"
        )
    };
    let cfg = load_toml(&text(0)).unwrap();
    assert_eq!(cfg.war.schedule.len(), 1);
    let refused = load_toml(&text(7)).unwrap_err().to_string();
    assert!(
        refused.contains("invalid war, weekdays or warning list"),
        "{refused}"
    );
}

/// ARCH-061, CHA-003, CHA-004: the storage backend's settings carry the configured account rules,
/// busy timeout and size limits, and the profile's retention windows as given.
#[test]
fn arch_061_cha_003_storage_settings_carry_the_configured_rules_limits_and_retention() {
    let cfg = load_toml(
        "[login]\naccount_name_min_chars = 5\n[storage]\nbusy_timeout = \"900ms\"\nmax_kv_value_bytes = 4096\nmax_ban_reason_bytes = 300\n",
    )
    .unwrap();
    let retention = CharacterRetentionConfig {
        name_hold_days: 11,
        purge_days: 45,
    };
    let storage = cfg.storage_config(retention);
    assert_eq!(storage.account_rules, cfg.login.account_rules);
    assert_eq!(storage.account_rules.name.min_chars, 5);
    assert_eq!(storage.retention, retention);
    assert_eq!(storage.busy_timeout, Duration::from_millis(900));
    assert_eq!(
        (
            storage.limits.max_kv_value_bytes,
            storage.limits.max_ban_reason_bytes
        ),
        (4096, 300)
    );
    assert_eq!(storage.limits, cfg.storage.limits);
}

/// ARCH-061, T-ARCH-06: `config schema` writes every declared key with its range, `config dump`
/// writes the effective value of a file's key, a dump of a configuration that fails validation is
/// refused, and any other action is a usage error.
#[test]
fn arch_061_config_schema_and_dump_write_keys_and_refuse_invalid_input() {
    let mut schema = Vec::new();
    handle_config_command("schema", None, &[], &mut schema).unwrap();
    let schema = String::from_utf8(schema).unwrap();
    let line = schema
        .lines()
        .find(|line| line.starts_with("limits.blocklist_poll_interval "))
        .unwrap_or_else(|| panic!("no blocklist line in {schema}"));
    assert!(line.contains("31622400s"), "{line}");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("server.toml");
    fs::write(&path, "[login]\nport = 15234\n").unwrap();
    let mut dump = Vec::new();
    handle_config_command("dump", Some(&path), &[], &mut dump).unwrap();
    let dump = String::from_utf8(dump).unwrap();
    assert!(
        dump.lines()
            .any(|line| line.contains("login.port") && line.contains("15234")),
        "{dump}"
    );

    fs::write(
        &path,
        "[login]\naccount_name_min_chars = 9\naccount_name_max_chars = 8\n",
    )
    .unwrap();
    assert!(handle_config_command("dump", Some(&path), &[], &mut Vec::new()).is_err());
    assert!(handle_config_command("show", None, &[], &mut Vec::new()).is_err());
}

/// ARCH-062, SRV-003: the moved key `world.shutdown_countdown` is refused naming its new home,
/// `[server] shutdown_countdown`; any other unknown key is refused as unknown, without that hint.
#[test]
fn arch_062_srv_003_only_the_moved_shutdown_key_names_its_new_home() {
    let moved = load_toml("[world]\nshutdown_countdown = \"30s\"\n")
        .unwrap_err()
        .to_string();
    assert!(moved.contains("[server] shutdown_countdown"), "{moved}");
    let unknown = load_toml("[world]\nshutdown_timer = \"30s\"\n")
        .unwrap_err()
        .to_string();
    assert!(unknown.contains("shutdown_timer"), "{unknown}");
    assert!(!unknown.contains("[server] shutdown_countdown"), "{unknown}");
}

/// NET-005, ARCH-062: `proxy.trusted_addresses` is read as IP addresses, IPv4 and IPv6, in order;
/// an entry that is not an address refuses the configuration.
#[test]
fn net_005_trusted_proxy_addresses_are_read_in_order_and_must_be_addresses() {
    let cfg = load_toml("[proxy]\ntrusted_addresses = [\"10.0.0.7\", \"::1\"]\n").unwrap();
    assert_eq!(
        cfg.trusted_proxies,
        [
            IpAddr::from([10, 0, 0, 7]),
            IpAddr::from(std::net::Ipv6Addr::LOCALHOST)
        ]
    );
    let refused = load_toml("[proxy]\ntrusted_addresses = [\"proxy.example\"]\n")
        .unwrap_err()
        .to_string();
    assert!(refused.contains("proxy.trusted_addresses"), "{refused}");
}

/// ARCH-063: a TLS key or certificate setting names a PEM file, never holds PEM text: a value with
/// a PEM armour line, or one with a line break, is refused; a file name loads.
#[test]
fn arch_063_tls_settings_refuse_pem_text_in_place_of_a_file_name() {
    for value in ["-----BEGIN PRIVATE KEY-----", "key\nmaterial", "key\rmaterial"] {
        let text = format!("[tls]\nkey_file = {value:?}\n");
        let refused = load_toml(&text).unwrap_err().to_string();
        assert!(refused.contains("must name a PEM file"), "{value:?}: {refused}");
    }
    load_toml("[tls]\nkey_file = \"keys/realm.key\"\n").unwrap();
}
