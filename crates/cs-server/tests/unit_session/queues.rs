//! The outbound queue depths the status line reports (SRV-030, SRV-031).

use std::time::Duration;

use cs_bot::proto::ServerMessage;
use tokio::time::timeout;

use super::{START, Server, Timed, WATCHDOG};

/// SRV-030, SRV-031: the status's outbound queue depths are the messages each connection has
/// queued and not yet written. Connections that have read everything count 0; a client that
/// stops reading while the server answers it has its queue grow past what the in-memory pipe
/// holds (64 KiB), and the total and the largest queue show it.
#[tokio::test]
async fn srv_030_status_counts_the_messages_a_connection_has_not_written() {
    let _timed = Timed::start("outbound_queues");
    let server = Server::start().await;
    let (mut reader, _) = server.in_world(100, START).await;
    let (mut stalled, _) = server.in_world(100, START).await;
    for bot in [&mut reader.bot, &mut stalled.bot] {
        barrier(bot).await;
    }
    let idle = server.harness.server().status().unwrap();
    assert_eq!(
        (
            idle.connections,
            idle.queues.outbound_total,
            idle.queues.outbound_max
        ),
        (2, 0, 0)
    );

    // Each unknown GM command is answered with a `GmResult`; thousands of them, unread, fill the
    // pipe, and the rest wait in the connection's queue.
    // The bot's own queue is bounded too: a full one waits for its writer.
    let mut sent = 0;
    while sent < 4_000 {
        match stalled.bot.gm_command("unit-test-barrier") {
            Ok(()) => sent += 1,
            Err(cs_bot::BotError::QueueFull) => tokio::time::sleep(Duration::from_millis(1)).await,
            Err(error) => panic!("{error}"),
        }
    }
    let queued = timeout(WATCHDOG, async {
        loop {
            let status = server.harness.server().status().unwrap();
            if status.queues.outbound_max > 0 {
                return status.queues;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("no outbound message stayed queued");
    assert_eq!(
        queued.outbound_total, queued.outbound_max,
        "only one connection is stalled"
    );
    barrier(&mut reader.bot).await;
    server.shutdown().await;
}

/// The reply to an unknown GM command, after every earlier message of this session.
async fn barrier(bot: &mut cs_bot::Bot) {
    bot.gm_command("unit-test-barrier").unwrap();
    timeout(WATCHDOG, async {
        loop {
            if let ServerMessage::GmResult(result) = bot.recv().await.unwrap() {
                assert!(!result.ok, "{result:?}");
                return;
            }
        }
    })
    .await
    .expect("the session did not answer the barrier");
}
