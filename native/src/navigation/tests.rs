use super::*;

type State = Navigation<Vec<u8>>;

#[test]
fn local_routes_and_repeated_route_cancel_older_generations() {
    let nav = State::default();
    nav.navigate("a");
    let first = nav.request();
    let worker = nav.latest();
    assert!(worker.accepts(first));
    nav.navigate("settings");
    assert!(!worker.accepts(first));
    assert!(!nav.loading());
    nav.navigate("a");
    let second = nav.request();
    for success in [false, true] {
        assert_eq!(
            nav.on_page(first, "a", success, Stage::Dismissing),
            PageAction::Ignore
        );
        assert!(nav.awaiting(second));
    }
    assert_eq!(
        nav.on_page(second, "a", true, Stage::Ready),
        PageAction::Apply { animate: true }
    );
    assert!(!nav.loading());
}

#[test]
fn metadata_invalidates_ui_before_publishing_another_get() {
    let nav = State::default();
    nav.navigate("a");
    let old = nav.request();
    let lookup = nav.resolve_destination();
    assert_ne!(lookup, old);
    assert!(!nav.awaiting(old));
    assert!(nav.latest().accepts(old));
    nav.navigate("artist");
    assert!(!nav.latest().accepts(old));
}

#[test]
fn dismissal_precedes_first_frame_and_cannot_resume_a_cancelled_request() {
    let nav = State::default();
    nav.navigate("a");
    let id = nav.request();
    let receive = || nav.on_page(id, "a", true, Stage::BeforeFirstPaint);
    assert_eq!(
        nav.on_page(id, "a", true, Stage::Dismissing),
        PageAction::WaitForDismissal
    );
    assert!(nav.finish_dismissal(id));
    assert_eq!(receive(), PageAction::WaitForPaint);
    assert_eq!(receive(), PageAction::Apply { animate: false });
    assert!(!nav.awaiting(id));
    nav.navigate("b");
    assert!(!nav.finish_dismissal(id));
    assert!(!nav.dismissed());
    assert_eq!(receive(), PageAction::Ignore);
    assert!(nav.loading());
}

#[test]
fn auxiliary_response_keeps_loading_but_wave_preview_and_errors_finish() {
    let nav = State::default();
    nav.navigate("a");
    let id = nav.generation();
    assert_eq!(
        nav.on_page(id, "quick", true, Stage::Dismissing),
        PageAction::Apply { animate: false }
    );
    assert!(nav.loading());
    assert_eq!(
        nav.on_page(id, "wave_preview:1", true, Stage::Dismissing),
        PageAction::Apply { animate: true }
    );
    assert!(!nav.loading());
    nav.navigate("a");
    assert_eq!(
        nav.on_page(nav.generation(), "a", false, Stage::Ready),
        PageAction::Apply { animate: false }
    );
    assert!(!nav.loading());
}

#[test]
fn inactive_collection_updates_without_stealing_page() {
    let nav = State::default();
    let now = Instant::now();
    nav.navigate("likes");
    let revision = nav.fetch("likes", false, now).unwrap();
    assert!(nav.fetch("likes", true, now).is_none());
    nav.navigate("other");
    let action = nav
        .on_collection("likes", revision, Some(&vec![1]), now)
        .unwrap();
    assert_eq!(
        action,
        CollectionAction {
            persist: true,
            display: Display::Skip
        }
    );
    assert!(nav.loading());
    assert_eq!(nav.route().as_str(), "other");
    assert_eq!(nav.cached("likes").as_deref(), Some(&vec![1]));
    assert!(
        nav.fetch("likes", false, now + Duration::from_millis(11999))
            .is_none()
    );
    assert_eq!(
        nav.fetch("likes", false, now + Duration::from_secs(12)),
        Some(revision)
    );
}

