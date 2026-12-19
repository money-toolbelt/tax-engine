use super::*;

#[test]
fn a_ratio_is_derived_from_the_legs_when_none_is_stated() {
    // 2,100 old shares into 52 whole new ones and cash: 1-for-40.
    assert_eq!(
        derive_ratio(2_100_000_000, 52_000_000, true),
        Ratio::of(1, 40)
    );
    // 100 into 300, no cash: 3-for-1.
    assert_eq!(
        derive_ratio(100_000_000, 300_000_000, false),
        Ratio::of(3, 1)
    );
    // 10 into 15: 3-for-2.
    assert_eq!(derive_ratio(10_000_000, 15_000_000, false), Ratio::of(3, 2));
    // Nothing small explains 7 into 1,000,003 exactly.
    assert_eq!(derive_ratio(7_000_000, 1_000_003_000_000, false), None);
}

#[test]
fn a_ratio_rounds_half_away_from_zero_and_composes() {
    let r = Ratio::of(1, 3).unwrap();
    assert_eq!(r.apply(1_000_000), 333_333);
    assert_eq!(r.apply(2_000_000), 666_667);
    assert_eq!(r.apply(-2_000_000), -666_667);
    let two = Ratio::of(2, 1).unwrap();
    assert_eq!(r.then(two), Ratio::of(2, 3));
    assert_eq!(Ratio::of(1, 40).unwrap().undo(52_500_000), 2_100_000_000);
}
