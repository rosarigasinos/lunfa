use super::*;
use lunfa_core::StartupFailure;

/// Startup stopping at the databases, as the core reports it when the keys need the
/// app lock's passphrase (`wrong`: the one tried didn't open them).
fn needs_passphrase(request_id: Option<RequestId>, wrong: bool) -> Event {
    Event::StartupState {
        request_id,
        state: StartupState::OpenDatabase,
        account: None,
        elapsed_ms: 0,
        failure: Some(StartupFailure {
            code: if wrong {
                ErrorCode::WrongPassphrase
            } else {
                ErrorCode::PassphraseNeeded
            },
            account: None,
            reason: String::from("the app database did not open"),
        }),
    }
}

fn opened(request_id: Option<RequestId>) -> Event {
    Event::StartupState {
        request_id,
        state: StartupState::ShowCachedUi,
        account: None,
        elapsed_ms: 0,
        failure: None,
    }
}

fn unlock_requests(rig: &Rig) -> Vec<RequestId> {
    rig.hub
        .pending
        .iter()
        .filter(|(_, p)| matches!(p, Pending::Unlock))
        .map(|(id, _)| *id)
        .collect()
}

#[test]
fn startup_asks_for_the_passphrase_on_the_lock_screen_not_as_a_failure() {
    let mut rig = Rig::demo();
    rig.hub.apply_events(vec![needs_passphrase(None, false)]);
    assert_eq!(rig.hub.lock_cover, "startup");
    assert!(rig.hub.app_lock_enabled);
    assert!(
        !rig.hub.startup_failed,
        "the lock screen asks, not a failure"
    );
    assert!(rig.hub.startup_errors.is_empty());

    rig.hub.unlock_app(String::from("correct horse battery"));
    assert!(rig.hub.lock_busy);
    let sent = unlock_requests(&rig);
    assert_eq!(sent.len(), 1);

    rig.hub.apply_events(vec![opened(sent.first().copied())]);
    assert_eq!(rig.hub.lock_cover, "");
    assert!(!rig.hub.lock_busy);
    assert!(unlock_requests(&rig).is_empty());
    rig.finish();
}

#[test]
fn a_wrong_passphrase_at_startup_says_so_and_asks_again() {
    let mut rig = Rig::demo();
    rig.hub.apply_events(vec![needs_passphrase(None, false)]);
    rig.hub.unlock_app(String::from("not my passphrase"));
    let sent = unlock_requests(&rig).first().copied();
    rig.hub.apply_events(vec![needs_passphrase(sent, true)]);
    assert_eq!(rig.hub.lock_cover, "startup");
    assert!(!rig.hub.lock_busy);
    assert!(
        rig.hub.lock_problem.contains("not right"),
        "{}",
        rig.hub.lock_problem
    );
    rig.hub.unlock_app(String::new());
    assert_eq!(rig.hub.lock_problem, "Type your passphrase.");
    rig.finish();
}

#[test]
fn while_startup_asks_notifications_name_no_one() {
    let mut rig = Rig::demo();
    rig.hub.apply_events(vec![needs_passphrase(None, false)]);
    assert!(rig.hub.lock.covered());
    // The cover closed what was shown and switched notifications to "nothing".
    let closed = rig
        .notes
        .borrow()
        .iter()
        .all(|op| matches!(op, NotifyOp::Close(_)));
    assert!(closed);
    rig.finish();
}

#[test]
fn locking_needs_the_app_lock_on() {
    let mut rig = Rig::demo();
    rig.hub.lock_app();
    assert_eq!(rig.hub.lock_cover, "");
    rig.finish();
}

