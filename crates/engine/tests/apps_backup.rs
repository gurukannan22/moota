use fake_phone::{FakePhone, ShellFault, Value as PhoneValue};
use moota_engine::adb;
use moota_engine::apps::{AppManifest, AppsProgress};
use moota_engine::backup::{self, BackupInfo, Phone, Report};
use moota_engine::kinds::Kind;
use moota_engine::personal::save::PersonalKind;
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read;
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const SERIAL: &str = "FAKEAPP1";
const SECRET_PKG: &str = "com.secretbank.privateapp";
const SECOND_PKG: &str = "com.example.reader";
const LIST_REFUSED: &str = "Android would not let Moota list the apps on this phone";
const PATH_REFUSED: &str = "Android would not let Moota read this app's installer location.";
const REMOVED_REASON: &str =
    "Android no longer lists an installer for this app. It may have been removed from the phone.";
const BAD_PATH_REASON: &str = "Android returned an installer path Moota could not use.";
const CASE_COLLISION_REASON: &str =
    "Two installer files for this app have the same name or differ only in letter case.";
const PACKAGE_CASE_COLLISION_REASON: &str =
    "Another app has the same name apart from capital letters, so this one could not be saved.";
const SIZE_READ_REASON: &str = "The phone could not check the size of this app's installer files.";
const COPY_REFUSED_REASON: &str = "Android would not let Moota copy one of this app's installers.";
const CHANGED_REASON: &str = "An installer file kept changing while it was being copied.";
const CHECK_REFUSED_REASON: &str =
    "The phone could not check this app's installer files after copying.";

fn start_phone() -> FakePhone {
    FakePhone::start_with("127.0.0.1:0".parse().unwrap(), SERIAL, "App Test Phone").unwrap()
}

fn test_phone() -> Phone {
    Phone {
        serial: SERIAL.to_string(),
        model: Some("App Test Phone".to_string()),
    }
}

fn server_for(phone: &FakePhone) -> adb::Server {
    adb::Server::new(phone.addr()).with_command_quiet_limit(Duration::from_secs(2))
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn pattern_bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 29 + 13) % 251) as u8).collect()
}

fn seed_empty_personal(phone: &FakePhone) {
    for (uri, columns) in [
        (
            "content://sms",
            &["date", "type", "thread_id", "read", "address", "body"][..],
        ),
        (
            "content://mms",
            &[
                "date",
                "msg_box",
                "thread_id",
                "read",
                "m_type",
                "sub_cs",
                "sub",
            ][..],
        ),
        (
            "content://mms/part",
            &["mid", "seq", "chset", "ct", "name", "cl", "text"][..],
        ),
        (
            "content://com.android.contacts/contacts",
            &["starred", "photo_id", "photo_file_id", "display_name"][..],
        ),
        (
            "content://com.android.contacts/data",
            &[
                "contact_id",
                "raw_contact_id",
                "name_raw_contact_id",
                "is_primary",
                "is_super_primary",
                "mimetype",
                "data1",
                "data2",
                "data3",
                "data4",
                "data5",
                "data6",
                "data7",
                "data8",
                "data9",
                "data10",
            ][..],
        ),
        (
            "content://com.android.contacts/groups",
            &["deleted", "title"][..],
        ),
        (
            "content://call_log/calls",
            &[
                "date",
                "duration",
                "type",
                "presentation",
                "features",
                "is_read",
                "number",
                "post_dial_digits",
                "via_number",
                "name",
                "numberlabel",
                "countryiso",
                "geocoded_location",
                "subscription_id",
            ][..],
        ),
        (
            "content://com.android.calendar/calendars",
            &[
                "deleted",
                "calendar_displayName",
                "account_name",
                "account_type",
                "calendar_timezone",
            ][..],
        ),
        (
            "content://com.android.calendar/events",
            &[
                "calendar_id",
                "dtstart",
                "dtend",
                "allDay",
                "eventStatus",
                "availability",
                "accessLevel",
                "original_id",
                "originalInstanceTime",
                "originalAllDay",
                "deleted",
                "title",
                "description",
                "eventLocation",
                "eventTimezone",
                "eventEndTimezone",
                "duration",
                "rrule",
                "rdate",
                "exrule",
                "exdate",
                "organizer",
                "uid2445",
            ][..],
        ),
        (
            "content://com.android.calendar/reminders",
            &["event_id", "minutes", "method"][..],
        ),
        (
            "content://com.android.calendar/attendees",
            &[
                "event_id",
                "attendeeStatus",
                "attendeeRelationship",
                "attendeeType",
                "attendeeName",
                "attendeeEmail",
            ][..],
        ),
    ] {
        let mut row = vec![("_id", PhoneValue::Int(1))];
        row.extend(columns.iter().map(|column| (*column, PhoneValue::Null)));
        phone.put_row(uri, &row);
        phone.remove_row(uri, 1);
    }
}

fn read_info(folder: &Path) -> BackupInfo {
    backup::read_info(folder).unwrap().expect("moota.json")
}

fn read_report(folder: &Path) -> Report {
    serde_json::from_slice(&fs::read(folder.join("last-report.json")).unwrap()).unwrap()
}

fn read_manifest(folder: &Path, package: &str) -> AppManifest {
    let path = folder.join("Apps").join(package).join("app.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn assert_no_part_files(folder: &Path) {
    let unfinished = folder.join("Unfinished");
    if unfinished.exists() {
        assert!(
            fs::read_dir(&unfinished).unwrap().next().is_none(),
            "leftover files in Unfinished"
        );
    }
}

fn run_binary(server: SocketAddr, args: &[&OsStr]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_moota-cli"))
        .arg("--server")
        .arg(server.to_string())
        .arg("--serial")
        .arg(SERIAL)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn moota-cli");

    let mut child_out = child.stdout.take().expect("stdout");
    let mut child_err = child.stderr.take().expect("stderr");
    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_out.read_to_end(&mut buf);
        buf
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_err.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("moota-cli timed out");
        }
        thread::sleep(Duration::from_millis(10));
    };

    Output {
        status,
        stdout: out_handle.join().expect("stdout join"),
        stderr: err_handle.join().expect("stderr join"),
    }
}

