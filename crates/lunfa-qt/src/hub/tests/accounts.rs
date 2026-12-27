use super::*;

fn second() -> AccountId {
    AccountId::try_from(DEMO_SECOND_ACCOUNT).unwrap()
}

fn two_accounts() -> Rig {
    let mut rig = rig(FakeBackend::demo_static_two_accounts, None);
    rig.hub.refresh();
    rig.settle();
    rig
}

fn account_list(rig: &Rig) -> Vec<serde_json::Value> {
    serde_json::from_str(&rig.hub.account_list).unwrap()
}

#[test]
fn one_account_lists_one_entry_and_no_label() {
    let rig = Rig::demo();
    let list = account_list(&rig);
    assert_eq!(list.len(), 1, "QML shows the rail only from two");
    assert_eq!(list[0]["id"], DEMO_ACCOUNT);
    assert_eq!(list[0]["current"], true);
    assert_eq!(rig.hub.account_label(&Rig::account()), None);
    rig.finish();
}

#[test]
fn every_account_s_unread_count_shows_and_the_tray_sums_them() {
    let rig = two_accounts();
    let list = account_list(&rig);
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["current"], true, "the first is shown");
    assert_eq!(list[1]["label"], "Club", "the profile name (#109)");
    assert_eq!(list[1]["initials"], "C");
    assert_eq!(
        list[1]["unread"], 3,
        "Lucas's 3; the muted group's 5 don't count (#70)"
    );
    let first: i64 = rig
        .models
        .chats
        .borrow()
        .iter()
        .map(|r| i64::from(r.unread))
        .sum();
    assert_eq!(list[0]["unread"], first);
    assert_eq!(i64::from(rig.hub.unread_total), first + 3);
    assert_eq!(rig.hub.current_account, DEMO_ACCOUNT);
    rig.finish();
}

#[test]
fn switching_shows_the_other_account_s_chats_at_once_and_back() {
    let mut rig = two_accounts();
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    let firsts = rig.models.chat_titles();
    rig.hub.switch_account(DEMO_SECOND_ACCOUNT.to_owned());
    assert_eq!(
        rig.models.chat_titles(),
        ["Fútbol de los sábados", "Lucas", "Note to Self"],
        "from what was already loaded, before any answer"
    );
    assert_eq!(rig.models.message_count(), 0, "no chat open");
    assert!(rig.hub.current_chat_id.is_empty());
    assert_eq!(rig.hub.current_account, DEMO_SECOND_ACCOUNT);
    rig.settle();
    rig.hub.open_chat("two-lucas".to_owned());
    rig.settle();
    assert!(rig.models.message_count() > 0);
    rig.hub.switch_account(DEMO_ACCOUNT.to_owned());
    assert_eq!(rig.models.chat_titles(), firsts);
    rig.hub.switch_account("nobody".to_owned());
    assert_eq!(
        rig.hub.current_account, DEMO_ACCOUNT,
        "unknown ids are ignored"
    );
    rig.settle();
    rig.finish();
}

#[test]
fn a_message_to_the_other_account_notifies_and_its_click_switches_there() {
    let mut rig = two_accounts();
    rig.take_notes();
    let shown_before = rig.models.chat_titles();
    rig.hub.apply_events(vec![Event::MessageAdded {
        account: second(),
        message: from("w-1", "two-lucas", "Lucas", "¿Y?"),
    }]);
    let notes = rig.take_notes();
    let [NotifyOp::Show(toast)] = notes.as_slice() else {
        panic!("one notification, got {notes:?}");
    };
    assert_eq!(toast.title, "Lucas · Club");
    assert_eq!(toast.body, "¿Y?");
    assert_eq!(
        rig.models.chat_titles(),
        shown_before,
        "the shown list is untouched"
    );
    rig.hub.notification_activated(&toast.group);
    assert_eq!(rig.hub.current_account, DEMO_SECOND_ACCOUNT);
    assert_eq!(rig.hub.current_chat_title, "Lucas");
    rig.settle();
    rig.finish();
}

#[test]
fn the_other_account_s_reads_update_its_badge_and_close_its_notification() {
    let mut rig = two_accounts();
    rig.hub.apply_events(vec![Event::MessageAdded {
        account: second(),
        message: from("w-1", "two-lucas", "Lucas", "¿Y?"),
    }]);
    rig.take_notes();
    let mut lucas = rig
        .hub
        .others
        .get(&second())
        .and_then(|l| l.get(&ChatId::try_from("two-lucas").unwrap()))
        .cloned()
        .unwrap();
    lucas.unread_count = 0;
    rig.hub.apply_events(vec![Event::ChatUpdated {
        account: second(),
        chat: lucas,
    }]);
    assert_eq!(
        account_list(&rig)[1]["unread"],
        0,
        "only the muted group's 5 are left, and they don't count"
    );
    let notes = rig.take_notes();
    assert!(
        matches!(notes.as_slice(), [NotifyOp::Close(Group::Chat(a, c))] if *a == second() && c.as_str() == "two-lucas"),
        "{notes:?}"
    );
    rig.finish();
}

