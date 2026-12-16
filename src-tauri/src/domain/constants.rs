pub struct RefreshPolicy;
impl RefreshPolicy {
    pub const TICK_SECS: u64 = 1;
    pub const DEFAULT_REFRESH_SECS: u64 = 5;
}

pub struct OpacityPolicy;
impl OpacityPolicy {
    pub const MIN: f64 = 0.35;
    pub const MAX: f64 = 1.0;
    pub const DEFAULT: f64 = 0.92;
}

pub fn clamp_opacity(v: f64) -> f64 {
    if v.is_nan() {
        OpacityPolicy::DEFAULT
    } else {
        v.clamp(OpacityPolicy::MIN, OpacityPolicy::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_opacity() {
        assert!((clamp_opacity(0.1) - OpacityPolicy::MIN).abs() < 0.001);
        assert!((clamp_opacity(2.0) - OpacityPolicy::MAX).abs() < 0.001);
    }

    #[test]
    fn refresh_interval_is_fixed_at_five_seconds() {
        assert_eq!(RefreshPolicy::TICK_SECS, 1);
        assert_eq!(RefreshPolicy::DEFAULT_REFRESH_SECS, 5);
    }
}