#[test]
fn single_and_split_apps_are_saved_checked_and_recorded() {
    let phone = start_phone();
    let single_bytes = b"invented-single-apk-bytes";
    let split_base = b"invented-split-base-bytes";
    let split_lang = b"invented-split-lang-en-bytes";
    let split_abi = b"invented-split-arm64-bytes";
    phone.put_app(
        "com.example.single",
        Some(10),
        Some("1.0"),
        &[("/data/app/single/base.apk", single_bytes)],
    );
    phone.put_app(
        "com.example.split",
        Some(24),
        Some("2.4.0"),
        &[
            ("/data/app/split/base.apk", split_base),
            ("/data/app/split/split_config.arm64_v8a.apk", split_abi),
            ("/data/app/split/split_en.apk", split_lang),
        ],
    );
    let dest = TempDir::new().unwrap();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();
    let report = backup::run(
        &server,
        &test_phone(),
        &scan,
        &Kind::ALL,
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();

    assert!(report.finished);
    let apps = report.apps.expect("apps report");
    assert!(apps.refused.is_none());
    assert!(apps.problems.is_empty());
    assert_eq!(apps.locked, vec!["com.example.single", "com.example.split"]);
    assert_eq!(apps.apps.len(), 2);
    assert!(apps.apps.iter().all(|a| a.saved && !a.already_saved));
    assert_eq!(read_info(dest.path()).backups[0].problems, 0);

    let single_manifest = read_manifest(dest.path(), "com.example.single");
    assert_eq!(single_manifest.version_code, Some(10));
    assert_eq!(single_manifest.version_name.as_deref(), Some("1.0"));
    assert_eq!(single_manifest.label, None);
    assert_eq!(single_manifest.files.len(), 1);
    assert_eq!(single_manifest.files[0].sha256, sha256_hex(single_bytes));
    assert_eq!(
        fs::read(dest.path().join("Apps/com.example.single/base.apk")).unwrap(),
        single_bytes
    );

    let split_manifest = read_manifest(dest.path(), "com.example.split");
    assert_eq!(split_manifest.version_code, Some(24));
    assert_eq!(split_manifest.version_name.as_deref(), Some("2.4.0"));
    assert_eq!(split_manifest.files.len(), 3);
    assert_eq!(
        fs::read(dest.path().join("Apps/com.example.split/base.apk")).unwrap(),
        split_base
    );
    assert_eq!(
        fs::read(
            dest.path()
                .join("Apps/com.example.split/split_config.arm64_v8a.apk")
        )
        .unwrap(),
        split_abi
    );
    assert_eq!(
        fs::read(dest.path().join("Apps/com.example.split/split_en.apk")).unwrap(),
        split_lang
    );
    assert_no_part_files(dest.path());
}

#[test]
fn no_apps_and_apps_only_backup_work_and_empty_choice_refuses() {
    let phone = start_phone();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();

    // Choosing nothing at all still fails without creating the destination folder.
    let missing_root = TempDir::new().unwrap();
    let missing_dest = missing_root.path().join("never-created");
    let err = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        false,
        &missing_dest,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("at least one kind"));
    assert!(!missing_dest.exists());

    // Apps-only with zero apps succeeds cleanly and creates no Apps folder.
    let dest = TempDir::new().unwrap();
    let report = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    let apps = report.apps.expect("apps report");
    assert!(apps.apps.is_empty());
    assert!(apps.locked.is_empty());
    assert!(apps.problems.is_empty());
    assert!(apps.refused.is_none());
    assert!(!dest.path().join("Apps").exists());
    assert_eq!(read_info(dest.path()).backups[0].problems, 0);
}

