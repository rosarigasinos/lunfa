//! The Signal backup import screen (#45).

use super::*;

const KEY: &str = "0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000";

fn opened() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_backup();
    rig
}

#[test]
fn the_demo_backup_imports_and_says_so() {
    let mut rig = opened();
    assert_eq!(rig.hub.backup_state, "");
    assert!(
        !rig.hub.start_backup_import(KEY.into()),
        "no folder picked yet"
    );
    rig.hub.choose_backup_folder(String::from("demo:backup"));
    assert_eq!(rig.hub.backup_folder, lunfa_core::backup::DEMO_BACKUP_PATH);
    assert!(rig.hub.start_backup_import(KEY.into()));
    assert_eq!(rig.hub.backup_state, "starting");
    assert!(rig.pump_until(Duration::from_secs(5), |hub| hub.backup_state == "done"));
    assert_eq!(rig.hub.backup_problem, "");
    assert_eq!(
        rig.hub.backup_progress,
        "Nothing new: everything in the backup is already here."
    );
    rig.hub.close_backup();
    assert_eq!(rig.hub.backup_state, "", "reopening starts over");
    rig.finish();
}

#[test]
fn a_bad_key_or_a_folder_with_no_backup_says_why_and_stays_on_the_form() {
    let mut rig = opened();
    rig.hub.choose_backup_folder(String::from("demo:backup"));
    assert!(!rig.hub.start_backup_import(String::from("not a key")));
    assert!(
        rig.hub.backup_problem.contains("64 letters and digits"),
        "{}",
        rig.hub.backup_problem
    );
    assert!(rig.hub.pending.is_empty(), "nothing went to the core");
    let (dir, url) = super::files::temp_file("main", 1);
    let folder = url.rsplit_once('/').map(|(d, _)| d.to_owned()).unwrap();
    rig.hub.choose_backup_folder(folder);
    assert_eq!(rig.hub.backup_problem, "", "a new folder clears it");
    assert!(rig.hub.start_backup_import(KEY.into()));
    rig.settle();
    assert_eq!(rig.hub.backup_state, "");
    assert!(
        rig.hub.backup_problem.contains("no Signal backup"),
        "{}",
        rig.hub.backup_problem
    );
    assert_eq!(
        rig.hub.last_error, "",
        "the screen says it, not the error bar"
    );
    let _ = std::fs::remove_dir_all(dir);
    rig.finish();
}
