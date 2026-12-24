//! REF-030 (Q-2248): a service window that `open_service_anywhere_for_test` opens, as a replay's
//! `select_window` of kind 9 does for a client window opened with no NPC, stays open at
//! any distance from its NPC: the periodic range check skips it, and only it. A window opened
//! the normal way keeps the range check.

use cs_bot::proto::{
    ClientMessage, ItemCode, NpcWindow, NpcWindowClose, ServiceAction, ServiceRequest, ServiceResult,
};

use super::*;

/// Service 1 takes no inputs and always succeeds for 2 coins; NPC template 1 offers it.
fn service_content(npc_at: [f32; 2]) -> Content {
    let [x, z] = npc_at;
    Content::new()
        .file(
            "tables/item_services.toml",
            "[[row]]\nid=1\nkey='anywhere_service'\ninputs=[]\n\
             outcomes=[{id=1, key='success', animation='success'}, {id=2, key='failure', animation='failure'}]\n",
        )
        .file(
            "tables/service_recipes.toml",
            "[[row]]\nservice=1\nid=1\nmatch=[]\nmaterials=[]\ncost=2\nchance=1000000\ntext='none'\n\
             success={outcome=1, target='keep', consume=[]}\nfailure={outcome=2, target='keep', consume=[]}\n",
        )
        .templates("[[row]]\nid=1\nkind='npc'\n")
        .combat("[[row]]\nid=1\naggression='peaceful'\nhp_max=1\nservice=1\n")
        .zone(&format!(
            "[[spawn]]\ntemplate=1\nposition=[{x:.1},0.0,{z:.1}]\nheading=0.0\nrespawn_mode='never'\n"
        ))
}

/// One character at (4, 0, 4) in the world of [`service_content`], and the NPC's id.
struct Customer {
    world: World,
    bot: Bot,
    id: CharId,
    entity: EntityId,
    npc: EntityId,
}

impl Customer {
    async fn start(npc_at: [f32; 2]) -> Self {
        let world = World::start(service_content(npc_at)).await;
        let id = world
            .player(
                Seed::new("Customer")
                    .at(4.0, 4.0)
                    .money(10)
                    .gm(GmLevel::GameMaster),
            )
            .await;
        let (mut bot, entity, entry) = world.join("Customer", id).await;
        let npc = entry.npcs().find(|npc| npc.template == 1).unwrap().id;
        zone_barrier(&mut bot, entity).await;
        Self {
            world,
            bot,
            id,
            entity,
            npc,
        }
    }

    async fn opened(&mut self) {
        let npc = self.npc;
        message(&mut self.bot, |message| match message {
            ServerMessage::ServiceOpen(open) if open.npc == npc && open.service == 1 => Some(()),
            _ => None,
        })
        .await;
    }

    /// One second of zone ticks, one tick at a time; the service windows' closes they sent.
    async fn second(&mut self) -> Vec<NpcWindowClose> {
        let hz = u64::from(self.world.server().config().worlds[0].tick_rate_hz);
        let mut closes = Vec::new();
        for _ in 0..hz {
            self.world.tick(1).await.unwrap();
            closes.extend(
                zone_barrier(&mut self.bot, self.entity)
                    .await
                    .into_iter()
                    .filter_map(|message| match message {
                        ServerMessage::NpcWindowClose(close) if close.window == NpcWindow::Service => {
                            Some(close)
                        }
                        _ => None,
                    }),
            );
        }
        closes
    }

    /// A `Perform` of service 1 at the NPC; its result.
    async fn perform(&mut self, seq: u16) -> ServiceResult {
        self.bot
            .send(ClientMessage::ServiceRequest(ServiceRequest {
                seq,
                npc: self.npc,
                service: 1,
                action: ServiceAction::Perform,
                inputs: Vec::new(),
                text: None,
            }))
            .unwrap();
        message(&mut self.bot, |message| match message {
            ServerMessage::NpcWindowClose(close) => panic!("the request closed the window: {close:?}"),
            ServerMessage::ServiceResult(result) if result.seq == seq => Some(result),
            _ => None,
        })
        .await
    }

    fn too_far(&self) -> NpcWindowClose {
        NpcWindowClose {
            npc: self.npc,
            window: NpcWindow::Service,
            code: Some(ItemCode::TooFar),
            detail: None,
        }
    }
}

/// REF-030, Q-2248: a service window opened by `open_service_anywhere_for_test` at an NPC 26 m
/// away (beyond `npc.window_range`, 10 m) stays open through three seconds of ticks, so at least
/// two range checks, and a service request through it is performed. Its NPC gone, the next check
/// still closes it.
#[tokio::test]
async fn ref_030_q2248_an_anywhere_service_window_stays_open_out_of_range() {
    let _timed = Timed::start("ref_030_q2248_anywhere");
    let mut customer = Customer::start([30.0, 4.0]).await;
    let server = customer.world.server();
    assert_eq!(
        server
            .open_service_for_test(WORLD, 1, customer.id, customer.npc, 1)
            .await,
        ItemCode::TooFar,
        "the NPC is out of the window range"
    );
    assert_eq!(
        server
            .open_service_anywhere_for_test(WORLD, 1, customer.id, customer.npc, 1)
            .await,
        ItemCode::Ok
    );
    customer.opened().await;
    for second in 0..3 {
        assert_eq!(customer.second().await, [], "second {second}");
    }
    let result = customer.perform(1).await;
    assert_eq!(
        (result.service, result.code, result.outcome),
        (1, ItemCode::Ok, 1),
        "{result:?}"
    );
    assert_eq!(
        customer.second().await,
        [],
        "the window stays open after a request"
    );
    assert_eq!(customer.perform(2).await.code, ItemCode::Ok);

    // Closing for other reasons is unchanged: the NPC gone, the next check closes the window.
    customer
        .world
        .zone(CombatTestCommand::DespawnNpc(customer.npc))
        .await;
    let mut closes = customer.second().await;
    closes.extend(customer.second().await);
    assert_eq!(closes, [customer.too_far()]);
    customer.world.end().await;
}

/// REF-030, Q-2248: only the anywhere window skips the check. A window opened normally
/// (`open_service_for_test`, in range) closes `too_far` at the first check after the character
/// moves out of range, and a request after that is refused.
#[tokio::test]
async fn ref_030_q2248_a_normal_service_window_still_closes_too_far() {
    let _timed = Timed::start("ref_030_q2248_normal");
    let mut customer = Customer::start([6.0, 5.0]).await;
    assert_eq!(
        customer
            .world
            .server()
            .open_service_for_test(WORLD, 1, customer.id, customer.npc, 1)
            .await,
        ItemCode::Ok
    );
    customer.opened().await;
    assert_eq!(customer.second().await, [], "in range, the window stays open");
    assert_eq!(customer.perform(1).await.code, ItemCode::Ok);
    gm(&mut customer.bot, "goto 1 40 40").await;
    let mut closes = customer.second().await;
    closes.extend(customer.second().await);
    assert_eq!(closes, [customer.too_far()]);
    assert_eq!(customer.perform(2).await.code, ItemCode::WrongState);
    customer.world.end().await;
}