#[test]
fn refusal_of_each_command_reports_reason_and_counts_problems() {
    // 1. pm list packages refused (good app installed, only list command fails).
    let phone_list = start_phone();
    phone_list.put(b"/storage/emulated/0/song.mp3", b"song", 1_700_000_001);
    phone_list.put_app(
        SECRET_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/s/base.apk", b"apk")],
    );
    phone_list.set_pm_list_fault(Some(ShellFault::Reply {
        stdout: Vec::new(),
        stderr: b"SecurityException: permission denied\n".to_vec(),
        status: 1,
    }));
    let dest_list = TempDir::new().unwrap();
    let server_list = server_for(&phone_list);
    let scan_list = backup::scan(&server_list, phone_list.serial()).unwrap();
    let r_list = backup::run(
        &server_list,
        &test_phone(),
        &scan_list,
        &Kind::ALL,
        &[],
        true,
        dest_list.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(r_list.finished);
    assert_eq!(r_list.copied, 1);
    let apps_list = r_list.apps.expect("apps report");
    assert_eq!(apps_list.refused.as_deref(), Some(LIST_REFUSED));
    assert_eq!(read_info(dest_list.path()).backups[0].problems, 1);

    // 2. pm path refused for one app while the other succeeds.
    let phone_path = start_phone();
    phone_path.put_app(
        SECRET_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/s/base.apk", b"apk")],
    );
    phone_path.put_app(
        SECOND_PKG,
        Some(2),
        Some("2.0"),
        &[("/data/app/r/base.apk", b"reader")],
    );
    phone_path.set_pm_path_fault(
        SECRET_PKG,
        Some(ShellFault::Reply {
            stdout: Vec::new(),
            stderr: b"Error: permission denied\n".to_vec(),
            status: 1,
        }),
    );
    let dest_path = TempDir::new().unwrap();
    let server_path = server_for(&phone_path);
    let scan_path = backup::scan(&server_path, phone_path.serial()).unwrap();
    let r_path = backup::run(
        &server_path,
        &test_phone(),
        &scan_path,
        &[],
        &[],
        true,
        dest_path.path(),
        &mut |_| {},
    )
    .unwrap();
    let apps_path = r_path.apps.expect("apps report");
    let secret = apps_path
        .apps
        .iter()
        .find(|a| a.package == SECRET_PKG)
        .unwrap();
    assert!(!secret.saved);
    assert_eq!(secret.reason.as_deref(), Some(PATH_REFUSED));
    assert!(
        apps_path
            .apps
            .iter()
            .find(|a| a.package == SECOND_PKG)
            .unwrap()
            .saved
    );
    assert_eq!(read_info(dest_path.path()).backups[0].problems, 1);

    // 3. dumpsys package refused: installer is still saved with null version fields.
    let phone_dump = start_phone();
    phone_dump.put_app(
        SECRET_PKG,
        Some(7),
        Some("7.0"),
        &[("/data/app/s/base.apk", b"apk-bytes")],
    );
    phone_dump.set_dumpsys_fault(
        SECRET_PKG,
        Some(ShellFault::Reply {
            stdout: Vec::new(),
            stderr: b"SecurityException: denied\n".to_vec(),
            status: 1,
        }),
    );
    let dest_dump = TempDir::new().unwrap();
    let server_dump = server_for(&phone_dump);
    let scan_dump = backup::scan(&server_dump, phone_dump.serial()).unwrap();
    let r_dump = backup::run(
        &server_dump,
        &test_phone(),
        &scan_dump,
        &[],
        &[],
        true,
        dest_dump.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(r_dump.apps.expect("apps report").apps[0].saved);
    let manifest_dump = read_manifest(dest_dump.path(), SECRET_PKG);
    assert_eq!(manifest_dump.version_code, None);
    assert_eq!(manifest_dump.version_name, None);
    assert_eq!(read_info(dest_dump.path()).backups[0].problems, 0);

    // 4. stat -c '%s' refused.
    let phone_stat = start_phone();
    phone_stat.put_app(
        SECRET_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/s/base.apk", b"apk-bytes")],
    );
    phone_stat.set_stat_fault(
        b"/data/app/s/base.apk",
        Some(ShellFault::Reply {
            stdout: b"unreadable\n".to_vec(),
            stderr: Vec::new(),
            status: 0,
        }),
    );
    let dest_stat = TempDir::new().unwrap();
    let server_stat = server_for(&phone_stat);
    let scan_stat = backup::scan(&server_stat, phone_stat.serial()).unwrap();
    let r_stat = backup::run(
        &server_stat,
        &test_phone(),
        &scan_stat,
        &[],
        &[],
        true,
        dest_stat.path(),
        &mut |_| {},
    )
    .unwrap();
    let stat_app = &r_stat.apps.expect("apps report").apps[0];
    assert!(!stat_app.saved);
    assert_eq!(stat_app.reason.as_deref(), Some(SIZE_READ_REASON));
    assert_eq!(read_info(dest_stat.path()).backups[0].problems, 1);

    // 5. sha256sum refused.
    let phone_sum = start_phone();
    phone_sum.put_app(
        SECRET_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/s/base.apk", b"apk-bytes")],
    );
    phone_sum.set_checksum_fault(
        b"/data/app/s/base.apk",
        Some(ShellFault::Reply {
            stdout: b"unreadable\n".to_vec(),
            stderr: Vec::new(),
            status: 0,
        }),
    );
    let dest_sum = TempDir::new().unwrap();
    let server_sum = server_for(&phone_sum);
    let scan_sum = backup::scan(&server_sum, phone_sum.serial()).unwrap();
    let r_sum = backup::run(
        &server_sum,
        &test_phone(),
        &scan_sum,
        &[],
        &[],
        true,
        dest_sum.path(),
        &mut |_| {},
    )
    .unwrap();
    let sum_app = &r_sum.apps.expect("apps report").apps[0];
    assert!(!sum_app.saved);
    assert_eq!(sum_app.reason.as_deref(), Some(CHECK_REFUSED_REASON));
    assert!(!dest_sum.path().join("Apps").exists());
    assert_eq!(read_info(dest_sum.path()).backups[0].problems, 1);

    // 6. sync RECV refused.
    let phone_recv = start_phone();
    phone_recv.put_app(
        SECRET_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/s/base.apk", b"apk-bytes")],
    );
    phone_recv.refuse_recv(b"/data/app/s/base.apk", "Permission denied");
    let dest_recv = TempDir::new().unwrap();
    let server_recv = server_for(&phone_recv);
    let scan_recv = backup::scan(&server_recv, phone_recv.serial()).unwrap();
    let r_recv = backup::run(
        &server_recv,
        &test_phone(),
        &scan_recv,
        &[],
        &[],
        true,
        dest_recv.path(),
        &mut |_| {},
    )
    .unwrap();
    let recv_app = &r_recv.apps.expect("apps report").apps[0];
    assert!(!recv_app.saved);
    assert_eq!(recv_app.reason.as_deref(), Some(COPY_REFUSED_REASON));
    assert!(!dest_recv.path().join("Apps").exists());
    assert_eq!(read_info(dest_recv.path()).backups[0].problems, 1);
}

#[test]
fn missing_end_status_is_an_error_for_every_command() {
    type FaultCase = (&'static str, fn(&FakePhone));
    let cases: [FaultCase; 5] = [
        ("pm list packages", |phone| {
            phone.set_pm_list_fault(Some(ShellFault::Cut {
                stdout: format!("package:{SECRET_PKG}\n").into_bytes(),
            }));
        }),
        ("pm path", |phone| {
            phone.set_pm_path_fault(
                SECRET_PKG,
                Some(ShellFault::Cut {
                    stdout: b"package:/data/app/s/base.apk\n".to_vec(),
                }),
            );
        }),
        ("dumpsys package", |phone| {
            phone.set_dumpsys_fault(
                SECRET_PKG,
                Some(ShellFault::Cut {
                    stdout: format!("Packages:\n  Package [{SECRET_PKG}] (abc):\n").into_bytes(),
                }),
            );
        }),
        ("stat", |phone| {
            phone.set_stat_fault(
                b"/data/app/s/base.apk",
                Some(ShellFault::Cut {
                    stdout: b"9\n".to_vec(),
                }),
            );
        }),
        ("sha256sum", |phone| {
            phone.set_checksum_fault(
                b"/data/app/s/base.apk",
                Some(ShellFault::Cut {
                    stdout: format!("{}  -\n", sha256_hex(b"apk-bytes")).into_bytes(),
                }),
            );
        }),
    ];

    for (name, inject) in cases {
        let phone = start_phone();
        phone.put_app(
            SECRET_PKG,
            Some(1),
            Some("1.0"),
            &[("/data/app/s/base.apk", b"apk-bytes")],
        );
        inject(&phone);
        let dest = TempDir::new().unwrap();
        let server = server_for(&phone);
        let scan = backup::scan(&server, phone.serial()).unwrap();
        let err = backup::run(
            &server,
            &test_phone(),
            &scan,
            &[],
            &[],
            true,
            dest.path(),
            &mut |_| {},
        )
        .unwrap_err();
        let lost = err
            .chain()
            .find_map(|c| c.downcast_ref::<adb::Error>())
            .unwrap_or_else(|| panic!("{name}: expected adb::Error, got {err:#}"));
        assert!(
            matches!(lost, adb::Error::Lost(_)),
            "{name}: expected Lost, got {lost:?}"
        );
        let msg = format!("{err:#}");
        assert!(
            !msg.contains(SECRET_PKG),
            "{name}: package name leaked in error: {msg}"
        );
        assert!(!dest.path().join("Apps").exists(), "{name}: saved app");
        assert!(
            !read_report(dest.path()).finished,
            "{name}: marked finished"
        );
        assert_no_part_files(dest.path());
    }
}

#[test]
fn bad_package_and_path_lines_and_case_collisions_are_handled() {
    let phone = start_phone();
    phone.put_app(
        "com.example.good",
        Some(1),
        Some("1.0"),
        &[("/data/app/good/base.apk", b"good")],
    );
    phone.put_app(
        "com.example.badpath",
        Some(1),
        Some("1.0"),
        &[("/data/app/badpath/base.apk", b"base")],
    );
    phone.put_app(
        "com.example.case",
        Some(1),
        Some("1.0"),
        &[
            ("/data/app/case/Base.apk", b"upper"),
            ("/data/app/case/base.apk", b"lower"),
        ],
    );
    phone.set_pm_list_extra_lines(vec![
        "package:badpkg".into(),
        "package:nul.reserved".into(),
        "unexpected line".into(),
    ]);
    phone.set_pm_path_extra_lines(
        "com.example.badpath",
        vec!["package:/data/app/../evil.apk".into()],
    );

    let dest = TempDir::new().unwrap();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();
    let report = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    let apps = report.apps.expect("apps report");
    assert_eq!(apps.problems.len(), 2);
    assert!(apps.problems[0].contains("3 lines in the app list"));
    assert!(apps.problems[1].contains("1 installer path"));
    assert!(
        apps.apps
            .iter()
            .find(|a| a.package == "com.example.good")
            .unwrap()
            .saved
    );
    assert_eq!(
        apps.apps
            .iter()
            .find(|a| a.package == "com.example.badpath")
            .unwrap()
            .reason
            .as_deref(),
        Some(BAD_PATH_REASON)
    );
    assert_eq!(
        apps.apps
            .iter()
            .find(|a| a.package == "com.example.case")
            .unwrap()
            .reason
            .as_deref(),
        Some(CASE_COLLISION_REASON)
    );
    assert!(!dest.path().join("Apps/com.example.badpath").exists());
    assert!(!dest.path().join("Apps/com.example.case").exists());
    // 2 failed apps + 2 counted problem lines.
    assert_eq!(read_info(dest.path()).backups[0].problems, 4);
}

#[test]
fn app_gone_midway_and_failing_split_leave_other_apps_saved() {
    let phone = start_phone();
    phone.put_app(
        "com.example.alpha",
        Some(1),
        Some("1.0"),
        &[("/data/app/alpha/base.apk", b"alpha")],
    );
    phone.put_app(
        "com.example.gone",
        Some(1),
        Some("1.0"),
        &[("/data/app/gone/base.apk", b"gone")],
    );
    phone.put_app(
        "com.example.splitfail",
        Some(1),
        Some("1.0"),
        &[
            ("/data/app/sf/base.apk", b"base"),
            ("/data/app/sf/split_en.apk", b"split"),
        ],
    );
    phone.set_pm_path_fault(
        "com.example.gone",
        Some(ShellFault::Reply {
            stdout: Vec::new(),
            stderr: Vec::new(),
            status: 1,
        }),
    );
    phone.refuse_recv(b"/data/app/sf/split_en.apk", "Permission denied");

    let dest = TempDir::new().unwrap();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();
    let report = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    let apps = report.apps.expect("apps report");
    assert!(
        apps.apps
            .iter()
            .find(|a| a.package == "com.example.alpha")
            .unwrap()
            .saved
    );
    assert_eq!(
        apps.apps
            .iter()
            .find(|a| a.package == "com.example.gone")
            .unwrap()
            .reason
            .as_deref(),
        Some(REMOVED_REASON)
    );
    assert_eq!(
        apps.apps
            .iter()
            .find(|a| a.package == "com.example.splitfail")
            .unwrap()
            .reason
            .as_deref(),
        Some(COPY_REFUSED_REASON)
    );
    assert!(dest.path().join("Apps/com.example.alpha/base.apk").exists());
    assert!(!dest.path().join("Apps/com.example.gone").exists());
    assert!(!dest.path().join("Apps/com.example.splitfail").exists());
    assert_eq!(read_info(dest.path()).backups[0].problems, 2);
    assert_no_part_files(dest.path());
}

#[test]
fn pull_cut_short_and_unplugged_halfway_preserve_earlier_app_and_resume() {
    let phone = start_phone();
    let big = pattern_bytes(200_000);
    phone.put_app(
        "com.example.first",
        Some(1),
        Some("1.0"),
        &[("/data/app/first/base.apk", b"first")],
    );
    phone.put_app(
        SECRET_PKG,
        Some(2),
        Some("2.0"),
        &[("/data/app/second/base.apk", &big)],
    );
    phone.set_drop_halfway(Some(b"/data/app/second/base.apk"));

    let dest = TempDir::new().unwrap();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();
    let err = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(err
        .chain()
        .any(|c| matches!(c.downcast_ref::<adb::Error>(), Some(adb::Error::Lost(_)))));
    assert!(!format!("{err:#}").contains(SECRET_PKG));

    assert!(dest.path().join("Apps/com.example.first/base.apk").exists());
    assert!(!dest.path().join("Apps").join(SECRET_PKG).exists());
    assert_no_part_files(dest.path());
    let partial = read_report(dest.path());
    assert!(!partial.finished);
    let partial_apps = partial.apps.expect("partial apps report");
    assert_eq!(partial_apps.apps.len(), 1);
    assert_eq!(partial_apps.apps[0].package, "com.example.first");
    assert!(partial_apps.apps[0].saved);
    assert!(!read_info(dest.path()).backups[0].finished);

    phone.set_drop_halfway(None);
    phone.clear_recv_log();
    let resumed = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(resumed.finished);
    let apps = resumed.apps.expect("apps report");
    assert!(
        apps.apps
            .iter()
            .find(|a| a.package == "com.example.first")
            .unwrap()
            .already_saved
    );
    assert!(
        apps.apps
            .iter()
            .find(|a| a.package == SECRET_PKG)
            .unwrap()
            .saved
    );
    assert_eq!(
        phone.recv_log(),
        vec![b"/data/app/second/base.apk".to_vec()]
    );
    assert_eq!(
        fs::read(dest.path().join("Apps").join(SECRET_PKG).join("base.apk")).unwrap(),
        big
    );
}

#[test]
fn bytes_that_differ_retry_once_and_reject_always_corrupt() {
    let phone = start_phone();
    phone.put_app(
        "com.example.once",
        Some(1),
        Some("1.0"),
        &[("/data/app/once/base.apk", b"good-once")],
    );
    phone.put_app(
        "com.example.always",
        Some(1),
        Some("1.0"),
        &[("/data/app/always/base.apk", b"good-always")],
    );
    phone.set_corrupt_once(b"/data/app/once/base.apk");
    phone.set_corrupt_always(b"/data/app/always/base.apk");

    let dest = TempDir::new().unwrap();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();
    let report = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    let apps = report.apps.expect("apps report");
    assert!(
        apps.apps
            .iter()
            .find(|a| a.package == "com.example.once")
            .unwrap()
            .saved
    );
    assert_eq!(
        fs::read(dest.path().join("Apps/com.example.once/base.apk")).unwrap(),
        b"good-once"
    );
    let always = apps
        .apps
        .iter()
        .find(|a| a.package == "com.example.always")
        .unwrap();
    assert!(!always.saved);
    assert_eq!(always.reason.as_deref(), Some(CHANGED_REASON));
    assert!(!dest.path().join("Apps/com.example.always").exists());
    assert_eq!(read_info(dest.path()).backups[0].problems, 1);
    assert_no_part_files(dest.path());
}

#[test]
fn stop_between_apps_and_inside_pull_preserve_progress_and_resume() {
    // 1. Stop between apps (after com.example.alpha is saved, on com.example.zeta pm path).
    let phone = start_phone();
    phone.put_app(
        "com.example.alpha",
        Some(1),
        Some("1.0"),
        &[("/data/app/alpha/base.apk", b"alpha")],
    );
    phone.put_app(
        "com.example.zeta",
        Some(1),
        Some("1.0"),
        &[("/data/app/zeta/base.apk", b"zeta")],
    );
    let stop = Arc::new(AtomicBool::new(false));
    phone.set_stop_after_pm_path("com.example.zeta", Some(Arc::clone(&stop)));
    let dest = TempDir::new().unwrap();
    let server = server_for(&phone).with_stop(stop);
    let scan = backup::scan(&server_for(&phone), phone.serial()).unwrap();
    let err = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(
        err.downcast_ref::<adb::Error>(),
        Some(adb::Error::Stopped)
    ));
    assert!(dest.path().join("Apps/com.example.alpha/base.apk").exists());
    assert!(!dest.path().join("Apps/com.example.zeta").exists());
    assert_eq!(phone.recv_log(), vec![b"/data/app/alpha/base.apk".to_vec()]);
    let partial = read_report(dest.path());
    assert!(!partial.finished);
    assert_eq!(partial.apps.expect("partial apps").apps.len(), 1);
    assert_no_part_files(dest.path());

    phone.clear_recv_log();
    let resumed = backup::run(
        &server_for(&phone),
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(resumed.finished);
    assert_eq!(phone.recv_log(), vec![b"/data/app/zeta/base.apk".to_vec()]);

    // 2. Stop inside a stalled APK pull.
    let phone2 = start_phone();
    let big = pattern_bytes(200_000);
    phone2.put_app(
        SECRET_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/big/base.apk", &big)],
    );
    phone2.set_stall_halfway(Some(b"/data/app/big/base.apk"));
    let stop2 = Arc::new(AtomicBool::new(false));
    let stop2_bg = Arc::clone(&stop2);
    let server2 = adb::Server::new(phone2.addr())
        .with_quiet_limit(Duration::from_secs(30))
        .with_stop(stop2);
    let scan2 = backup::scan(&server_for(&phone2), phone2.serial()).unwrap();
    let dest2 = TempDir::new().unwrap();
    let stopper = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        stop2_bg.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let err2 = backup::run(
        &server2,
        &test_phone(),
        &scan2,
        &[],
        &[],
        true,
        dest2.path(),
        &mut |_| {},
    )
    .unwrap_err();
    stopper.join().unwrap();
    assert!(matches!(
        err2.downcast_ref::<adb::Error>(),
        Some(adb::Error::Stopped)
    ));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!dest2.path().join("Apps").exists());
    assert_no_part_files(dest2.path());

    phone2.set_stall_halfway(None);
    let finished2 = backup::run(
        &server_for(&phone2),
        &test_phone(),
        &scan2,
        &[],
        &[],
        true,
        dest2.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(finished2.finished);
    assert_eq!(
        fs::read(dest2.path().join("Apps").join(SECRET_PKG).join("base.apk")).unwrap(),
        big
    );
}

#[test]
fn second_run_fetches_nothing_and_update_moves_old_version_to_older_versions() {
    let phone = start_phone();
    phone.put_app(
        SECOND_PKG,
        Some(1),
        Some("1.0"),
        &[
            ("/data/app/r/base.apk", b"base-v1"),
            ("/data/app/r/split_en.apk", b"lang-v1"),
        ],
    );
    let dest = TempDir::new().unwrap();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();

    // Run 1: saves v1.
    let r1 = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(r1.apps.expect("apps").apps[0].saved);
    assert!(!dest.path().join("Older versions").exists());

    // Run 2: unchanged -> fetches nothing.
    phone.clear_recv_log();
    let r2 = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    let a2 = &r2.apps.expect("apps").apps[0];
    assert!(a2.saved);
    assert!(a2.already_saved);
    assert!(phone.recv_log().is_empty());
    assert!(!dest.path().join("Older versions").exists());

    // Run 3: same sizes, bumped versionCode -> fetches v2 and moves v1 to Older versions.
    phone.put_app(
        SECOND_PKG,
        Some(2),
        Some("1.1"),
        &[
            ("/data/app/r/base.apk", b"base-v2"),
            ("/data/app/r/split_en.apk", b"lang-v2"),
        ],
    );
    phone.clear_recv_log();
    let r3 = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    let a3 = &r3.apps.expect("apps").apps[0];
    assert!(a3.saved);
    assert!(!a3.already_saved);
    assert_eq!(phone.recv_log().len(), 2);

    let current = dest.path().join("Apps").join(SECOND_PKG);
    assert_eq!(fs::read(current.join("base.apk")).unwrap(), b"base-v2");
    assert_eq!(fs::read(current.join("split_en.apk")).unwrap(), b"lang-v2");
    assert_eq!(read_manifest(dest.path(), SECOND_PKG).version_code, Some(2));

    let older_root = dest.path().join("Older versions");
    let stamp = fs::read_dir(&older_root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let old_app = stamp.join("Apps").join(SECOND_PKG);
    assert_eq!(fs::read(old_app.join("base.apk")).unwrap(), b"base-v1");
    assert_eq!(fs::read(old_app.join("split_en.apk")).unwrap(), b"lang-v1");
    let old_manifest: AppManifest =
        serde_json::from_slice(&fs::read(old_app.join("app.json")).unwrap()).unwrap();
    assert_eq!(old_manifest.version_code, Some(1));
}

#[test]
fn held_lock_refuses_backup_without_running_apps_commands() {
    let phone = start_phone();
    phone.put_app(
        SECRET_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/s/base.apk", b"apk")],
    );
    let dest = TempDir::new().unwrap();
    let lock_file = File::create(dest.path().join("in-use.lock")).unwrap();
    assert!(fs4::fs_std::FileExt::try_lock_exclusive(&lock_file).unwrap());

    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();
    let err = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("another backup is already writing to"));
    assert!(phone.query_log().is_empty());
    assert!(phone.recv_log().is_empty());
    assert!(!dest.path().join("Apps").exists());

    let _ = fs4::fs_std::FileExt::unlock(&lock_file);
}

#[test]
fn apps_run_after_personal_kinds_inside_the_same_backup() {
    let phone = start_phone();
    seed_empty_personal(&phone);
    phone.put_app(
        SECOND_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/r/base.apk", b"reader")],
    );
    let dest = TempDir::new().unwrap();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();
    let report = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[PersonalKind::Calls],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(report.personal.len(), 1);
    assert!(report.apps.expect("apps report").apps[0].saved);

    let log: Vec<String> = phone
        .query_log()
        .into_iter()
        .map(|q| String::from_utf8_lossy(&q).into_owned())
        .collect();
    let last_personal = log
        .iter()
        .rposition(|q| q.starts_with("content query "))
        .expect("personal query ran");
    let first_pm = log
        .iter()
        .position(|q| q == "pm list packages -3 --user 0")
        .expect("pm list ran");
    assert!(last_personal < first_pm, "log order was: {log:?}");
}

#[test]
fn cli_supports_no_apps_prints_locked_count_and_never_leaks_package_names() {
    let phone = start_phone();
    seed_empty_personal(&phone);
    phone.put(b"/storage/emulated/0/ok.txt", b"ok", 1_700_000_001);
    phone.put_app(
        SECRET_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/s/base.apk", b"secret")],
    );
    phone.put_app(
        SECOND_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/r/base.apk", b"reader")],
    );

    // 1. Default CLI run saves apps and closes with count, without printing package names.
    let dest1 = TempDir::new().unwrap();
    let out1 = run_binary(
        phone.addr(),
        &[OsStr::new("backup"), dest1.path().as_os_str()],
    );
    assert_eq!(
        out1.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    let stderr1 = String::from_utf8_lossy(&out1.stderr);
    assert!(
        stdout1.contains("2 apps have their own data kept private by Android"),
        "stdout: {stdout1}"
    );
    assert!(!stdout1.contains(SECRET_PKG), "stdout leaked pkg");
    assert!(!stdout1.contains(SECOND_PKG), "stdout leaked pkg");
    assert!(!stderr1.contains(SECRET_PKG), "stderr leaked pkg");
    assert!(!stderr1.contains(SECOND_PKG), "stderr leaked pkg");
    assert!(read_report(dest1.path())
        .apps
        .expect("apps in report")
        .locked
        .contains(&SECRET_PKG.to_string()));

    // 2. Failing app returns exit code 2 without printing package name anywhere outside report.
    phone.refuse_recv(b"/data/app/s/base.apk", "Permission denied");
    let dest2 = TempDir::new().unwrap();
    let out2 = run_binary(
        phone.addr(),
        &[OsStr::new("backup"), dest2.path().as_os_str()],
    );
    assert_eq!(out2.status.code(), Some(2));
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    assert!(!stdout2.contains(SECRET_PKG), "stdout leaked pkg");
    assert!(!stderr2.contains(SECRET_PKG), "stderr leaked pkg");
    assert!(
        stdout2.contains("1 could not be saved"),
        "stdout: {stdout2}"
    );

    // 3. --no-apps skips pm list packages completely and creates no Apps folder.
    let phone3 = start_phone();
    seed_empty_personal(&phone3);
    phone3.put(b"/storage/emulated/0/ok.txt", b"ok", 1_700_000_001);
    phone3.put_app(
        SECRET_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/s/base.apk", b"secret")],
    );
    let dest3 = TempDir::new().unwrap();
    let out3 = run_binary(
        phone3.addr(),
        &[
            OsStr::new("backup"),
            OsStr::new("--no-apps"),
            dest3.path().as_os_str(),
        ],
    );
    assert_eq!(
        out3.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out3.stderr)
    );
    let stdout3 = String::from_utf8_lossy(&out3.stdout);
    assert!(stdout3.contains("Apps were left out"), "stdout: {stdout3}");
    assert!(!stdout3.contains(SECRET_PKG), "stdout leaked pkg");
    assert!(!dest3.path().join("Apps").exists());
    assert!(phone3
        .query_log()
        .iter()
        .all(|q| !q.starts_with(b"pm list packages")));
}

#[test]
fn update_dropping_split_moves_whole_old_version_and_missing_manifest_refetches() {
    // 1. Update from base + split_en + split_fr to base + split_en.
    let phone = start_phone();
    phone.put_app(
        SECOND_PKG,
        Some(1),
        Some("1.0"),
        &[
            ("/data/app/r/base.apk", b"base-v1"),
            ("/data/app/r/split_en.apk", b"en-v1"),
            ("/data/app/r/split_fr.apk", b"fr-v1"),
        ],
    );
    let dest = TempDir::new().unwrap();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();
    let r1 = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    assert!(r1.apps.expect("apps").apps[0].saved);

    phone.put_app(
        SECOND_PKG,
        Some(2),
        Some("2.0"),
        &[
            ("/data/app/r/base.apk", b"base-v2"),
            ("/data/app/r/split_en.apk", b"en-v2"),
        ],
    );
    let r2 = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    let a2 = &r2.apps.expect("apps").apps[0];
    assert!(a2.saved);
    assert!(!a2.already_saved);

    let current = dest.path().join("Apps").join(SECOND_PKG);
    let mut current_names: Vec<String> = fs::read_dir(&current)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    current_names.sort();
    assert_eq!(current_names, vec!["app.json", "base.apk", "split_en.apk"]);
    assert_eq!(fs::read(current.join("base.apk")).unwrap(), b"base-v2");
    assert_eq!(fs::read(current.join("split_en.apk")).unwrap(), b"en-v2");

    let older_root = dest.path().join("Older versions");
    let stamp = fs::read_dir(&older_root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let old_app = stamp.join("Apps").join(SECOND_PKG);
    let mut old_names: Vec<String> = fs::read_dir(&old_app)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    old_names.sort();
    assert_eq!(
        old_names,
        vec!["app.json", "base.apk", "split_en.apk", "split_fr.apk"]
    );
    assert_eq!(fs::read(old_app.join("base.apk")).unwrap(), b"base-v1");
    assert_eq!(fs::read(old_app.join("split_en.apk")).unwrap(), b"en-v1");
    assert_eq!(fs::read(old_app.join("split_fr.apk")).unwrap(), b"fr-v1");
    let old_manifest: AppManifest =
        serde_json::from_slice(&fs::read(old_app.join("app.json")).unwrap()).unwrap();
    assert_eq!(old_manifest.version_code, Some(1));

    // 2. Folder holding base.apk with no app.json is fetched again and old base.apk is kept.
    let phone2 = start_phone();
    phone2.put_app(
        SECOND_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/r/base.apk", b"fresh-apk")],
    );
    let dest2 = TempDir::new().unwrap();
    let partial_dir = dest2.path().join("Apps").join(SECOND_PKG);
    fs::create_dir_all(&partial_dir).unwrap();
    fs::write(partial_dir.join("base.apk"), b"leftover-apk").unwrap();

    let server2 = server_for(&phone2);
    let scan2 = backup::scan(&server2, phone2.serial()).unwrap();
    let r = backup::run(
        &server2,
        &test_phone(),
        &scan2,
        &[],
        &[],
        true,
        dest2.path(),
        &mut |_| {},
    )
    .unwrap();
    let a = &r.apps.expect("apps").apps[0];
    assert!(a.saved);
    assert!(!a.already_saved);
    assert_eq!(phone2.recv_log(), vec![b"/data/app/r/base.apk".to_vec()]);
    assert_eq!(
        fs::read(partial_dir.join("base.apk")).unwrap(),
        b"fresh-apk"
    );
    assert!(partial_dir.join("app.json").exists());

    let stamp2 = fs::read_dir(dest2.path().join("Older versions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        fs::read(stamp2.join("Apps").join(SECOND_PKG).join("base.apk")).unwrap(),
        b"leftover-apk"
    );
}

#[test]
fn missing_version_code_checks_checksums_before_skipping() {
    let phone = start_phone();
    phone.put_app(
        SECOND_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/r/base.apk", b"bytes-1")],
    );
    phone.set_dumpsys_fault(
        SECOND_PKG,
        Some(ShellFault::Reply {
            stdout: Vec::new(),
            stderr: b"SecurityException: denied\n".to_vec(),
            status: 1,
        }),
    );

    let dest = TempDir::new().unwrap();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();

    // Run 1: saves initial bytes with versionCode: None.
    let r1 = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    let a1 = &r1.apps.expect("apps").apps[0];
    assert!(a1.saved);
    assert!(!a1.already_saved);
    assert_eq!(read_manifest(dest.path(), SECOND_PKG).version_code, None);

    // Run 2: same name and same size, different bytes -> must fetch again and keep old copy.
    phone.put_app(
        SECOND_PKG,
        Some(1),
        Some("1.0"),
        &[("/data/app/r/base.apk", b"bytes-2")],
    );
    phone.clear_recv_log();
    let r2 = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    let a2 = &r2.apps.expect("apps").apps[0];
    assert!(a2.saved);
    assert!(!a2.already_saved);
    assert_eq!(phone.recv_log(), vec![b"/data/app/r/base.apk".to_vec()]);
    assert_eq!(
        fs::read(dest.path().join("Apps").join(SECOND_PKG).join("base.apk")).unwrap(),
        b"bytes-2"
    );

    let stamp = fs::read_dir(dest.path().join("Older versions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let old_app = stamp.join("Apps").join(SECOND_PKG);
    assert_eq!(fs::read(old_app.join("base.apk")).unwrap(), b"bytes-1");
    let old_manifest: AppManifest =
        serde_json::from_slice(&fs::read(old_app.join("app.json")).unwrap()).unwrap();
    assert_eq!(old_manifest.files[0].sha256, sha256_hex(b"bytes-1"));

    // Run 3: nothing changed -> must fetch nothing.
    phone.clear_recv_log();
    let r3 = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    let a3 = &r3.apps.expect("apps").apps[0];
    assert!(a3.saved);
    assert!(a3.already_saved);
    assert!(phone.recv_log().is_empty());
}

#[test]
fn packages_differing_only_in_case_keep_first_and_mark_later_failed() {
    let phone = start_phone();
    phone.put_app(
        "com.example.App",
        Some(1),
        Some("1.0"),
        &[("/data/app/upper/base.apk", b"upper-bytes")],
    );
    phone.put_app(
        "com.example.app",
        Some(2),
        Some("2.0"),
        &[("/data/app/lower/base.apk", b"lower-bytes")],
    );

    let dest = TempDir::new().unwrap();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();

    // Run 1: com.example.App is listed first and saved; com.example.app fails without touching disk.
    let r1 = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    let apps1 = r1.apps.expect("apps report");
    assert_eq!(apps1.locked, vec!["com.example.App", "com.example.app"]);
    assert_eq!(apps1.apps.len(), 2);
    assert_eq!(apps1.apps[0].package, "com.example.App");
    assert!(apps1.apps[0].saved);
    assert!(!apps1.apps[0].already_saved);
    assert_eq!(apps1.apps[1].package, "com.example.app");
    assert!(!apps1.apps[1].saved);
    assert_eq!(
        apps1.apps[1].reason.as_deref(),
        Some(PACKAGE_CASE_COLLISION_REASON)
    );
    assert_eq!(phone.recv_log(), vec![b"/data/app/upper/base.apk".to_vec()]);
    assert_eq!(
        fs::read(dest.path().join("Apps/com.example.App/base.apk")).unwrap(),
        b"upper-bytes"
    );
    assert!(!dest.path().join("Older versions").exists());
    assert_eq!(read_info(dest.path()).backups[0].problems, 1);

    // Run 2: first app stays already_saved and nothing is fetched.
    phone.clear_recv_log();
    let r2 = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |_| {},
    )
    .unwrap();
    let apps2 = r2.apps.expect("apps report");
    assert!(apps2.apps[0].saved);
    assert!(apps2.apps[0].already_saved);
    assert!(!apps2.apps[1].saved);
    assert_eq!(
        apps2.apps[1].reason.as_deref(),
        Some(PACKAGE_CASE_COLLISION_REASON)
    );
    assert!(phone.recv_log().is_empty());
    assert!(!dest.path().join("Older versions").exists());
}

#[test]
fn three_apps_report_progress_from_zero_to_three() {
    let phone = start_phone();
    for name in ["com.example.one", "com.example.two", "com.example.three"] {
        let path = format!("/data/app/{name}/base.apk");
        phone.put_app(name, Some(1), Some("1.0"), &[(&path, name.as_bytes())]);
    }
    let dest = TempDir::new().unwrap();
    let server = server_for(&phone);
    let scan = backup::scan(&server, phone.serial()).unwrap();
    let mut events = Vec::new();
    let report = backup::run(
        &server,
        &test_phone(),
        &scan,
        &[],
        &[],
        true,
        dest.path(),
        &mut |progress| {
            if let Some(apps) = &progress.apps {
                events.push(apps.clone());
            }
        },
    )
    .unwrap();
    assert!(report.finished);
    assert_eq!(
        events,
        vec![
            AppsProgress { done: 0, total: 3 },
            AppsProgress { done: 1, total: 3 },
            AppsProgress { done: 2, total: 3 },
            AppsProgress { done: 3, total: 3 },
        ]
    );
}