#[test]
fn a_new_passphrase_is_checked_before_anything_is_sent() {
    let mut rig = Rig::demo();
    rig.hub
        .enable_app_lock(String::from("short"), String::from("short"));
    assert!(rig.hub.lock_setting_problem.contains("at least 8"));
    assert!(!rig.hub.lock_setting_busy);
    rig.hub
        .enable_app_lock(String::from("correct horse"), String::from("correct house"));
    assert!(rig.hub.lock_setting_problem.contains("not the same"));
    rig.hub.disable_app_lock(String::new());
    assert!(
        rig.hub
            .lock_setting_problem
            .contains("Type your passphrase")
    );
    rig.hub.clear_lock_problem();
    assert!(rig.hub.lock_setting_problem.is_empty());
    rig.finish();
}

#[test]
fn the_lock_turns_on_locks_unlocks_and_turns_off_through_the_core() {
    let mut rig = Rig::demo();
    assert!(
        !rig.hub.app_lock_enabled,
        "the demo starts with the lock off"
    );

    rig.hub.enable_app_lock(
        String::from("correct horse battery"),
        String::from("correct horse battery"),
    );
    assert!(rig.hub.lock_setting_busy);
    rig.settle();
    assert!(rig.hub.app_lock_enabled);
    assert!(!rig.hub.lock_setting_busy);
    assert!(rig.hub.lock_setting_problem.is_empty());
    assert_eq!(rig.hub.lock_cover, "", "turning it on doesn't lock");

    rig.hub.lock_app();
    assert_eq!(rig.hub.lock_cover, "locked", "the cover goes up at once");
    rig.settle();
    assert_eq!(rig.hub.lock_cover, "locked");

    rig.hub.unlock_app(String::from("not my passphrase"));
    assert!(rig.hub.lock_busy);
    rig.settle();
    assert_eq!(rig.hub.lock_cover, "locked");
    assert!(!rig.hub.lock_busy);
    assert!(
        rig.hub.lock_problem.contains("not right"),
        "{}",
        rig.hub.lock_problem
    );

    rig.hub.unlock_app(String::from("correct horse battery"));
    rig.settle();
    assert_eq!(rig.hub.lock_cover, "");
    assert!(rig.hub.lock_problem.is_empty());

    rig.hub.change_app_lock(
        String::from("correct horse battery"),
        String::from("staple fiddle"),
        String::from("staple fiddle"),
    );
    rig.settle();
    assert!(
        rig.hub.lock_setting_problem.is_empty(),
        "{}",
        rig.hub.lock_setting_problem
    );

    rig.hub
        .disable_app_lock(String::from("correct horse battery"));
    rig.settle();
    assert!(
        rig.hub.app_lock_enabled,
        "the old passphrase no longer works"
    );
    assert!(
        rig.hub.lock_setting_problem.contains("not right"),
        "{}",
        rig.hub.lock_setting_problem
    );

    rig.hub.disable_app_lock(String::from("staple fiddle"));
    rig.settle();
    assert!(!rig.hub.app_lock_enabled);
    assert!(
        !rig.hub.pending.values().any(|p| matches!(
            p,
            Pending::Unlock | Pending::LockSetting(_) | Pending::LockNow
        )),
        "every lock request was answered"
    );
    rig.finish();
}

#[test]
fn auto_lock_locks_after_the_idle_time_only_when_on() {
    let mut rig = Rig::demo();
    rig.hub.enable_app_lock(
        String::from("correct horse battery"),
        String::from("correct horse battery"),
    );
    rig.settle();
    assert_eq!(rig.hub.auto_lock_minutes, 0, "off by default");
    rig.hub.auto_lock.last_use_ms = 0;
    rig.hub.check_idle();
    assert_eq!(rig.hub.lock_cover, "", "off never locks");

    rig.hub.set_auto_lock(5);
    assert_eq!(rig.hub.auto_lock_minutes, 5);
    rig.hub.check_idle();
    assert_eq!(rig.hub.lock_cover, "", "just used");

    rig.hub.auto_lock.last_use_ms = 0;
    rig.hub.check_idle();
    assert_eq!(rig.hub.lock_cover, "locked");
    rig.settle();

    rig.hub.unlock_app(String::from("correct horse battery"));
    rig.settle();
    assert_eq!(rig.hub.lock_cover, "");
    rig.hub.check_idle();
    assert_eq!(rig.hub.lock_cover, "", "unlocking starts the wait again");

    rig.hub.set_auto_lock(7);
    assert_eq!(rig.hub.auto_lock_minutes, 0, "not one of the choices: off");
    rig.finish();
}

