//! In-process checks of the world clan state's own helpers (TST-007): request intervals and the
//! clan tags and records built from the state.

use std::time::Duration;

use super::*;

const ME: CharId = CharId(7);
const OTHER: CharId = CharId(8);

/// CSS-175: a data request is ignored while its interval runs and admitted again once the whole
/// interval has passed (at most once per interval), per character and per request.
#[test]
fn css_175_data_request_interval_admits_again_exactly_when_it_ends() {
    let mut state = State::default();
    let start = Instant::now();
    let interval = Duration::from_secs(2);
    let list = RequestInterval::AllianceList;
    assert!(state.admit_interval(ME, list, start, interval));
    assert!(!state.admit_interval(ME, list, start + interval - Duration::from_millis(1), interval));
    // Another character and another request have intervals of their own.
    assert!(state.admit_interval(OTHER, list, start, interval));
    assert!(state.admit_interval(ME, RequestInterval::Points, start, interval));
    assert!(state.admit_interval(ME, list, start + interval, interval));
    // The ignored request did not restart the interval; the admitted one did.
    assert!(!state.admit_interval(ME, list, start + interval + Duration::from_secs(1), interval));
    assert!(state.admit_interval(ME, list, start + interval * 2, interval));
}

/// CSS-175 (Q-1564): a state-changing request's interval is open once the whole interval has
/// passed, and only `start_interval` (a request that passed every check) starts one.
#[test]
fn css_175_state_change_interval_opens_exactly_when_it_ends_and_only_start_starts_it() {
    let mut state = State::default();
    let start = Instant::now();
    let interval = Duration::from_secs(5);
    let donate = RequestInterval::Donate;
    assert!(state.interval_open(ME, donate, start, interval));
    assert!(
        state.interval_open(ME, donate, start, interval),
        "checking does not start it"
    );
    state.start_interval(ME, donate, start);
    assert!(!state.interval_open(ME, donate, start, interval));
    assert!(!state.interval_open(ME, donate, start + interval - Duration::from_millis(1), interval));
    assert!(state.interval_open(ME, donate, start + interval, interval));
    assert!(state.interval_open(OTHER, donate, start, interval));
    assert!(state.interval_open(ME, RequestInterval::Method, start, interval));
}