#[test]
fn open_chat_finds_a_chat_in_any_account() {
    let mut rig = rig(FakeBackend::demo_static_two_accounts, Some("two-futbol"));
    rig.hub.refresh();
    rig.settle();
    assert_eq!(rig.hub.current_account, DEMO_SECOND_ACCOUNT);
    assert_eq!(rig.hub.current_chat_title, "Fútbol de los sábados");
    rig.finish();
}

#[test]
fn the_tray_menu_names_each_account_with_its_unread_count() {
    let rig = two_accounts();
    let list = account_list(&rig);
    assert_eq!(
        list[1]["menuText"], "Club (3)",
        "the muted group's 5 don't count"
    );
    let first = list[0]["unread"].as_u64().unwrap();
    let label = list[0]["label"].as_str().unwrap();
    assert_eq!(list[0]["menuText"], format!("{label} ({first})"));
    assert_eq!(crate::hub::accounts::tray_menu_text("Work", 0), "Work");
    assert_eq!(
        crate::hub::accounts::tray_menu_text("Work", 99),
        "Work (99)"
    );
    assert_eq!(
        crate::hub::accounts::tray_menu_text("Work", 100),
        "Work (99+)"
    );
    rig.finish();
}

fn summary(id: AccountId, problem: Option<&str>) -> AccountSummary {
    AccountSummary {
        id,
        name: None,
        problem: problem.map(str::to_owned),
    }
}

#[test]
fn an_account_that_did_not_open_is_marked_until_a_retry_opens_it() {
    let mut rig = two_accounts();
    assert_eq!(account_list(&rig)[1]["problem"], "");
    rig.hub.apply_events(vec![Event::AccountUpdated {
        account: summary(second(), Some("its key is missing from the keyring")),
    }]);
    assert_eq!(
        account_list(&rig)[1]["problem"],
        "its key is missing from the keyring"
    );
    assert_eq!(
        account_list(&rig)[0]["problem"],
        "",
        "the other one is fine"
    );
    // A retry opened it.
    rig.hub.apply_events(vec![Event::AccountUpdated {
        account: summary(second(), None),
    }]);
    assert_eq!(account_list(&rig)[1]["problem"], "");
    rig.finish();
}

#[test]
fn startup_shows_an_account_that_opened() {
    let mut rig = rig(FakeBackend::demo_static_two_accounts, None);
    rig.hub.apply_events(vec![Event::Accounts {
        request_id: RequestId(999),
        accounts: vec![
            summary(
                Rig::account(),
                Some("its database didn't open with its key"),
            ),
            summary(second(), None),
        ],
    }]);
    assert_eq!(rig.hub.current_account, DEMO_SECOND_ACCOUNT);
    assert_eq!(
        account_list(&rig)[0]["problem"],
        "its database didn't open with its key"
    );
    rig.finish();
}

#[test]
fn a_search_hit_in_the_other_account_opens_there_marked_read_and_still_filtered() {
    let mut rig = two_accounts();
    rig.hub.set_viewing(true);
    rig.hub.set_chat_filter(String::from("tomi"));
    rig.hub.search_messages(String::from("tomi"), String::new());
    rig.settle();
    let hits: Vec<serde_json::Value> = serde_json::from_str(&rig.hub.search_hits).unwrap();
    let at = hits
        .iter()
        .position(|h| h["chat"] == "Lucas")
        .unwrap_or_else(|| panic!("Lucas's message is found: {hits:?}"));
    assert_ne!(hits[at]["account"], "", "it says which account");
    rig.hub.open_search_hit(i32::try_from(at).unwrap());
    rig.settle();
    assert_eq!(rig.hub.account.as_ref(), Some(&second()));
    assert_eq!(rig.hub.current_chat_id, "two-lucas");
    let lucas = ChatId::try_from("two-lucas").unwrap();
    assert_eq!(
        rig.hub.chats.get(&lucas).map(|c| c.unread_count),
        Some(0),
        "seen at the hit, so read"
    );
    assert!(
        rig.hub
            .chats
            .rows()
            .iter()
            .all(|r| crate::chats::fold(&r.title).contains("tomi")),
        "the search box still filters the other account's list"
    );
    rig.finish();
}