#[test]
fn invalidation_protects_the_next_fetch_even_on_the_same_route() {
    let nav = State::default();
    let now = Instant::now();
    nav.navigate("likes");
    let old = nav.fetch("likes", true, now).unwrap();
    nav.invalidate("likes");
    let new = nav.fetch("likes", true, now).unwrap();
    assert_ne!(old, new);
    assert_eq!(nav.on_collection("likes", old, Some(&vec![1]), now), None);
    assert!(nav.cached("likes").is_none());
    assert!(nav.fetch("likes", true, now).is_none());
    nav.navigate("b");
    nav.navigate("likes");
    let action = nav
        .on_collection("likes", new, Some(&vec![2]), now)
        .unwrap();
    assert_eq!(
        action,
        CollectionAction {
            persist: true,
            display: Display::Show
        }
    );
}

#[test]
fn restored_snapshot_is_revalidated_and_errors_keep_the_last_success() {
    let nav = State::default();
    nav.navigate("likes");
    nav.restore("likes", vec![1]);
    let now = Instant::now();
    let receive = |value: Option<Vec<u8>>, refresh| {
        let revision = nav.fetch("likes", refresh, now).unwrap();
        nav.on_collection("likes", revision, value.as_ref(), now)
            .unwrap()
    };
    assert_eq!(
        receive(Some(vec![1]), false),
        CollectionAction {
            persist: true,
            display: Display::Skip
        }
    );
    assert_eq!(
        receive(Some(vec![1]), true),
        CollectionAction {
            persist: false,
            display: Display::Skip
        }
    );
    assert_eq!(
        receive(Some(vec![2]), true),
        CollectionAction {
            persist: true,
            display: Display::PreserveAnchor
        }
    );
    assert_eq!(
        receive(None, true),
        CollectionAction {
            persist: false,
            display: Display::PreserveAnchor
        }
    );
    assert_eq!(nav.cached("likes").as_deref(), Some(&vec![2]));
}

#[test]
fn close_cancels_both_kinds_of_delivery() {
    let nav = State::default();
    let now = Instant::now();
    nav.navigate("likes");
    let id = nav.request();
    let revision = nav.fetch("likes", true, now).unwrap();
    nav.close();
    let final_generation = nav.generation();
    nav.close();
    assert_eq!(nav.generation(), final_generation);
    assert!(!nav.latest().accepts(id));
    assert!(!nav.finish_dismissal(id));
    assert_eq!(
        nav.on_page(id, "likes", true, Stage::Ready),
        PageAction::Ignore
    );
    assert_eq!(
        nav.on_collection("likes", revision, Some(&vec![3]), now),
        None
    );
    assert!(nav.fetch("likes", true, now).is_none());
    assert!(!nav.loading());
}

#[test]
fn anchor_is_per_route_and_bounded() {
    let nav = State::default();
    for i in 0..64 {
        nav.navigate(&i.to_string());
        nav.remember_anchor(i as f64 + 0.5);
    }
    nav.navigate("1");
    assert_eq!(nav.anchor(), Some(1.5));
    nav.navigate("64");
    nav.remember_anchor(4.);
    nav.navigate("1");
    assert_eq!(nav.anchor(), None);
}

#[test]
fn snapshot_rules_do_not_replay_partial_results() {
    assert!(!use_snapshot("album", true, true, false));
    assert!(!use_snapshot("download_jobs", false, true, false));
    assert!(!use_snapshot("wave_preview:x", false, false, false));
    assert!(use_snapshot("wave_preview:x", false, false, true));
    for key in ["likes", "downloads", "download_jobs", "wave"] {
        assert!(!keep_snapshot(key, false, false));
    }
    assert!(!keep_snapshot("wave_preview:x", true, false));
    assert!(keep_snapshot("wave_preview:x", false, false));
    assert!(!keep_snapshot("search:q", false, true));
    assert!(keep_snapshot("search:q", false, false));
}

#[test]
fn metadata_is_deduplicated_only_in_the_same_generation() {
    let nav = State::default();
    let first = nav.request();
    assert!(nav.render_metadata(first, true));
    assert!(!nav.render_metadata(first, true));
    assert!(nav.render_metadata(first, false));
    assert!(nav.render_metadata(nav.request(), true));
}
