// SPDX-License-Identifier: Apache-2.0

//! Unit and integration tests for `onix-ios-snapshot`.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use plist::{Dictionary, Value as PlistValue};

use crate::cli::{ParseOutcome, Subcommand, parse_args};
use crate::diff::{ManifestEntry, compute_diff};
use crate::ops::{
    CloneArgs, CommandOutput, DeleteArgs, DiffArgs, ListArgs, RestoreArgs, SaveArgs, cmd_clone,
    cmd_delete, cmd_diff, cmd_list, cmd_restore, cmd_save, format_bytes, render_human,
};
use crate::store::{
    MCM_METADATA_PLIST, SCHEMA_VERSION, SnapshotMeta, build_manifest, copy_tree_cow_with_cp,
    is_volatile_entry, load_snapshot_meta, normalize_device_slug, read_container_bundle_id,
    resolve_app_container, resolve_device_dir, rmtree_force, sha256_bytes, utc_now_iso,
    validate_snapshot_name, verify_manifest,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(_prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir();
        let short_base = if base.as_os_str().len() > 8 && Path::new("/tmp").is_dir() {
            PathBuf::from("/tmp")
        } else {
            base
        };
        let path = short_base.join(format!("s{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = rmtree_force(&self.path);
    }
}

fn write_mcm_plist(container_dir: &Path, bundle_id: &str, binary: bool) {
    fs::create_dir_all(container_dir).expect("create container dir");
    let mut dict = Dictionary::new();
    dict.insert(
        "MCMMetadataIdentifier".to_string(),
        PlistValue::String(bundle_id.to_string()),
    );
    dict.insert(
        "MCMMetadataUUID".to_string(),
        PlistValue::String("11111111-2222-3333-4444-555555555555".to_string()),
    );
    dict.insert(
        "MCMMetadataContentClass".to_string(),
        PlistValue::Integer(2.into()),
    );
    let plist_path = container_dir.join(MCM_METADATA_PLIST);
    let val = PlistValue::Dictionary(dict);
    if binary {
        val.to_file_binary(&plist_path)
            .expect("write binary bplist00");
        let magic = fs::read(&plist_path).expect("read binary plist magic");
        assert_eq!(&magic[..8], b"bplist00");
    } else {
        val.to_file_xml(&plist_path).expect("write xml plist");
    }
}

// ---------- Name & Device Slug Validation ----------

#[test]
fn validate_snapshot_names_accepts_valid_and_rejects_invalid() {
    assert_eq!(validate_snapshot_name("snap1").unwrap(), "snap1");
    assert_eq!(validate_snapshot_name("  snap_2.0-rc1  ").unwrap(), "snap_2.0-rc1");
    assert_eq!(validate_snapshot_name("A").unwrap(), "A");
    let max_len = "a".repeat(128);
    assert_eq!(validate_snapshot_name(&max_len).unwrap(), max_len);

    for bad in [
        "",
        "   ",
        ".",
        "..",
        ".hidden",
        "-leading-dash",
        "_leading-under",
        "foo/bar",
        "foo\\bar",
        "bad name",
        "snap:1",
        &"a".repeat(129),
    ] {
        let err = validate_snapshot_name(bad).unwrap_err();
        assert_eq!(err.exit_code, 2, "expected exit code 2 for {bad:?}");
    }
}

#[test]
fn normalize_device_slug_strips_prefix_and_validates() {
    assert_eq!(normalize_device_slug("onix-ipad").unwrap(), "onix-ipad");
    assert_eq!(
        normalize_device_slug("device-a64-onix-ipad").unwrap(),
        "onix-ipad"
    );
    assert_eq!(
        normalize_device_slug("  device-a64-profile.work_1  ").unwrap(),
        "profile.work_1"
    );

    for bad in ["", "device-a64-", "../evil", "a/b", "-bad"] {
        let err = normalize_device_slug(bad).unwrap_err();
        assert_eq!(err.exit_code, 2, "expected exit code 2 for {bad:?}");
    }
}

// ---------- Diff Computation ----------

#[test]
fn compute_diff_detects_added_removed_modified_and_unchanged() {
    let mut a = BTreeMap::new();
    a.insert(
        "Documents/keep.txt".to_string(),
        ManifestEntry::regular_file(10, "aaa".to_string()),
    );
    a.insert(
        "Documents/modify.txt".to_string(),
        ManifestEntry::regular_file(10, "bbb".to_string()),
    );
    a.insert(
        "Documents/remove.txt".to_string(),
        ManifestEntry::regular_file(5, "ccc".to_string()),
    );
    a.insert(
        "Documents/link.txt".to_string(),
        ManifestEntry::symlink("keep.txt".to_string(), 8, "ddd".to_string()),
    );
    a.insert(
        "Documents/typechange".to_string(),
        ManifestEntry::regular_file(8, "eee".to_string()),
    );

    let mut b = BTreeMap::new();
    b.insert(
        "Documents/keep.txt".to_string(),
        ManifestEntry::regular_file(10, "aaa".to_string()),
    );
    b.insert(
        "Documents/modify.txt".to_string(),
        ManifestEntry::regular_file(12, "bbb2".to_string()),
    );
    b.insert(
        "Documents/add.txt".to_string(),
        ManifestEntry::regular_file(7, "fff".to_string()),
    );
    b.insert(
        "Documents/link.txt".to_string(),
        ManifestEntry::symlink("add.txt".to_string(), 7, "ddd2".to_string()),
    );
    b.insert(
        "Documents/typechange".to_string(),
        ManifestEntry::symlink("keep.txt".to_string(), 8, "eee".to_string()),
    );

    let diff = compute_diff("snap1", &a, "snap2", &b);
    assert!(diff.ok);
    assert_eq!(diff.action, "diff");
    assert_eq!(diff.from, "snap1");
    assert_eq!(diff.to, "snap2");
    assert_eq!(diff.added, vec!["Documents/add.txt"]);
    assert_eq!(diff.removed, vec!["Documents/remove.txt"]);
    assert_eq!(
        diff.modified,
        vec![
            "Documents/link.txt",
            "Documents/modify.txt",
            "Documents/typechange"
        ]
    );
    assert_eq!(diff.unchanged_count, 1);
}

// ---------- Manifest Serialization & Verification ----------

#[test]
fn manifest_serialization_matches_v1_schema_and_detects_tampering() {
    let tmp = TempDir::new("manifest");
    let root = tmp.path().join("tree");
    fs::create_dir_all(root.join("Documents")).unwrap();
    fs::write(root.join("Documents/note.txt"), b"hello world\n").unwrap();
    symlink("note.txt", root.join("Documents/latest.txt")).unwrap();

    let (files, count, total_bytes) = build_manifest(&root).unwrap();
    assert_eq!(count, 2);
    // Symlinks are counted in file_count, not total_bytes (matching Python implementation).
    assert_eq!(total_bytes, 12);

    let note_ent = files.get("Documents/note.txt").unwrap();
    assert_eq!(note_ent.size, 12);
    assert_eq!(note_ent.sha256, sha256_bytes(b"hello world\n"));
    assert!(note_ent.entry_type.is_none());
    assert!(note_ent.target.is_none());

    let link_ent = files.get("Documents/latest.txt").unwrap();
    assert_eq!(link_ent.entry_type.as_deref(), Some("symlink"));
    assert_eq!(link_ent.target.as_deref(), Some("note.txt"));
    assert_eq!(link_ent.size, 8);
    assert_eq!(link_ent.sha256, sha256_bytes(b"symlink:note.txt"));

    let meta = SnapshotMeta {
        app: Some("com.example.Notes".to_string()),
        copy_method: "reflink".to_string(),
        created_at: utc_now_iso(),
        device: "onix-ipad".to_string(),
        file_count: count,
        files_sha256: files.clone(),
        name: "snap1".to_string(),
        note: "test note".to_string(),
        schema: SCHEMA_VERSION.to_string(),
        scope: "app".to_string(),
        skipped_volatile: vec!["runtime.sock".to_string()],
        total_bytes,
    };

    let json_text = serde_json::to_string_pretty(&meta).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(parsed["schema"], "onix-ios-snapshot-v1");
    assert!(parsed["files_sha256"]["Documents/note.txt"].get("type").is_none());
    assert!(parsed["files_sha256"]["Documents/note.txt"].get("target").is_none());
    assert_eq!(
        parsed["files_sha256"]["Documents/latest.txt"]["type"],
        "symlink"
    );
    assert_eq!(
        parsed["files_sha256"]["Documents/latest.txt"]["target"],
        "note.txt"
    );
    let roundtrip: SnapshotMeta = serde_json::from_str(&json_text).unwrap();
    assert_eq!(roundtrip, meta);

    // Verification succeeds before tampering.
    verify_manifest(&root, &files).unwrap();

    // Corrupting a file fails integrity check.
    fs::write(root.join("Documents/note.txt"), b"hello world\nTAMPER").unwrap();
    let err = verify_manifest(&root, &files).unwrap_err();
    assert!(err.message.to_lowercase().contains("integrity"));
    assert!(err.message.contains("corrupted="));

    // Unexpected file fails integrity check.
    fs::write(root.join("Documents/note.txt"), b"hello world\n").unwrap();
    fs::write(root.join("Documents/extra.txt"), b"extra").unwrap();
    let err = verify_manifest(&root, &files).unwrap_err();
    assert!(err.message.contains("unexpected="));

    // Missing file fails integrity check.
    fs::remove_file(root.join("Documents/extra.txt")).unwrap();
    fs::remove_file(root.join("Documents/note.txt")).unwrap();
    let err = verify_manifest(&root, &files).unwrap_err();
    assert!(err.message.contains("missing="));
}

// ---------- App Container Discovery ----------

#[test]
fn app_container_discovery_reads_binary_and_xml_plists_and_prefers_newest() {
    let tmp = TempDir::new("app-discover");
    let dev_dir = tmp.path().join("device-a64-onix-ipad");
    let apps_root = dev_dir.join("data/Containers/Data/Application");

    let c_older = apps_root.join("00000000-0000-0000-0000-000000000001");
    let c_xml = apps_root.join("00000000-0000-0000-0000-000000000002");
    let c_newer = apps_root.join("00000000-0000-0000-0000-000000000003");
    let c_corrupt = apps_root.join("00000000-0000-0000-0000-000000000004");

    write_mcm_plist(&c_older, "com.example.Notes", true);
    write_mcm_plist(&c_xml, "com.example.XmlApp", false);
    fs::create_dir_all(&c_corrupt).unwrap();
    fs::write(c_corrupt.join(MCM_METADATA_PLIST), b"not-a-valid-plist").unwrap();

    // Ensure strictly newer mtime on c_newer.
    thread::sleep(Duration::from_millis(20));
    write_mcm_plist(&c_newer, "com.example.Notes", true);

    assert_eq!(
        read_container_bundle_id(&c_older).as_deref(),
        Some("com.example.Notes")
    );
    assert_eq!(
        read_container_bundle_id(&c_xml).as_deref(),
        Some("com.example.XmlApp")
    );
    assert_eq!(read_container_bundle_id(&c_corrupt), None);

    // Symlink containers must be ignored.
    symlink(&c_xml, apps_root.join("symlink-container")).unwrap();

    let found_notes = resolve_app_container(&dev_dir, "com.example.Notes").unwrap();
    assert_eq!(found_notes, c_newer);

    let found_xml = resolve_app_container(&dev_dir, "com.example.XmlApp").unwrap();
    assert_eq!(found_xml, c_xml);

    let err = resolve_app_container(&dev_dir, "com.example.Missing").unwrap_err();
    assert!(err.message.contains("MCMMetadataIdentifier"));
}

// ---------- Volatile Detection ----------

#[test]
fn volatile_entry_detection_matches_spec() {
    let reg_mode = 0o100_644;
    assert!(is_volatile_entry("boot.lock", "boot.lock", reg_mode));
    assert!(is_volatile_entry("sim.pid", "sim.pid", reg_mode));
    assert!(is_volatile_entry("runtime.sock", "runtime.sock", reg_mode));
    assert!(is_volatile_entry("ipc.socket", "ipc.socket", reg_mode));
    assert!(is_volatile_entry("data/simhid.sock", "simhid.sock", reg_mode));
    assert!(is_volatile_entry(
        "tmp/x86sim-openurl.log",
        "x86sim-openurl.log",
        reg_mode
    ));
    assert!(is_volatile_entry(
        "data/tmp/x86sim-session.tmp",
        "x86sim-session.tmp",
        reg_mode
    ));
    // Socket / FIFO / block / char device file modes are always volatile regardless of name.
    assert!(is_volatile_entry("plain", "plain", 0o140_755));
    assert!(is_volatile_entry("plain", "plain", 0o010_644));
    assert!(is_volatile_entry("plain", "plain", 0o060_600));
    assert!(is_volatile_entry("plain", "plain", 0o020_600));

    // Normal files must NOT be flagged volatile.
    assert!(!is_volatile_entry("Documents/note.txt", "note.txt", reg_mode));
    assert!(!is_volatile_entry("tmp/user-file.txt", "user-file.txt", reg_mode));
    assert!(!is_volatile_entry("x86sim-keep.txt", "x86sim-keep.txt", reg_mode));
}

// ---------- CLI Parsing ----------

#[test]
fn cli_accepts_global_and_subcommand_flags_in_any_order() {
    let p1 = parse_args([
        "--data-root",
        "/tmp/global",
        "save",
        "snap1",
        "--app",
        "com.example.Notes",
        "--note=hello",
        "--json",
    ])
    .unwrap();
    assert_eq!(p1.data_root.as_deref(), Some("/tmp/global"));
    assert!(p1.json);
    match p1.command {
        Subcommand::Save(s) => {
            assert_eq!(s.name, "snap1");
            assert_eq!(s.device, "onix-ipad");
            assert_eq!(s.app.as_deref(), Some("com.example.Notes"));
            assert_eq!(s.note, "hello");
            assert!(!s.force);
        }
        other => panic!("unexpected command: {other:?}"),
    }

    // Subcommand --data-root overrides global --data-root.
    let p2 = parse_args([
        "--data-root=/tmp/global",
        "--json",
        "list",
        "--data-root",
        "/tmp/sub",
        "--device",
        "profile-work",
    ])
    .unwrap();
    assert_eq!(p2.data_root.as_deref(), Some("/tmp/sub"));
    assert!(p2.json);
    match p2.command {
        Subcommand::List(l) => {
            assert_eq!(l.device.as_deref(), Some("profile-work"));
            assert!(l.app.is_none());
        }
        other => panic!("unexpected command: {other:?}"),
    }

    assert!(matches!(parse_args(["--help"]), Err(ParseOutcome::Help(_))));
    assert!(matches!(
        parse_args(["save", "--unknown"]),
        Err(ParseOutcome::Error(_))
    ));
}

// ---------- End-to-End Operational Flows ----------

#[test]
fn end_to_end_app_device_clone_list_diff_restore_delete() {
    let tmp = TempDir::new("e2e");
    let data_root = tmp.path().join("r");
    let dev_dir = data_root.join("device-a64-onix-ipad");
    let data_dir = dev_dir.join("data");
    let app_uuid = "app-uuid-1";
    let app_container = data_dir
        .join("Containers/Data/Application")
        .join(app_uuid);
    let docs_dir = app_container.join("Documents");
    let prefs_dir = app_container.join("Library/Preferences");
    let dev_tmp_dir = dev_dir.join("tmp");
    let data_tmp_dir = data_dir.join("tmp");

    for d in [
        &docs_dir,
        &prefs_dir,
        &dev_tmp_dir,
        &data_tmp_dir,
        &data_dir.join("Library"),
    ] {
        fs::create_dir_all(d).unwrap();
    }

    write_mcm_plist(&app_container, "com.example.Notes", true);

    let note_path = docs_dir.join("note.txt");
    let prefs_path = prefs_dir.join("prefs.plist");
    let symlink_path = docs_dir.join("latest.txt");
    let dev_state_path = data_dir.join("Library/device-state.txt");

    fs::write(&note_path, b"Initial note v1\n").unwrap();
    fs::write(&prefs_path, b"prefs-v1").unwrap();
    symlink("note.txt", &symlink_path).unwrap();
    fs::write(&dev_state_path, b"device-state-v1\n").unwrap();

    // Live AF_UNIX sockets + volatile runtime artifacts.
    let app_sock_path = app_container.join("runtime.sock");
    let simhid_sock_path = data_dir.join("simhid.sock");
    let app_sock = UnixListener::bind(&app_sock_path).unwrap();
    let simhid_sock = UnixListener::bind(&simhid_sock_path).unwrap();

    fs::write(dev_dir.join("boot.lock"), "locked\n").unwrap();
    fs::write(dev_dir.join("sim.pid"), "12345\n").unwrap();
    fs::write(dev_tmp_dir.join("x86sim-openurl.log"), "ready\n").unwrap();
    fs::write(data_tmp_dir.join("x86sim-session.tmp"), "ephemeral\n").unwrap();

    // 1. App-scoped save snap1
    let r_save1 = cmd_save(
        &SaveArgs {
            name: "snap1".to_string(),
            device: "onix-ipad".to_string(),
            app_container: None,
            app: Some("com.example.Notes".to_string()),
            note: "baseline notes".to_string(),
            force: false,
        },
        &data_root,
    )
    .unwrap();
    assert_eq!(r_save1.schema, SCHEMA_VERSION);
    assert_eq!(r_save1.scope, "app");
    assert_eq!(r_save1.app.as_deref(), Some("com.example.Notes"));
    assert!(r_save1.skipped_volatile.contains(&"runtime.sock".to_string()));
    assert!(!data_root.join("snapshots/snap1/payload/runtime.sock").exists());

    // Duplicate save without --force fails.
    let dup_err = cmd_save(
        &SaveArgs {
            name: "snap1".to_string(),
            device: "onix-ipad".to_string(),
            app_container: None,
            app: Some("com.example.Notes".to_string()),
            note: String::new(),
            force: false,
        },
        &data_root,
    )
    .unwrap_err();
    assert!(dup_err.message.contains("already exists"));

    // 2. Mutate + add extra file -> save snap2
    thread::sleep(Duration::from_millis(10));
    fs::write(&note_path, b"Mutated note v2 with extra lines\n").unwrap();
    let extra_path = docs_dir.join("extra.txt");
    fs::write(&extra_path, b"brand new file\n").unwrap();

    let r_save2 = cmd_save(
        &SaveArgs {
            name: "snap2".to_string(),
            device: "onix-ipad".to_string(),
            app_container: None,
            app: Some("com.example.Notes".to_string()),
            note: "after edits".to_string(),
            force: false,
        },
        &data_root,
    )
    .unwrap();
    assert_eq!(r_save2.file_count, r_save1.file_count + 1);

    // 3. diff snap1 snap2
    let r_diff = cmd_diff(
        &DiffArgs {
            snap_a: "snap1".to_string(),
            snap_b: "snap2".to_string(),
        },
        &data_root,
    )
    .unwrap();
    assert_eq!(r_diff.added, vec!["Documents/extra.txt"]);
    assert!(r_diff.removed.is_empty());
    assert_eq!(r_diff.modified, vec!["Documents/note.txt"]);
    assert_eq!(r_diff.unchanged_count, 3);
    let human_diff = render_human(&CommandOutput::Diff(r_diff));
    assert!(human_diff.contains("+ Documents/extra.txt"));

    // 4. Tamper snap2 payload -> restore MUST fail integrity & NOT touch live app.
    let snap2_note = data_root.join("snapshots/snap2/payload/Documents/note.txt");
    let mut tampered = fs::read(&snap2_note).unwrap();
    tampered.extend_from_slice(b"CORRUPTED");
    fs::write(&snap2_note, tampered).unwrap();

    let corrupt_err = cmd_restore(
        &RestoreArgs {
            name: "snap2".to_string(),
            device: None,
            app_container: None,
            app: Some("com.example.Notes".to_string()),
        },
        &data_root,
    )
    .unwrap_err();
    assert!(corrupt_err.message.to_lowercase().contains("integrity"));
    assert_eq!(
        fs::read(&note_path).unwrap(),
        b"Mutated note v2 with extra lines\n"
    );

    // Overwrite snap2 with --force.
    cmd_save(
        &SaveArgs {
            name: "snap2".to_string(),
            device: "onix-ipad".to_string(),
            app_container: None,
            app: Some("com.example.Notes".to_string()),
            note: String::new(),
            force: true,
        },
        &data_root,
    )
    .unwrap();

    // 5. Restore snap1 -> byte-for-byte rollback, extra.txt gone, symlink intact.
    drop(app_sock);
    let r_rest = cmd_restore(
        &RestoreArgs {
            name: "snap1".to_string(),
            device: None,
            app_container: None,
            app: Some("com.example.Notes".to_string()),
        },
        &data_root,
    )
    .unwrap();
    assert_eq!(r_rest.files_restored, r_save1.file_count);
    assert_eq!(fs::read(&note_path).unwrap(), b"Initial note v1\n");
    assert!(!extra_path.exists());
    assert_eq!(fs::read_link(&symlink_path).unwrap(), Path::new("note.txt"));

    // 6. Direct --app-container save
    let r_direct = cmd_save(
        &SaveArgs {
            name: "snap-direct".to_string(),
            device: "onix-ipad".to_string(),
            app_container: Some(app_container.to_string_lossy().into_owned()),
            app: None,
            note: String::new(),
            force: false,
        },
        &data_root,
    )
    .unwrap();
    assert_eq!(r_direct.scope, "app");
    assert_eq!(r_direct.app.as_deref(), Some("com.example.Notes"));

    // 7. Device-scoped save + mutate + restore
    thread::sleep(Duration::from_millis(10));
    let r_dev1 = cmd_save(
        &SaveArgs {
            name: "dev1".to_string(),
            device: "onix-ipad".to_string(),
            app_container: None,
            app: None,
            note: "full device state".to_string(),
            force: false,
        },
        &data_root,
    )
    .unwrap();
    assert_eq!(r_dev1.scope, "device");
    assert!(r_dev1.app.is_none());
    assert!(r_dev1.skipped_volatile.contains(&"simhid.sock".to_string()));
    assert!(
        r_dev1
            .skipped_volatile
            .contains(&"tmp/x86sim-session.tmp".to_string())
    );

    fs::write(&dev_state_path, b"device-state-mutated\n").unwrap();
    drop(simhid_sock);
    let r_dev_rest = cmd_restore(
        &RestoreArgs {
            name: "dev1".to_string(),
            device: None,
            app_container: None,
            app: None,
        },
        &data_root,
    )
    .unwrap();
    assert_eq!(r_dev_rest.scope, "device");
    assert_eq!(fs::read(&dev_state_path).unwrap(), b"device-state-v1\n");

    // 8. Clone device stripping volatile runtime files & live sockets.
    let _simhid_sock = UnixListener::bind(&simhid_sock_path).unwrap();
    let _app_sock = UnixListener::bind(&app_sock_path).unwrap();
    let r_clone = cmd_clone(
        &CloneArgs {
            src_device: "onix-ipad".to_string(),
            dst_device: "profile-work".to_string(),
            force: false,
        },
        &data_root,
    )
    .unwrap();
    let cloned_dir = data_root.join("device-a64-profile-work");
    assert_eq!(Path::new(&r_clone.dest_path), cloned_dir);
    assert!(!cloned_dir.join("boot.lock").exists());
    assert!(!cloned_dir.join("sim.pid").exists());
    assert!(!cloned_dir.join("data/simhid.sock").exists());
    assert!(!cloned_dir.join("tmp/x86sim-openurl.log").exists());
    assert!(r_clone.stripped_volatile.contains(&"boot.lock".to_string()));
    assert!(
        r_clone
            .stripped_volatile
            .contains(&"data/simhid.sock".to_string())
    );

    // 9. List newest-first + filter + delete
    let r_list = cmd_list(
        &ListArgs {
            device: None,
            app: None,
        },
        &data_root,
    )
    .unwrap();
    let names: Vec<&str> = r_list.snapshots.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names[0], "dev1", "expected newest-first, got {names:?}");
    assert_eq!(r_list.count, 4);

    let r_list_app = cmd_list(
        &ListArgs {
            device: None,
            app: Some("com.example.Notes".to_string()),
        },
        &data_root,
    )
    .unwrap();
    assert_eq!(r_list_app.count, 3);

    let r_del = cmd_delete(
        &DeleteArgs {
            name: "snap-direct".to_string(),
        },
        &data_root,
    )
    .unwrap();
    assert_eq!(r_del.name, "snap-direct");
    assert!(load_snapshot_meta(&data_root, "snap-direct").is_err());

    let human_list = render_human(&CommandOutput::List(r_list));
    assert!(human_list.contains("dev1") && human_list.contains("snap1"));
}

#[test]
fn pure_rust_copy_fallback_preserves_symlinks_permissions_and_skips_volatile() {
    let tmp = TempDir::new("rust-fallback");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::create_dir_all(src.join("tmp")).unwrap();
    fs::write(src.join("sub/data.bin"), b"payload-bytes").unwrap();
    fs::set_permissions(src.join("sub/data.bin"), fs::Permissions::from_mode(0o640)).unwrap();
    symlink("data.bin", src.join("sub/link.bin")).unwrap();
    fs::write(src.join("stale.lock"), b"lock").unwrap();
    fs::write(src.join("tmp/x86sim-ephemeral.log"), b"log").unwrap();

    let (method, skipped) = copy_tree_cow_with_cp(&src, &dst, true, None).unwrap();
    assert_eq!(method, "rust");
    assert_eq!(
        skipped,
        vec![
            "stale.lock".to_string(),
            "tmp/x86sim-ephemeral.log".to_string()
        ]
    );
    assert_eq!(fs::read(dst.join("sub/data.bin")).unwrap(), b"payload-bytes");
    assert_eq!(
        fs::metadata(dst.join("sub/data.bin")).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(
        fs::read_link(dst.join("sub/link.bin")).unwrap(),
        Path::new("data.bin")
    );
    assert!(!dst.join("stale.lock").exists());
    assert!(!dst.join("tmp/x86sim-ephemeral.log").exists());
}

#[test]
fn canonical_var_layout_and_readonly_rmtree_work() {
    let tmp = TempDir::new("var-layout");
    let var_root = tmp.path().join("x86sim-var");
    let var_dev = var_root.join("var/device-a64-onix-ipad");
    fs::create_dir_all(var_dev.join("data/Documents")).unwrap();
    fs::write(var_dev.join("data/Documents/hello.txt"), b"canonical var\n").unwrap();

    let resolved = resolve_device_dir(&var_root, "onix-ipad", true).unwrap();
    assert_eq!(resolved, var_dev);

    let r_clone = cmd_clone(
        &CloneArgs {
            src_device: "onix-ipad".to_string(),
            dst_device: "profile-gaming".to_string(),
            force: false,
        },
        &var_root,
    )
    .unwrap();
    assert_eq!(
        Path::new(&r_clone.dest_path),
        var_root.join("var/device-a64-profile-gaming")
    );

    // Read-only subtree removal via rmtree_force.
    let ro_dir = tmp.path().join("readonly-tree");
    fs::create_dir_all(ro_dir.join("inner")).unwrap();
    fs::write(ro_dir.join("inner/file.txt"), b"locked").unwrap();
    fs::set_permissions(ro_dir.join("inner/file.txt"), fs::Permissions::from_mode(0o444)).unwrap();
    fs::set_permissions(ro_dir.join("inner"), fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();

    rmtree_force(&ro_dir).unwrap();
    assert!(!ro_dir.exists());

    assert_eq!(format_bytes(0), "0B");
    assert_eq!(format_bytes(512), "512B");
    assert_eq!(format_bytes(2048), "2.0KiB");
    assert_eq!(format_bytes(3 * 1024 * 1024), "3.0MiB");
}

#[test]
fn cmd_list_preserves_user_bak_tmp_names_and_skips_staging_dirs() {
    let tmp = TempDir::new("list-filter");
    let data_root = tmp.path().join("r");
    let dev_data = data_root.join("device-a64-onix-ipad/data");
    fs::create_dir_all(&dev_data).unwrap();
    fs::write(dev_data.join("state.txt"), b"ok").unwrap();

    // User-chosen snapshot names containing `.bak.` / `.tmp.` must be listed.
    for snap_name in ["my.bak.1", "my.bak.notes", "release.tmp.final"] {
        cmd_save(
            &SaveArgs {
                name: snap_name.to_string(),
                device: "onix-ipad".to_string(),
                app_container: None,
                app: None,
                note: String::new(),
                force: false,
            },
            &data_root,
        )
        .unwrap();
    }

    // Internal staging dirs (hidden dot-prefixed OR legacy `<snap>.tmp.<pid>` whose meta.name differs)
    // must be skipped.
    let snaps_root = data_root.join("snapshots");
    let hidden_stage = snaps_root.join(".real.tmp.4242");
    fs::create_dir_all(&hidden_stage).unwrap();
    fs::copy(
        snaps_root.join("my.bak.1/meta.json"),
        hidden_stage.join("meta.json"),
    )
    .unwrap();

    let legacy_stage = snaps_root.join("my.bak.1.tmp.9999");
    fs::create_dir_all(&legacy_stage).unwrap();
    fs::copy(
        snaps_root.join("my.bak.1/meta.json"),
        legacy_stage.join("meta.json"),
    )
    .unwrap();

    let listed = cmd_list(
        &ListArgs {
            device: None,
            app: None,
        },
        &data_root,
    )
    .unwrap();
    let names: Vec<&str> = listed.snapshots.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"my.bak.1"), "expected my.bak.1 in {names:?}");
    assert!(
        names.contains(&"my.bak.notes"),
        "expected my.bak.notes in {names:?}"
    );
    assert!(
        names.contains(&"release.tmp.final"),
        "expected release.tmp.final in {names:?}"
    );
    assert_eq!(listed.count, 3, "staging dirs must be excluded: {names:?}");
}
