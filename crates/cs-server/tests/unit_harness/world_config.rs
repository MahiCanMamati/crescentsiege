//! The configured worlds `Network::start` refuses before it binds (SRV-001; MSG-001's
//! `ServerList` and `WorldTicket` bounds): each world fits the server list and its ticket, at
//! most one world shares the login listener, and world ids are unique.

use super::*;

const BOUNDS: &str = "configured worlds exceed the server list or ticket bounds";

/// World `id` on a listener of its own at `port`, otherwise as the harness's world 1.
fn own_listener(config: &ServerConfig, id: u16, port: u16) -> cs_server::config::WorldConfig {
    let mut world = config.worlds[0].clone();
    world.id = id;
    world.name = format!("World {id}");
    world.port = port;
    world
}

/// How a start with `config` ends: the error it refuses with, or the worlds the started
/// server lists (then it is shut down).
async fn start(config: ServerConfig) -> Result<Vec<u16>, String> {
    let harness = Harness::start(config)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let worlds = (1..=70)
        .filter(|&id| harness.server().world_addr(id).is_some())
        .collect();
    harness.shutdown().await.unwrap();
    Ok(worlds)
}

fn refused_for(result: Result<Vec<u16>, String>, reason: &str) -> bool {
    result.is_err_and(|error| error.contains(reason))
}

/// SRV-001, SES-005, SES-006: a world's name in the server list is at most 32 bytes and its
/// ticket's host at most 253 bytes, and a world needs a capacity. A world past a bound refuses
/// the start; a name at its bound starts. (A 253-byte host would need a name resolver to start,
/// so only the refusal of 254 bytes is checked; the list's 64 worlds are not checked here: a
/// harness start of 64 worlds takes over a second.)
#[tokio::test]
async fn srv_001_a_world_name_or_host_past_its_wire_bound_or_no_capacity_refuses_the_start() {
    let _timed = Timed::start("world_config_bounds");
    let release = synthetic_release::build(&[]);
    let base = config(&release);

    let mut named = base.clone();
    named.worlds[0].name = "N".repeat(32);
    assert_eq!(start(named.clone()).await, Ok(vec![WORLD]));
    named.worlds[0].name.push('N');
    assert!(refused_for(start(named).await, BOUNDS));

    let mut far = base.clone();
    far.worlds[0].address = "h".repeat(254);
    assert!(refused_for(start(far).await, BOUNDS));

    let mut empty = base.clone();
    empty.worlds[0].capacity = 0;
    assert!(refused_for(start(empty).await, BOUNDS));
}

/// SRV-001: a second world on a listener of its own starts beside the one on the login
/// listener; a second world on the login listener, or a second world with the same id,
/// refuses the start.
#[tokio::test]
async fn srv_001_one_world_shares_the_login_listener_and_world_ids_are_unique() {
    let _timed = Timed::start("world_config_listeners");
    let release = synthetic_release::build(&[]);
    let base = config(&release);

    let mut two = base.clone();
    two.worlds.push(own_listener(&base, 2, 21_002));
    assert_eq!(start(two).await, Ok(vec![WORLD, 2]));

    let mut shared = base.clone();
    let mut second = own_listener(&base, 2, base.worlds[0].port);
    second.address.clone_from(&base.worlds[0].address);
    shared.worlds.push(second);
    assert!(refused_for(
        start(shared).await,
        "only one world can share the login listener"
    ));

    let mut same = base.clone();
    same.worlds.push(own_listener(&base, WORLD, 21_002));
    assert!(refused_for(start(same).await, "duplicate world id"));
}
