//! How near a bot stands to strike (WLD-080, INP-063, INP-064): the server's reach test with the
//! release's combat settings, and the centre distance a bot closes to before it strikes. With the
//! settings it keeps the last `SelfStats.attack_centre_limit` the server sent (Q-1780).

use cs_profile::Profile;
use cs_profile::engine::server::{
    COMBAT_APPROACH_MARGIN, COMBAT_PLAYER_RADIUS, COMBAT_RADIUS_SHARE, COMBAT_REACH_SLACK,
    COMBAT_STALL_INTERVALS,
};

/// The combat settings of the reach test and of the client's approach and stall rules.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reach {
    /// `combat.radius_share`: the share of the two radii taken off the centre distance.
    pub radius_share: f32,
    /// `combat.player_radius`: a player's radius.
    pub player_radius: f32,
    /// `combat.reach_slack`: added to the attacker's reach.
    pub reach_slack: f32,
    /// `combat.approach_margin`: how far inside the server's reach a client stops (INP-064), and
    /// how far it steps in on a stall (INP-063).
    pub approach_margin: f32,
    /// `combat.stall_intervals`: attack intervals without an own `AttackResult` before the client
    /// sends `AttackStart` again (INP-063, Q-1753); 0 turns the rule off.
    pub stall_intervals: u32,
    /// The last `SelfStats.attack_centre_limit` (WLD-080, Q-1780): the horizontal centre distance a
    /// strike must stay strictly below; 0 (the default, and before one arrives) for none.
    pub centre_limit: f32,
}

impl Default for Reach {
    /// The spec's defaults (WLD-080, INP-063, INP-064).
    fn default() -> Self {
        Self {
            radius_share: 0.5,
            player_radius: 0.5,
            reach_slack: 0.0,
            approach_margin: 0.25,
            stall_intervals: 2,
            centre_limit: 0.0,
        }
    }
}

impl Reach {
    /// The settings of a loaded profile, the defaults for keys it does not set.
    pub fn from_profile(profile: &Profile) -> Self {
        let defaults = Self::default();
        let float = |key, fallback: f32| profile.float(key).map_or(fallback, |value| value as f32);
        Self {
            radius_share: float(COMBAT_RADIUS_SHARE, defaults.radius_share),
            player_radius: float(COMBAT_PLAYER_RADIUS, defaults.player_radius),
            reach_slack: float(COMBAT_REACH_SLACK, defaults.reach_slack),
            approach_margin: float(COMBAT_APPROACH_MARGIN, defaults.approach_margin).max(0.0),
            stall_intervals: profile
                .int(COMBAT_STALL_INTERVALS)
                .and_then(|count| u32::try_from(count).ok())
                .unwrap_or(defaults.stall_intervals),
            centre_limit: defaults.centre_limit,
        }
    }

    /// Takes a `SelfStats.attack_centre_limit` (Q-1780): a present value replaces the last one (0
    /// turns the limit off); an absent one, or one that is not a finite non-negative number, keeps it.
    pub fn take_centre_limit(&mut self, limit: Option<f32>) {
        if let Some(limit) = limit.filter(|limit| limit.is_finite() && *limit >= 0.0) {
            self.centre_limit = limit;
        }
    }

    /// The radii a player's reach test takes off the centre distance to a target of radius
    /// `target_radius` (`EntitySpawn.reach_radius`; `None` for a player, whose radius is
    /// `combat.player_radius`).
    fn radii(&self, target_radius: Option<f32>) -> f32 {
        self.radius_share * (self.player_radius + target_radius.unwrap_or(self.player_radius))
    }

    /// WLD-080: whether a player whose reach is `attack_reach` reaches a target of radius
    /// `target_radius` at the horizontal centre distance `distance`: within the reach, and
    /// strictly below a positive centre limit.
    pub fn in_reach(&self, distance: f32, target_radius: Option<f32>, attack_reach: f32) -> bool {
        distance - self.radii(target_radius) <= attack_reach + self.reach_slack
            && (self.centre_limit <= 0.0 || distance < self.centre_limit)
    }