#[test]
fn an_unlinked_account_is_marked_and_its_chats_cannot_send() {
    let mut rig = rig(FakeBackend::demo_static_unlinked, None);
    rig.hub.refresh();
    rig.settle();
    let list = account_list(&rig);
    assert_eq!(list[0]["unlinked"], false);
    assert_eq!(list[1]["unlinked"], true, "the rail marks it (#50)");
    assert_ne!(rig.hub.connection, "unlinked", "the shown one is fine");
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    assert_eq!(rig.hub.current_chat_gate, "");

    // The core said so once, at start: switching there still knows.
    rig.hub.switch_account(DEMO_SECOND_ACCOUNT.to_owned());
    assert_eq!(rig.hub.connection, "unlinked");
    rig.settle();
    rig.hub.open_chat("two-lucas".to_owned());
    rig.settle();
    assert_eq!(
        rig.hub.current_chat_gate, "unlinked",
        "a bar stands in for the composer"
    );
    assert_eq!(
        rig.hub.connection, "unlinked",
        "chats loading don't clear it"
    );

    rig.hub.switch_account(DEMO_ACCOUNT.to_owned());
    rig.settle();
    assert_ne!(rig.hub.connection, "unlinked");
    rig.hub.open_chat("chat-martin".to_owned());
    rig.settle();
    assert_eq!(rig.hub.current_chat_gate, "");

    // Linked again: the mark goes.
    rig.hub.apply_events(vec![Event::ConnectionState {
        request_id: None,
        account: second(),
        state: ConnectionState::Connected,
    }]);
    assert_eq!(account_list(&rig)[1]["unlinked"], false);
    rig.finish();
}

#[test]
fn another_account_drops_the_search_s_person_but_keeps_its_dates() {
    let mut rig = two_accounts();
    rig.hub.set_search_dates(String::from("year"));
    rig.hub.set_search_sender(String::from("chat-ana"));
    assert_eq!(rig.hub.search_sender, "Ana");
    rig.settle();
    rig.hub.switch_account(String::from(DEMO_SECOND_ACCOUNT));
    rig.settle();
    assert_eq!(
        rig.hub.search_sender, "",
        "Ana is a chat of the other account"
    );
    assert_eq!(rig.hub.search_dates, "year");
    rig.finish();
}

#[test]
fn the_search_s_account_chip_keeps_one_account_s_messages() {
    let mut rig = two_accounts();
    rig.hub.search_messages(String::from("voy"), String::new());
    rig.settle();
    assert!(
        rig.hub.search.hits.iter().any(|h| h.account == second()),
        "the demo's second account has a hit too"
    );
    rig.hub
        .set_search_account(String::from(DEMO_SECOND_ACCOUNT));
    assert_eq!(rig.hub.search_account, DEMO_SECOND_ACCOUNT);
    rig.settle();
    assert!(!rig.hub.search.hits.is_empty());
    assert!(
        rig.hub.search.hits.iter().all(|h| h.account == second()),
        "{:?}",
        rig.hub.search.hits
    );
    rig.hub.set_search_account(String::from("acc-nobody"));
    assert_eq!(
        rig.hub.search_account, DEMO_SECOND_ACCOUNT,
        "an unknown account changes nothing"
    );
    rig.hub.set_search_account(String::new());
    rig.settle();
    assert!(rig.hub.search.hits.iter().any(|h| h.account != second()));
    rig.finish();
}

#[test]
fn with_an_account_picked_from_lists_and_finds_that_account_s_people() {
    let mut rig = two_accounts();
    rig.hub
        .set_search_account(String::from(DEMO_SECOND_ACCOUNT));
    let people = rig.hub.search_people(String::new());
    assert!(people.contains("two-lucas"), "{people}");
    assert!(
        !people.contains("chat-ana"),
        "Ana is the shown account's: {people}"
    );
    rig.hub.set_search_sender(String::from("chat-ana"));
    assert_eq!(
        rig.hub.search_sender, "",
        "not a chat of the account searched"
    );
    rig.hub.set_search_sender(String::from("two-lucas"));
    assert_eq!(rig.hub.search_sender, "Lucas");
    assert_eq!(
        rig.hub.search_account, DEMO_SECOND_ACCOUNT,
        "the chip stays"
    );
    rig.settle();
    assert_eq!(rig.hub.search_state, "found");
    assert!(
        rig.hub
            .search
            .hits
            .iter()
            .all(|h| h.account == second() && h.chat.as_str() == "two-lucas"),
        "{:?}",
        rig.hub.search.hits
    );
    rig.hub.switch_account(String::from(DEMO_SECOND_ACCOUNT));
    rig.settle();
    assert_eq!(
        rig.hub.search_sender, "Lucas",
        "the person was the picked account's, not the shown one's"
    );
    rig.hub.set_search_account(String::from(DEMO_ACCOUNT));
    assert_eq!(
        rig.hub.search_sender, "",
        "Lucas isn't in the first account"
    );
    rig.hub.clear_search_filters();
    rig.settle();
    rig.finish();
}
