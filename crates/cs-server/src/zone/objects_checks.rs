//! In-process checks of the zone object helpers (TST-007).

use cs_formats::zone_server::{Switch, SwitchKind};

use super::*;

fn switch(object: u32, gate: Option<u32>, kind: SwitchKind, open: bool) -> Switch {
    Switch {
        object,
        gate,
        kind,
        nation: 0,
        block: None,
        open,
    }
}

/// WAR-053: every copy linked to a switch's `object` or `gate` starts from the switch's `open`;
/// only a `flag` switch ties its links to the war's flag state, a `lever`'s links keep the file's bit.
#[test]
fn war_053_switch_links_take_open_and_only_flags_name_a_flag() {
    let links = switch_links(&[
        switch(10, Some(11), SwitchKind::Lever, true),
        switch(20, Some(21), SwitchKind::Flag, false),
        switch(30, None, SwitchKind::Lever, false),
    ]);
    let view = |id: u32| links.get(&id).map(|link| (link.open, link.is_gate, link.flag));
    assert_eq!(view(10), Some((true, false, None)));
    assert_eq!(view(11), Some((true, true, None)));
    assert_eq!(view(20), Some((false, false, Some(20))));
    assert_eq!(view(21), Some((false, true, Some(20))));
    assert_eq!(view(30), Some((false, false, None)));
    assert_eq!(links.len(), 5);
}

/// WAR-053/WAR-054: a link that is one switch's object and another's gate takes the gate's `open`.
#[test]
fn war_054_link_in_both_roles_takes_its_gate_default() {
    for order in [false, true] {
        let mut switches = vec![
            switch(40, None, SwitchKind::Lever, true),
            switch(50, Some(40), SwitchKind::Lever, false),
        ];
        if order {
            switches.reverse();
        }
        let links = switch_links(&switches);
        let link = links.get(&40).map(|link| (link.open, link.is_gate));
        assert_eq!(link, Some((false, true)), "file order reversed: {order}");
    }
}
