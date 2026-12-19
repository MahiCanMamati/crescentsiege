//! Q-2028 (REF-030, NET-031): in a capture replay every network timer follows the replay's virtual clock on both ends.

use std::{
    rc::Rc,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use cs_engine::assets::Result;
use cs_net::{
    ConnectionConfig, DisconnectReason, Event, Listener, ListenerConfig, PreDecodeDecision, ServerTls,
};
use rcgen::{PublicKeyData, generate_simple_self_signed};
use ring::digest::{SHA256, digest};

use super::{
    super::traffic::{Link, Port, Pump},
    clock::{QUANTUM, ServerRuntime},
};
use crate::{
    front::{
        messages::SessionRole,
        session::{SessionEvent, SessionPort as _},
    },
    net::{NetConfig, NetSessionPort, realm_tls},
};

/// The replay's step in this test (20 frames a second).
const STEP: Duration = Duration::from_millis(50);

/// The server's read-idle deadline here: a frame from the client at least this often keeps the connection open.
const IDLE: Duration = Duration::from_secs(2);

/// The client's `engine.rtt_interval` here: a round-trip `Ping` this often.
const RTT: Duration = Duration::from_millis(500);

/// The steps of the script, none with input: ten seconds, five times [`IDLE`].
const STEPS: u32 = 200;

/// A server on the replay's virtual clock, as the replay's client runs it ([`Pump`]), with no one to send a marker to.
struct Clock(Arc<ServerRuntime>);

impl Pump for Clock {
    fn settle(&self) -> Result<()> {
        self.0.settle()
    }

    fn advance_to(&self, front: Duration) -> Result<()> {
        self.0.advance_to(front)
    }

    fn stall(&self) -> Result<()> {
        self.0.advance_by(QUANTUM)
    }

    fn now(&self) -> Duration {
        self.0.now()
    }

    fn mark(&self) -> Option<String> {
        None
    }
}

/// What the server's end of the connection saw: when each of the client's `Ping`s arrived, on the server's clock, and
/// how the connection ended.
#[derive(Default)]
struct Seen {
    pings: Vec<Duration>,
    closed: Option<DisconnectReason>,
}

fn lock(seen: &Mutex<Seen>) -> std::sync::MutexGuard<'_, Seen> {
    seen.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Q-2028 (NET-031): a stretch of a replay's script with no input, five times the server's read-idle deadline, is kept
/// alive as a live session is. The client's network thread keeps the replay's virtual clock, which each step boundary
/// runs on to the embedded server's: its round-trip pings reach the server every `engine.rtt_interval` of virtual
/// time, however fast the steps run in real time, and the server never closes the connection for idleness.
#[test]
fn ref_q2028_a_replay_without_input_keeps_its_connection_on_the_virtual_clock() {
    let host = "127.0.0.1";
    let identity = generate_simple_self_signed(vec![host.into()]).unwrap();
    let pin: [u8; 32] = digest(&SHA256, &identity.signing_key.subject_public_key_info())
        .as_ref()
        .try_into()
        .unwrap();
    let tls = ServerTls::from_der(
        vec![identity.cert.der().clone()],
        identity.signing_key.serialize_der().try_into().unwrap(),
    )
    .unwrap();
    let runtime = Arc::new(ServerRuntime::virtual_clock().unwrap());
    let listener = runtime
        .block_on_held(Listener::bind(ListenerConfig {
            connection: ConnectionConfig {
                idle_timeout: IDLE,
                // The server's own keep-alive comes far later, so only the client's frames keep the connection open.
                ping_after: Duration::from_secs(3_600),
                ..ConnectionConfig::default()
            },
            ..ListenerConfig::new("127.0.0.1:0".parse().unwrap(), tls)
        }))
        .unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let serving = Arc::clone(&seen);
    runtime.block_on_held(async move {
        drop(tokio::spawn(async move {
            let Ok(incoming) = listener.accept().await else {
                return;
            };
            let origin = tokio::time::Instant::now();
            let ping = cs_proto::ClientMessage::Ping(cs_proto::Ping { value: 0 }).id();
            let hook = Arc::clone(&serving);
            let (handle, mut from_client) = incoming.split_with(Box::new(move |id, _| {
                if id == ping {
                    lock(&hook).pings.push(origin.elapsed());
                }
                PreDecodeDecision::Accept
            }));
            // The test's client does not log in.
            handle.clear_login_deadline();
            loop {
                match from_client.recv_with_close_info().await {
                    Some(Event::Message(_)) => {}
                    Some(Event::Closed { reason }) => {
                        lock(&serving).closed = Some(reason.reason);
                        break;
                    }
                    None => break,
                }
            }
            drop(handle);
        }));
    });

    let config = NetConfig {
        rtt_interval: RTT,
        ..NetConfig::default()
    };
    let link = Link::new(
        NetSessionPort::on_virtual_clock(realm_tls(&[pin], true, host).unwrap(), config).unwrap(),
        false,
    );
    link.borrow_mut().pump = Some(Rc::new(Clock(Arc::clone(&runtime))));
    let mut front = Port(link.clone());
    front.connect(SessionRole::Login, host, address.port()).unwrap();
    let mut events = Vec::new();
    for step in 1..=STEPS {
        link.borrow_mut().sync(u64::from(step), STEP * step).unwrap();
        events.extend(std::iter::from_fn(|| front.poll()));
    }
    let (pings, closed) = {
        let seen = lock(&seen);
        (seen.pings.clone(), seen.closed)
    };
    assert_eq!(
        (events.as_slice(), closed),
        (&[SessionEvent::Connected(SessionRole::Login)][..], None),
        "the connection did not stay open through {:?} without input; the server saw the client's pings at {pings:?}",
        STEP * STEPS
    );
    // A ping every `engine.rtt_interval` of virtual time, from the first one on; the last may still be on its way.
    assert!(
        (STEP * STEPS).saturating_sub(RTT * pings.len() as u32) <= RTT,
        "{pings:?}"
    );
    let gaps: Vec<_> = pings.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(gaps.iter().all(|&gap| gap == RTT), "{pings:?}");
    drop(front);
    drop(link);
}