    /// INP-064's server reach clamp (Q-1231, Q-1753): the horizontal centre distance a bot closes
    /// to before it strikes, `combat.approach_margin` inside the server's reach, and with a
    /// positive centre limit also at most that limit − `combat.approach_margin` (Q-1780); floored
    /// at 0.
    pub fn approach(&self, target_radius: Option<f32>, attack_reach: f32) -> f32 {
        let reach = self.radii(target_radius) + attack_reach + self.reach_slack - self.approach_margin;
        let capped = if self.centre_limit > 0.0 {
            reach.min(self.centre_limit - self.approach_margin)
        } else {
            reach
        };
        capped.max(0.0)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use cs_profile::engine::{engine_tables, profile_schema};

    use super::*;

    /// WLD-080, INP-064: the reach test takes `radius_share` × both radii off the horizontal
    /// centre distance; a bot closes to `approach_margin` inside it. A monster of radius 2.14 and
    /// a reach of 1 put the server's limit at 2.32 m, so a bot 2.33 m away is out of reach and
    /// closes to 2.07 m.
    #[test]
    fn wld_080_inp_064_the_approach_stops_inside_the_servers_reach() {
        let reach = Reach::default();
        assert!(!reach.in_reach(2.33, Some(2.14), 1.0));
        assert!(reach.in_reach(2.32, Some(2.14), 1.0));
        let close = reach.approach(Some(2.14), 1.0);
        assert!((close - 2.07).abs() < 1e-4, "{close}");
        assert!(reach.in_reach(close, Some(2.14), 1.0));
        // A player target has the player radius: 0.5 + 1 − 0.25.
        assert!((reach.approach(None, 1.0) - 1.25).abs() < 1e-6);
        assert!(reach.in_reach(1.5, None, 1.0) && !reach.in_reach(1.51, None, 1.0));
        // Slack widens the reach; the approach never goes below the centre.
        let slack = Reach {
            reach_slack: 0.5,
            ..reach
        };
        assert!(slack.in_reach(2.0, None, 1.0));
        let wide = Reach {
            approach_margin: 5.0,
            ..reach
        };
        assert_eq!(wide.approach(None, 0.0), 0.0);
    }

    /// INP-064, WLD-080 (Q-1780): with a positive `SelfStats.attack_centre_limit` the approach is
    /// also at most that limit − the approach margin. A target of `reach_radius` 27 and a reach of
    /// 2 put the server's reach edge 15.75 m from its centre, so a bot would close to 15.5 m, where
    /// a centre limit of 15 refuses every swing; with the limit it closes to 14.75 m, inside both
    /// tests. 0 turns the limit off, an absent value keeps the last, and a limit below the margin
    /// floors the approach at 0.
    #[test]
    fn inp_064_q_1780_the_approach_stays_inside_the_centre_limit() {
        let mut reach = Reach::default();
        let uncapped = reach.approach(Some(27.0), 2.0);
        assert!((uncapped - 15.5).abs() < 1e-4, "{uncapped}");
        assert!(reach.in_reach(uncapped, Some(27.0), 2.0));

        reach.take_centre_limit(Some(15.0));
        assert_eq!(reach.centre_limit, 15.0);
        // The uncapped stop is now refused by the centre test.
        assert!(!reach.in_reach(uncapped, Some(27.0), 2.0));
        assert!(!reach.in_reach(15.0, Some(27.0), 2.0));
        let capped = reach.approach(Some(27.0), 2.0);
        assert!((capped - 14.75).abs() < 1e-4, "{capped}");
        assert!(reach.in_reach(capped, Some(27.0), 2.0));
        // A reach edge already inside the limit is not moved by it.
        let near = reach.approach(Some(0.5), 1.0);
        assert!((near - 1.25).abs() < 1e-6, "{near}");
        // Player targets too: the server tests the centre limit on every strike.
        assert!((reach.approach(None, 20.0) - 14.75).abs() < 1e-4);

        // Absent or not a finite non-negative number: the last limit stays.
        for kept in [None, Some(-1.0), Some(f32::NAN), Some(f32::INFINITY)] {
            reach.take_centre_limit(kept);
            assert_eq!(reach.centre_limit, 15.0, "{kept:?}");
        }
        // 0 turns it off.
        reach.take_centre_limit(Some(0.0));
        assert!((reach.approach(Some(27.0), 2.0) - 15.5).abs() < 1e-4);
        // A limit within the margin of the centre floors the approach at 0.
        reach.take_centre_limit(Some(0.2));
        assert_eq!(reach.approach(Some(27.0), 2.0), 0.0);
    }

    /// The profile's combat keys, the spec defaults where it sets none.
    #[test]
    fn wld_080_reach_settings_come_from_the_profile() {
        let profile = Profile::defaults(&profile_schema().unwrap(), &engine_tables().unwrap());
        assert_eq!(Reach::from_profile(&profile), Reach::default());
    }
}
