//! Observe decoded live traffic and wait for state-changing replies listed in the recording.

use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::Rc,
    time::{Duration, Instant},
};

use cs_engine::assets::{PrerequisiteMissing, Result};

use crate::{
    front::{
        messages::{ClientMessage, SessionRole},
        session::{SessionError, SessionEvent, SessionPort},
    },
    net::NetSessionPort,
    session::{m10, m11, m13, messages::ClientMessage as WorldRequest, war},
};

use super::{
    held::HeldWatch,
    model::{Direction, Traffic},
};

pub(super) type Connection = Rc<RefCell<Link>>;

pub(super) struct Link {
    port: NetSessionPort,
    queued: VecDeque<SessionEvent>,
    received: BTreeMap<String, usize>,
    record: bool,
    t: Option<f64>,
    rows: Vec<Traffic>,
    connection_error: Option<SessionError>,
    world_sample: Option<Vec<crate::session::messages::ServerMessage>>,
    sent_attacks: usize,
    /// The heading of the last `MoveInput` the client sent: what the server holds for the character once it accepts
    /// it (REF-033, Q-1924).
    sent_heading: Option<f32>,
    pub suppress_item_spawns: bool,
    /// The last world list the login server sent, as sent (TST-042A compares the list's rows with it).
    pub server_list: Option<Vec<crate::front::messages::WorldSummary>>,
    /// Q-2002 (REF-035): the start's held quests, whose records must not reach the client.
    pub held: HeldWatch,
}

impl Link {
    pub fn new(port: NetSessionPort, record: bool) -> Connection {
        Rc::new(RefCell::new(Self {
            port,
            queued: VecDeque::new(),
            received: BTreeMap::new(),
            t: None,
            record,
            rows: vec![],
            connection_error: None,
            world_sample: None,
            sent_attacks: 0,
            sent_heading: None,
            suppress_item_spawns: false,
            server_list: None,
            held: HeldWatch::default(),
        }))
    }

    pub fn start(&mut self) {
        self.received.clear();
        self.t = Some(0.0);
    }

    pub fn time(&mut self, t: f64) {
        self.t = Some(t);
    }

    pub fn rows(&self) -> &[Traffic] {
        &self.rows
    }

    pub fn check_connection(&self) -> Result<()> {
        if let Some(error) = &self.connection_error {
            if error.0.starts_with("socket:") {
                return Err(PrerequisiteMissing(format!("session server is unreachable ({error})")).into());
            }
            return Err(format!("session connection failed ({error})").into());
        }
        // Q-2002 (REF-035): a held quest's record that reached the client fails the run.
        self.held.check()
    }

    pub fn next_message(&self, name: &str) -> BTreeMap<String, usize> {
        BTreeMap::from([(
            name.into(),
            self.received.get(name).copied().unwrap_or_default() + 1,
        )])
    }

    pub fn wait_for(&mut self, required: &BTreeMap<String, usize>) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let waiting = required
                .iter()
                .find(|&(name, count)| self.received.get(name).unwrap_or(&0) < count);
            let Some((name, _)) = waiting else { return Ok(()) };
            if let Some(event) = self.receive() {
                self.queued.push_back(event);
            } else {
                if Instant::now() >= deadline {
                    return Err(format!("server state for replay is missing: waiting for {name}").into());
                }
                self.check_connection()?;
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    pub fn wait_for_world(
        &mut self,
        label: &str,
        mut ready: impl FnMut(&crate::session::messages::ServerMessage) -> Result<bool>,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(event) = self.receive() {
                let matched = match &event {
                    SessionEvent::WorldMessage(message) => ready(message),
                    _ => Ok(false),
                };
                self.queued.push_back(event);
                if matched? {
                    return Ok(());
                }
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
            self.check_connection()?;
            if Instant::now() >= deadline {
                return Err(format!("session timed out waiting for {label}").into());
            }
        }
    }

    pub fn gm_result(&mut self) -> Result<(bool, String)> {
        use crate::session::messages::ServerMessage;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match self.receive() {
                Some(SessionEvent::WorldMessage(ServerMessage::GmResult { ok, text })) => {
                    return Ok((ok, text));
                }
                Some(event) => self.queued.push_back(event),
                None => std::thread::sleep(Duration::from_millis(2)),
            }
            self.check_connection()?;
            if Instant::now() >= deadline {
                return Err("session timed out waiting for GM command result".into());
            }
        }
    }

