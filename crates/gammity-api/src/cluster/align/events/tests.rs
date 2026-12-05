use super::*;

fn seen(state: AlignState) -> Vec<Seen> {
    vec![Seen {
        stream: "news".to_owned(),
        state,
        reason: (state == AlignState::Behind).then_some(AlignReason::TooFarBehind),
        reason_ms: (state == AlignState::Behind).then_some(2300),
    }]
}

fn at(base: Instant, s: u64) -> Instant {
    base + Duration::from_secs(s)
}

#[test]
fn lost_is_sent_once_after_ten_seconds_in_a_bad_state() {
    let t0 = Instant::now();
    let mut w = Watch::default();
    assert!(
        w.observe(at(t0, 0), 0, &seen(AlignState::Aligned))
            .is_empty()
    );
    assert!(
        w.observe(at(t0, 1), 1, &seen(AlignState::Behind))
            .is_empty()
    );
    assert!(
        w.observe(at(t0, 10), 10, &seen(AlignState::Behind))
            .is_empty()
    );
    let out = w.observe(at(t0, 11), 11, &seen(AlignState::Behind));
    assert_eq!(out.len(), 1, "{out:?}");
    let Transition::Lost(s) = &out[0] else {
        panic!("{out:?}")
    };
    assert_eq!(lost_text(s), "behind: too_far_behind (2300 ms)");
    // Once, not again, and a change between bad states does not start the count over.
    assert!(
        w.observe(at(t0, 12), 12, &seen(AlignState::Behind))
            .is_empty()
    );
    assert!(
        w.observe(at(t0, 30), 30, &seen(AlignState::Ahead))
            .is_empty()
    );
}

#[test]
fn a_short_loss_is_no_event_at_all() {
    let t0 = Instant::now();
    let mut w = Watch::default();
    w.observe(at(t0, 0), 0, &seen(AlignState::Behind));
    assert!(
        w.observe(at(t0, 9), 9, &seen(AlignState::Converging))
            .is_empty()
    );
    // Back in a bad state: the ten seconds start again.
    assert!(
        w.observe(at(t0, 10), 10, &seen(AlignState::Behind))
            .is_empty()
    );
    assert!(
        w.observe(at(t0, 19), 19, &seen(AlignState::Behind))
            .is_empty()
    );
    assert!(
        w.observe(at(t0, 20), 20, &seen(AlignState::Aligned))
            .is_empty()
    );
}

#[test]
fn restored_follows_a_lost_and_only_a_lost() {
    let t0 = Instant::now();
    let mut w = Watch::default();
    w.observe(at(t0, 0), 0, &seen(AlignState::NoPlan));
    assert_eq!(
        w.observe(at(t0, 10), 10, &seen(AlignState::NoPlan)).len(),
        1
    );
    // Converging counts as back.
    let out = w.observe(at(t0, 12), 12, &seen(AlignState::Converging));
    assert_eq!(out, vec![Transition::Restored("news".to_owned())]);
    assert!(
        w.observe(at(t0, 13), 13, &seen(AlignState::Aligned))
            .is_empty()
    );
}

#[test]
fn a_stream_that_is_alone_or_off_is_neither_lost_nor_restored() {
    let t0 = Instant::now();
    let mut w = Watch::default();
    for (i, state) in [
        AlignState::Alone,
        AlignState::Off,
        AlignState::Unsupported,
        AlignState::FedByMember,
    ]
    .into_iter()
    .enumerate()
    {
        let s = u64::try_from(i).unwrap() * 30;
        assert!(w.observe(at(t0, s), s, &seen(state)).is_empty());
        assert!(w.observe(at(t0, s + 29), s + 29, &seen(state)).is_empty());
    }
    // A lost stream that turns alone keeps its latch: no restored until it is aligned.
    let mut w = Watch::default();
    w.observe(at(t0, 0), 0, &seen(AlignState::Ahead));
    assert_eq!(w.observe(at(t0, 10), 10, &seen(AlignState::Ahead)).len(), 1);
    assert!(
        w.observe(at(t0, 11), 11, &seen(AlignState::Alone))
            .is_empty()
    );
    assert_eq!(
        w.observe(at(t0, 12), 12, &seen(AlignState::Aligned)).len(),
        1
    );
}

#[test]
fn the_change_of_state_is_remembered_and_a_vanished_stream_forgotten() {
    let t0 = Instant::now();
    let mut w = Watch::default();
    w.observe(at(t0, 0), 1000, &seen(AlignState::NoPlan));
    w.observe(at(t0, 1), 2000, &seen(AlignState::NoPlan));
    assert_eq!(w.changed_ms("news"), Some(1000));
    w.observe(at(t0, 2), 3000, &seen(AlignState::Aligned));
    assert_eq!(w.changed_ms("news"), Some(3000));
    w.observe(at(t0, 3), 4000, &[]);
    assert_eq!(w.changed_ms("news"), None);
}

#[test]
fn the_retarget_text_says_pause_or_skip_and_who() {
    let e = RetargetEvent {
        key: "news".to_owned(),
        from_us: 11_000_000,
        to_us: 13_500_000,
        by: "alice".to_owned(),
    };
    assert_eq!(
        retarget_text(&e),
        "target 11000 ms -> 13500 ms (pause 2500 ms), requested by alice"
    );
    let down = RetargetEvent {
        to_us: 8_000_000,
        by: "auto".to_owned(),
        ..e
    };
    assert_eq!(
        retarget_text(&down),
        "target 11000 ms -> 8000 ms (skip 3000 ms), the automatic rise"
    );
}

#[test]
fn no_memory_is_lost_once_and_restored_when_the_memory_comes_back() {
    let t0 = Instant::now();
    let mut w = Watch::default();
    w.observe(at(t0, 0), 0, &seen(AlignState::Aligned));
    assert!(
        w.observe(at(t0, 1), 1, &seen(AlignState::NoMemory))
            .is_empty()
    );
    let out = w.observe(at(t0, 11), 11, &seen(AlignState::NoMemory));
    let [Transition::Lost(s)] = out.as_slice() else {
        panic!("{out:?}")
    };
    assert!(lost_text(s).starts_with("no_memory: "), "{}", lost_text(s));
    // Once.
    assert!(
        w.observe(at(t0, 40), 40, &seen(AlignState::NoMemory))
            .is_empty()
    );
    let out = w.observe(at(t0, 41), 41, &seen(AlignState::Converging));
    assert_eq!(out, vec![Transition::Restored("news".to_owned())]);
}
