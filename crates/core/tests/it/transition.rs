//! Page transitions: `normalized()` is the fixed point callers read and re-normalise, so a
//! second call must change nothing.

use reader_core::{PageTransition, TransitionDirection, TransitionStyle};

#[test]
fn fly_without_a_scale_change_normalises_to_a_stable_cut() {
    // `/Di /None` and 315 are a centre scale in Fly; with `/SS 1` there is no scale change, so
    // the effect is a cut. The direction must settle on the Replace default, not stay None.
    for direction in [TransitionDirection::None, TransitionDirection::Degrees(315)] {
        let fly = PageTransition { style: TransitionStyle::Fly, direction, scale: 1.0, ..PageTransition::default() };
        let once = fly.normalized();
        assert_eq!(once.style, TransitionStyle::Replace, "{fly:?}");
        assert_eq!(once.direction, TransitionDirection::Degrees(0), "{fly:?}");
        assert_eq!(once.normalized(), once, "normalized() is not idempotent for {fly:?}");
    }
    // A real scale change keeps Fly and its /None direction, also a fixed point.
    let scaled = PageTransition { style: TransitionStyle::Fly, direction: TransitionDirection::None, scale: 2.0, ..PageTransition::default() };
    let once = scaled.normalized();
    assert_eq!((once.style, once.direction), (TransitionStyle::Fly, TransitionDirection::None));
    assert_eq!(once.normalized(), once);
}