    pub fn sample_world(&mut self) {
        self.world_sample = Some(Vec::new());
    }

    pub fn take_world_sample(&mut self) -> Vec<crate::session::messages::ServerMessage> {
        self.world_sample.as_mut().map(std::mem::take).unwrap_or_default()
    }

    pub fn sent_attacks(&self) -> usize {
        self.sent_attacks
    }

    /// The heading the client last reported to the server in a `MoveInput`, if it sent one.
    pub fn sent_heading(&self) -> Option<f32> {
        self.sent_heading
    }

    fn receive(&mut self) -> Option<SessionEvent> {
        let event = self.port.poll()?;
        self.take(&event);
        Some(event)
    }

    /// Observes an event the port delivered.
    fn take(&mut self, event: &SessionEvent) {
        match event {
            SessionEvent::Message { message, .. } => {
                self.observe(Direction::In, message);
                if let crate::front::messages::ServerMessage::ServerList { worlds, .. } = message {
                    self.server_list = Some(worlds.clone());
                }
            }
            SessionEvent::WorldMessage(message) => {
                self.observe(Direction::In, message);
                self.held.received(message, self.t);
                if let Some(sample) = &mut self.world_sample {
                    use crate::session::messages::ServerMessage::*;
                    if matches!(
                        message,
                        SelfStats { .. }
                            | TargetHp { .. }
                            | Death { .. }
                            | LootAvailable { .. }
                            | SkillCastStart { .. }
                            | SkillFire { .. }
                            | SkillFailed { .. }
                            | AttackResult { .. }
                            | MoveCorrection { .. }
                    ) {
                        sample.push(message.clone());
                    }
                }
            }
            SessionEvent::ConnectionFailed { error, .. } => self.connection_error = Some(error.clone()),
            _ => {}
        }
    }

    fn observe(&mut self, direction: Direction, value: &impl std::fmt::Debug) {
        // Q-2002: with quests held, the client's requests are named from the start, the login's included.
        let held = direction == Direction::Out && self.held.active();
        if self.t.is_none() && !held {
            return;
        }
        let fields = format!("{value:?}");
        let message = fields.split([' ', '(', '{']).next().unwrap_or_default();
        if held {
            self.held.sent(message, self.t);
        }
        let Some(t) = self.t else { return };
        if direction == Direction::In {
            *self.received.entry(message.into()).or_default() += 1;
        }
        if self.record {
            // The transport presents one message at a time; there is no compound-message framing in CS.
            let redacted = matches!(
                message,
                "Login"
                    | "LoginOk"
                    | "CreateAccount"
                    | "Ticket"
                    | "WorldTicket"
                    | "RedeemWorldTicket"
                    | "RedeemTicket"
            );
            self.rows.push(Traffic {
                t,
                direction,
                message: message.into(),
                fields: if redacted {
                    String::new()
                } else {
                    fields.strip_prefix(message).unwrap_or_default().trim().into()
                },
                bundled: false,
            });
        }
    }
}

pub(super) fn gate(message: &str) -> bool {
    matches!(
        message,
        "NpcMenu"
            | "NpcDialog"
            | "ShopOpen"
            | "StorageOpen"
            | "RepairOpen"
            | "LootContents"
            | "Death"
            | "Respawn"
            | "WarpList"
    )
}

pub(super) struct Port(pub Connection);

impl SessionPort for Port {
    fn connect(&mut self, role: SessionRole, host: &str, port: u16) -> std::result::Result<(), SessionError> {
        self.0.borrow_mut().port.connect(role, host, port)
    }

    fn send(&mut self, role: SessionRole, message: ClientMessage) -> std::result::Result<(), SessionError> {
        let mut link = self.0.borrow_mut();
        link.observe(Direction::Out, &message);
        link.port.send(role, message)
    }

