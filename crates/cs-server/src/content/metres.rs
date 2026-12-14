//! Profile values in metres: TOML numbers, integer or float alike (CHA-011, Q-1841).

use cs_profile::ProfileValue;

/// A profile number in metres; an integer counts the same as a float.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub(crate) fn metres(value: &ProfileValue) -> Option<f32> {
    match value {
        ProfileValue::Int(value) => Some(*value as f32),
        ProfileValue::Float(value) => Some(*value as f32),
        _ => None,
    }
}

/// A profile list of exactly `N` numbers in metres, integers and floats in any mix.
pub(crate) fn metres_list<const N: usize>(value: &ProfileValue) -> Option<[f32; N]> {
    let ProfileValue::List(items) = value else {
        return None;
    };
    let items: Vec<f32> = items.iter().map(metres).collect::<Option<_>>()?;
    <[f32; N]>::try_from(items).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: Vec<ProfileValue>) -> ProfileValue {
        ProfileValue::List(items)
    }

    /// CHA-011 (Q-1841): metres are TOML numbers, integer or float alike, in any mix; anything else is
    /// no number, and a list of the wrong length is no point.
    #[test]
    fn cha_011_q_1841_metres_take_integers_and_floats_alike() {
        assert_eq!(metres(&ProfileValue::Int(817)), Some(817.0));
        assert_eq!(metres(&ProfileValue::Int(-511)), Some(-511.0));
        assert_eq!(metres(&ProfileValue::Float(1.25)), Some(1.25));
        assert_eq!(metres(&ProfileValue::Str("1".into())), None);
        assert_eq!(metres(&ProfileValue::Bool(true)), None);

        let int = ProfileValue::Int;
        let float = ProfileValue::Float;
        assert_eq!(
            metres_list(&list(vec![int(817), int(-511)])),
            Some([817.0, -511.0])
        );
        assert_eq!(
            metres_list(&list(vec![float(8.5), float(-5.0)])),
            Some([8.5, -5.0])
        );
        assert_eq!(metres_list(&list(vec![int(8), float(-5.5)])), Some([8.0, -5.5]));
        assert_eq!(
            metres_list(&list(vec![float(1.0), int(2), float(3.5), int(4)])),
            Some([1.0, 2.0, 3.5, 4.0])
        );
        assert_eq!(metres_list::<2>(&list(vec![int(1), "2".into()])), None);
        assert_eq!(metres_list::<2>(&list(vec![int(1)])), None);
        assert_eq!(metres_list::<2>(&list(vec![int(1), int(2), int(3)])), None);
        assert_eq!(metres_list::<2>(&int(1)), None);
    }
}
