//! Linking an account from the window (#213).

use super::*;

/// The next event from the core, waiting for it.
fn next_event(rig: &mut Rig) -> Event {
    for _ in 0..400 {
        if let Ok(event) = rig.events.try_recv() {
            return event;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the core sent nothing");
}

fn no_accounts() -> Rig {
    let mut rig = rig(FakeBackend::new, None);
    rig.hub.refresh();
    rig.settle();
    rig
}

#[test]
fn the_first_link_shows_a_code_then_opens_the_new_account() {
    let mut rig = no_accounts();
    assert_eq!(rig.hub.account_list, "[]", "QML shows the welcome screen");
    rig.hub.start_link(String::new(), true);
    assert_eq!(rig.hub.link_state, "waiting");
    let url = next_event(&mut rig);
    assert!(matches!(url, Event::LinkUrl { .. }), "{url:?}");
    rig.hub.apply_events(vec![url]);
    assert_eq!(rig.hub.link_state, "showing");
    assert!(rig.hub.link_qr.starts_with("data:image/bmp;base64,"));
    assert_eq!(rig.hub.link_countdown, "1:30", "the code's own time");

    rig.settle();
    assert_eq!(rig.hub.link_state, "", "the dialog closes onto the account");
    assert!(rig.hub.link_qr.is_empty(), "the code is forgotten");
    assert_eq!(rig.hub.current_account, "fake-1");
    let list: Vec<serde_json::Value> = serde_json::from_str(&rig.hub.account_list).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn a_second_account_is_added_and_shown() {
    let mut rig = Rig::demo();
    rig.hub.start_link("Lunfa laptop".to_owned(), false);
    rig.settle();
    let list: Vec<serde_json::Value> = serde_json::from_str(&rig.hub.account_list).unwrap();
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(rig.hub.current_account, list[1]["id"].as_str().unwrap());
    assert_eq!(rig.hub.link_state, "");
    rig.finish();
}

#[test]
fn cancel_stops_the_link_quietly_and_a_new_one_can_start() {
    let mut rig = rig(FakeBackend::hanging_link, None);
    rig.hub.refresh();
    rig.settle();
    rig.hub.start_link(String::new(), true);
    let url = next_event(&mut rig);
    rig.hub.apply_events(vec![url]);
    assert_eq!(rig.hub.link_state, "showing");
    rig.hub.cancel_link();
    assert_eq!(rig.hub.link_state, "");
    assert!(rig.hub.link_qr.is_empty(), "the code is forgotten at once");
    rig.settle();
    assert_eq!(rig.hub.link_state, "", "the code doesn't come back");
    assert_eq!(rig.hub.last_error, "", "cancelled is no error");
    assert_eq!(rig.hub.account_list, "[]", "nothing is kept");
    assert!(rig.hub.pending.is_empty(), "{:?}", rig.hub.pending);
    rig.hub.start_link(String::new(), true);
    let url = next_event(&mut rig);
    assert!(matches!(url, Event::LinkUrl { .. }), "not busy: {url:?}");
    rig.hub.apply_events(vec![url]);
    assert_eq!(rig.hub.link_state, "showing");
    rig.hub.cancel_link();
    rig.settle();
    rig.finish();
}

#[test]
fn a_cancel_that_comes_too_late_keeps_and_opens_the_account() {
    let mut rig = rig(FakeBackend::linked_as_cancelled, None);
    rig.hub.refresh();
    rig.settle();
    rig.hub.start_link(String::new(), true);
    let url = next_event(&mut rig);
    rig.hub.apply_events(vec![url]);
    rig.hub.cancel_link();
    rig.settle();
    assert_eq!(rig.hub.link_state, "");
    assert_eq!(
        rig.hub.last_error, "",
        "the late cancel's not_found is quiet"
    );
    assert_eq!(rig.hub.current_account, "fake-1", "the phone had linked it");
    assert!(rig.hub.pending.is_empty(), "{:?}", rig.hub.pending);
    rig.finish();
}

#[test]
fn a_failed_link_says_why_and_try_again_starts_over() {
    let mut rig = rig(|| FakeBackend::failing("no network"), None);
    rig.hub.start_link(String::new(), true);
    rig.settle();
    assert_eq!(rig.hub.link_state, "failed");
    assert_eq!(rig.hub.link_problem, "Couldn't link: no network.");
    assert_eq!(
        rig.hub.last_error, "",
        "the dialog says it, not the error bar"
    );
    rig.hub.start_link(String::new(), true);
    assert_eq!(rig.hub.link_state, "waiting");
    assert_eq!(rig.hub.link_problem, "");
    rig.hub.cancel_link();
    rig.settle();
    rig.finish();
}

#[test]
fn a_device_name_that_is_too_long_is_refused_before_asking() {
    let mut rig = no_accounts();
    rig.hub.start_link("x".repeat(51), true);
    assert_eq!(rig.hub.link_state, "failed");
    assert!(
        rig.hub.link_problem.contains("50 characters"),
        "{}",
        rig.hub.link_problem
    );
    assert!(rig.hub.pending.is_empty());
    rig.finish();
}

#[test]
fn the_real_account_switch_shows_where_it_exists_and_turns_on() {
    // The demo keeps a switch in memory and reports it off.
    let mut rig = Rig::demo();
    assert!(rig.hub.production_link_shown);
    assert!(!rig.hub.production_link);
    rig.hub.set_production_link(true);
    assert!(
        !rig.hub.production_link,
        "it follows the core, not the click"
    );
    rig.settle();
    assert!(rig.hub.production_link);
    rig.hub.set_production_link(false);
    rig.settle();
    assert!(!rig.hub.production_link);
    assert_eq!(rig.hub.last_error, "");
    rig.finish();
}

#[test]
fn no_switch_is_shown_where_the_core_has_none() {
    let mut rig = Rig::demo();
    rig.hub.apply_events(vec![Event::Info {
        request_id: RequestId(999),
        core_version: "0".into(),
        api_version: 2,
        backend: "presage".to_owned(),
        server: Some(Server::Staging),
        production_link: None,
    }]);
    assert!(!rig.hub.production_link_shown);
    rig.hub.set_production_link(true);
    rig.settle();
    assert!(!rig.hub.production_link, "nothing is asked");
    rig.finish();
}

#[test]
fn a_link_refused_by_the_switch_points_to_settings() {
    let mut rig = Rig::demo();
    rig.hub.start_link(String::new(), true);
    let link = *rig
        .hub
        .pending
        .iter()
        .find(|(_, p)| matches!(p, Pending::Link))
        .map(|(id, _)| id)
        .unwrap();
    rig.hub.cancel_link();
    rig.settle();
    // As production answers a link with the switch off.
    rig.hub.pending.insert(link, Pending::Link);
    rig.hub.apply_events(vec![Event::Error {
        request_id: Some(link),
        code: ErrorCode::NotAllowed,
        message: lunfa_core::PRODUCTION_LINK_OFF.to_owned(),
    }]);
    assert_eq!(rig.hub.link_state, "failed");
    assert!(
        rig.hub
            .link_problem
            .contains("Settings › Real Signal account"),
        "{}",
        rig.hub.link_problem
    );
    rig.finish();
}

#[test]
fn a_fresh_code_replaces_the_one_that_ran_out() {
    let mut rig = rig(FakeBackend::hanging_link, None);
    rig.hub.refresh();
    rig.settle();
    rig.hub.start_link(String::new(), true);
    let first = next_event(&mut rig);
    let Event::LinkUrl { for_request, .. } = first else {
        panic!("{first:?}");
    };
    rig.hub.apply_events(vec![first]);
    let old = rig.hub.link_qr.clone();
    rig.hub.apply_events(vec![Event::LinkUrl {
        for_request,
        url: "sgnl://linkdevice?uuid=fresh&pub_key=BQ%2Bnew".to_owned(),
        expires_in_secs: 90,
    }]);
    assert_eq!(rig.hub.link_state, "showing");
    assert_ne!(rig.hub.link_qr, old, "the new code shows");
    assert_eq!(rig.hub.link_countdown, "1:30");
    rig.hub.cancel_link();
    rig.settle();
    rig.finish();
}

#[test]
fn an_unlinked_account_links_again_and_carries_on() {
    let mut rig = rig(FakeBackend::demo_static_unlinked, None);
    rig.hub.refresh();
    rig.settle();
    assert!(
        !rig.hub.prepare_link(true),
        "the shown account is fine: nothing to link again"
    );
    assert_eq!(rig.hub.relink_name, "");

    rig.hub.switch_account(DEMO_SECOND_ACCOUNT.to_owned());
    rig.settle();
    assert_eq!(rig.hub.connection, "unlinked");
    assert!(rig.hub.prepare_link(true));
    assert_eq!(rig.hub.relink_name, "Club", "the dialog names it (#50)");
    rig.hub.start_link(String::new(), false);
    rig.settle();
    assert_eq!(rig.hub.link_state, "", "linked: the dialog closes");
    assert_eq!(rig.hub.relink_name, "");
    assert_eq!(rig.hub.current_account, DEMO_SECOND_ACCOUNT);
    assert_ne!(rig.hub.connection, "unlinked");
    let list: Vec<serde_json::Value> = serde_json::from_str(&rig.hub.account_list).unwrap();
    assert_eq!(list.len(), 2, "the same account, not a new one");
    assert_eq!(list[1]["unlinked"], false);

    // A new account's link names none.
    assert!(rig.hub.prepare_link(false));
    assert_eq!(rig.hub.relink_name, "");
    rig.finish();
}