    fn send_world(&mut self, message: WorldRequest) -> std::result::Result<(), SessionError> {
        let mut link = self.0.borrow_mut();
        link.observe(Direction::Out, &message);
        let attack = matches!(message, WorldRequest::AttackStart { .. });
        let heading = match &message {
            WorldRequest::MoveInput { heading, .. } => Some(*heading),
            _ => None,
        };
        link.port.send_world(message)?;
        if heading.is_some() {
            link.sent_heading = heading;
        }
        if attack && link.world_sample.is_some() {
            link.sent_attacks += 1;
        }
        Ok(())
    }

    fn send_m10(&mut self, message: m10::ClientMessage) -> std::result::Result<(), SessionError> {
        let mut link = self.0.borrow_mut();
        link.observe(Direction::Out, &message);
        link.port.send_m10(message)
    }

    fn send_m11(&mut self, message: m11::ClientMessage) -> std::result::Result<(), SessionError> {
        let mut link = self.0.borrow_mut();
        link.observe(Direction::Out, &message);
        link.port.send_m11(message)
    }

    fn send_m12(&mut self, message: war::ClientMessage) -> std::result::Result<(), SessionError> {
        let mut link = self.0.borrow_mut();
        link.observe(Direction::Out, &message);
        link.port.send_m12(message)
    }

    fn send_m13(&mut self, message: m13::ClientMessage) -> std::result::Result<(), SessionError> {
        let mut link = self.0.borrow_mut();
        link.observe(Direction::Out, &message);
        link.port.send_m13(message)
    }

    fn close(&mut self, role: SessionRole) {
        let mut link = self.0.borrow_mut();
        link.queued.retain(|event| event.role() != role);
        link.port.close(role);
    }

    fn poll(&mut self) -> Option<SessionEvent> {
        use crate::session::messages::{EntityKind, ServerMessage};

        let mut link = self.0.borrow_mut();
        loop {
            let event = link.queued.pop_front().or_else(|| link.receive())?;
            if !link.suppress_item_spawns
                || !matches!(
                    event,
                    SessionEvent::WorldMessage(ServerMessage::EntitySpawn {
                        kind: EntityKind::Item,
                        ..
                    })
                )
            {
                return Some(event);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        net::realm_tls,
        session::{
            messages::ServerMessage,
            npc::{QuestRecord, QuestStatus, QuestUpdateReason},
        },
    };

    /// Q-2002 (REF-035): with the start's quests held, a held quest's `QuestUpdate` the link receives fails the run
    /// through `check_connection`, naming the request the client last sent through the link; another quest's passes.
    #[test]
    fn q2002_link_fails_the_run_on_a_held_quests_record() {
        let link = Link::new(
            NetSessionPort::new(realm_tls(&[[7; 32]], false, "127.0.0.1").unwrap()).unwrap(),
            false,
        );
        link.borrow_mut().held.hold(&[91]);
        link.borrow_mut().start();
        link.borrow_mut().time(1.5);
        // Not connected: the send fails, but the link has seen the request.
        let _ = Port(link.clone()).send_world(WorldRequest::AttackStop);
        let update = |quest| {
            SessionEvent::WorldMessage(ServerMessage::QuestUpdate {
                record: QuestRecord {
                    quest,
                    status: QuestStatus::Active,
                    step: 1,
                    variant: 0,
                    counters: vec![0; 4],
                    completions: 0,
                    completed_at: None,
                },
                deleted: false,
                reason: QuestUpdateReason::Start,
            })
        };
        link.borrow_mut().take(&update(92));
        assert!(link.borrow().check_connection().is_ok());
        link.borrow_mut().take(&update(91));
        let error = link.borrow().check_connection().unwrap_err().to_string();
        let start = "session.start.quests_held: quest 91's record (Active, step 1) reached the replay's client at \
                     1.500 s through a QuestUpdate with reason start";
        assert!(
            error.starts_with(start)
                && error.ends_with("the client's last request was AttackStop (at 1.500 s) (Q-2002)"),
            "{error}"
        );
    }
}