/// The id of the app-lock change waiting for its answer.
fn lock_request(rig: &Rig) -> RequestId {
    *rig.hub
        .pending
        .iter()
        .find(|(_, p)| matches!(p, Pending::LockSetting(_)))
        .map(|(id, _)| id)
        .expect("a lock change is waiting")
}

#[test]
fn an_old_keyring_copy_is_removed_with_the_passphrase_typed_again() {
    let mut rig = Rig::demo();
    rig.hub
        .enable_app_lock("correct horse".into(), "correct horse".into());
    let first = lock_request(&rig);
    // The core turned the lock on but found an old shared copy (#306).
    rig.hub.apply_events(vec![Event::Error {
        request_id: Some(first),
        code: ErrorCode::OldKeyCopies,
        message: "old copies".into(),
    }]);
    assert!(rig.hub.app_lock_enabled, "the lock is on");
    assert!(rig.hub.lock_old_copies, "the settings ask");
    assert_eq!(rig.hub.lock_setting_problem, "");
    assert!(
        !rig.hub
            .pending
            .values()
            .any(|p| matches!(p, Pending::LockSetting(_))),
        "no passphrase is held for later"
    );
    rig.hub.remove_old_key_copies(String::new());
    assert!(rig.hub.lock_old_copies, "it needs the passphrase");
    assert!(rig.hub.lock_setting_problem.contains("passphrase"));
    rig.hub.remove_old_key_copies("correct horse".into());
    assert!(!rig.hub.lock_old_copies);
    let again = lock_request(&rig);
    assert_ne!(again, first, "asked the core again, with the removal");
    rig.settle();
    rig.finish();
}

#[test]
fn not_now_sends_nothing() {
    let mut rig = Rig::demo();
    rig.hub
        .enable_app_lock("correct horse".into(), "correct horse".into());
    let first = lock_request(&rig);
    rig.hub.apply_events(vec![Event::Error {
        request_id: Some(first),
        code: ErrorCode::OldKeyCopies,
        message: "old copies".into(),
    }]);
    rig.hub.dismiss_old_key_copies();
    assert!(!rig.hub.lock_old_copies);
    assert!(
        !rig.hub
            .pending
            .values()
            .any(|p| matches!(p, Pending::LockSetting(_))),
        "nothing sent"
    );
    rig.settle();
    rig.finish();
}

#[test]
fn a_leftover_copy_found_at_startup_is_offered_for_removal() {
    let mut rig = Rig::demo();
    rig.hub.apply_events(vec![Event::AppLock {
        request_id: None,
        enabled: true,
        locked: false,
        old_key_copies: true,
    }]);
    assert!(
        rig.hub.lock_old_copies,
        "the settings ask, from the core's word"
    );
    rig.hub.apply_events(vec![Event::AppLock {
        request_id: None,
        enabled: true,
        locked: false,
        old_key_copies: false,
    }]);
    assert!(!rig.hub.lock_old_copies, "gone once the core says so");
    rig.finish();
}

#[test]
fn keeping_running_is_on_by_default_and_the_switch_saves() {
    use crate::settings::Change;
    let mut rig = Rig::demo();
    let saved = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = std::rc::Rc::clone(&saved);
    rig.hub.on_settings_changed(Box::new(move |change| {
        if let Change::KeepRunning(on) = change {
            log.borrow_mut().push(on);
        }
    }));
    assert!(rig.hub.keep_running, "Telegram Desktop's default");
    rig.hub.set_keep_running(false);
    assert!(!rig.hub.keep_running);
    rig.hub.set_keep_running(false);
    rig.hub.set_keep_running(true);
    assert_eq!(*saved.borrow(), [false, true], "saved once per change");
    rig.finish();
}
