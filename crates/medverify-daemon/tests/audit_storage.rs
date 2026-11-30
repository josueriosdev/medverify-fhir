//! The production audit publisher and storage policy on a real filesystem: both files appear
//! together or not at all, failures and abandoned staging leave no published record, existing
//! records survive collisions and concurrent writers, readers never see half a record, and the
//! audit root must be private.

use ed25519_dalek::SigningKey;
use medverify_core::receipt::eval::{
    eval_commitment, eval_commitment_bytes, eval_policy_digest, sign_eval, verify_eval,
    EvalOutcome, EvalPayload, EVAL_SCHEMA_VERSION,
};
use medverify_core::receipt::SecretNonce;
use medverify_daemon::audit::{
    self, prepare_root, publish, publish_with, published, read_record, Fault, Step, OPENING_FILE,
    RECEIPT_FILE,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Seed and public key pinned for these tests.
const TEST_SEED: [u8; 32] = [7; 32];
const TEST_PUBLIC_KEY: &str = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";

/// A private base: Cargo's target temporary directory, unlike a shared system temporary
/// directory. It lies under the target directory, whose parents must pass the storage policy:
/// a developer's checkout does, while CI sets `CARGO_TARGET_DIR` to a provisioned private base.
fn base() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn root_in(base: &tempfile::TempDir) -> PathBuf {
    let root = base.path().join("audit");
    prepare_root(&root).unwrap();
    root
}

/// A signed receipt and its opening, as the daemon writes them.
fn record(attempt: &str) -> (String, Vec<u8>, Vec<u8>) {
    let nonce_bytes: [u8; 32] = Sha256::digest(attempt.as_bytes()).into();
    let nonce = SecretNonce::from_bytes(nonce_bytes);
    let body = json!({"api": "medverify.check/v1", "run": "run-1", "attempt": attempt}).to_string();
    let verdict = json!([{"code": "mue_split", "locator": "entry:2"}]);
    let payload = EvalPayload {
        schema_version: EVAL_SCHEMA_VERSION,
        engine_version: "0.2.0".into(),
        engine_build: format!("medverify-daemon 0.2.0 test src-sha256:{}", "ab".repeat(32)),
        index_digest: [1; 32],
        policy_digest: eval_policy_digest(),
        run: "run-1".into(),
        attempt: attempt.into(),
        quarter: "2026q4".into(),
        checks: vec!["ncci".into()],
        evaluated: BTreeMap::from([("ncci".into(), 2)]),
        diagnostic_level: "L2".into(),
        outcome: EvalOutcome::Fail,
        finding_codes: vec!["mue_split".into()],
        input_commitment: eval_commitment_bytes(
            &nonce,
            b"MedVerify eval input v2\0",
            body.as_bytes(),
        ),
        verdict_commitment: eval_commitment(&nonce, b"MedVerify eval verdict v2\0", &verdict)
            .unwrap(),
        issued_at: 1,
        elapsed_us: 1,
    };
    let receipt = sign_eval(&payload, &SigningKey::from_bytes(&TEST_SEED)).unwrap();
    let id = hex::encode(Sha256::digest(&receipt));
    let opening = json!({
        "receipt_sha256": id,
        "nonce": hex::encode(nonce_bytes),
        "request_body": body,
        "verdict": verdict,
    });
    (id, receipt, serde_json::to_vec(&opening).unwrap())
}

/// Verify a published pair the way an auditor would: signature under the pinned key, the
/// identifier, and both commitments recomputed from the opening.
fn audit_pair(id: &str, receipt: &[u8], opening: &[u8]) {
    assert_eq!(hex::encode(Sha256::digest(receipt)), id);
    let payload = verify_eval(receipt, TEST_PUBLIC_KEY.as_bytes()).unwrap();
    let opening: Value = serde_json::from_slice(opening).unwrap();
    assert_eq!(opening["receipt_sha256"], id);
    let nonce_bytes: [u8; 32] = hex::decode(opening["nonce"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let nonce = SecretNonce::from_bytes(nonce_bytes);
    let body = opening["request_body"].as_str().unwrap();
    assert_eq!(
        payload.input_commitment,
        eval_commitment_bytes(&nonce, b"MedVerify eval input v2\0", body.as_bytes())
    );
    assert_eq!(
        payload.verdict_commitment,
        eval_commitment(&nonce, b"MedVerify eval verdict v2\0", &opening["verdict"]).unwrap()
    );
}

fn staging(root: &Path) -> Vec<String> {
    fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with(".staging-"))
        .collect()
}

#[test]
fn the_pinned_key_belongs_to_the_test_seed() {
    let key = SigningKey::from_bytes(&TEST_SEED);
    assert_eq!(hex::encode(key.verifying_key().to_bytes()), TEST_PUBLIC_KEY);
}

#[test]
fn a_record_is_published_as_one_directory_holding_both_files() {
    let base = base();
    let root = root_in(&base);
    let (id, receipt, opening) = record("a1");
    publish(&root, &id, &receipt, &opening).unwrap();
    assert_eq!(published(&root).unwrap(), vec![id.clone()]);
    let (stored_receipt, stored_opening) = read_record(&root, &id).unwrap().unwrap();
    assert_eq!((&stored_receipt, &stored_opening), (&receipt, &opening));
    audit_pair(&id, &stored_receipt, &stored_opening);
    let mut names: Vec<_> = fs::read_dir(root.join(&id))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, [OPENING_FILE, RECEIPT_FILE]);
    assert!(staging(&root).is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(root.clone()), 0o700);
        assert_eq!(mode(root.join(&id)), 0o700);
        assert_eq!(mode(root.join(&id).join(RECEIPT_FILE)), 0o600);
        assert_eq!(mode(root.join(&id).join(OPENING_FILE)), 0o600);
    }
}

#[test]
fn a_failure_before_publication_leaves_no_record() {
    let base = base();
    let root = root_in(&base);
    for step in [
        Step::StagingCreated,
        Step::ReceiptStaged,
        Step::OpeningStaged,
        Step::BeforeRename,
    ] {
        let (id, receipt, opening) = record(&format!("{step:?}"));
        let result = publish_with(&root, &id, &receipt, &opening, &mut |at| {
            (at == step).then_some(Fault::Fail)
        });
        assert!(result.is_err(), "{step:?}");
        assert_eq!(read_record(&root, &id).unwrap(), None, "{step:?}");
        assert!(published(&root).unwrap().is_empty(), "{step:?}");
        assert!(staging(&root).is_empty(), "{step:?}");
    }
}

#[test]
fn abandoned_staging_is_ignored_and_safe_across_restart() {
    let base = base();
    let root = root_in(&base);
    let mut abandoned = Vec::new();
    for step in [Step::ReceiptStaged, Step::BeforeRename] {
        let (id, receipt, opening) = record(&format!("abandoned-{step:?}"));
        // As if the process died at this point: the staging directory stays behind.
        let result = publish_with(&root, &id, &receipt, &opening, &mut |at| {
            (at == step).then_some(Fault::Abandon)
        });
        assert!(result.is_err());
        assert_eq!(read_record(&root, &id).unwrap(), None);
        abandoned.push(id);
    }
    assert_eq!(staging(&root).len(), 2);
    assert!(published(&root).unwrap().is_empty());
    // A restart checks the same root and publishes beside the remnants.
    prepare_root(&root).unwrap();
    let (id, receipt, opening) = record("after-restart");
    publish(&root, &id, &receipt, &opening).unwrap();
    assert_eq!(published(&root).unwrap(), vec![id.clone()]);
    for id in &abandoned {
        assert_eq!(read_record(&root, id).unwrap(), None);
    }
    // An abandoned record can still be published later; its remnant is never reused.
    let (id, receipt, opening) = record("abandoned-BeforeRename");
    assert_eq!(id, abandoned[1]);
    publish(&root, &id, &receipt, &opening).unwrap();
    let (stored_receipt, stored_opening) = read_record(&root, &id).unwrap().unwrap();
    audit_pair(&id, &stored_receipt, &stored_opening);
    assert_eq!(staging(&root).len(), 2);
}

#[test]
fn an_existing_record_survives_collisions_and_concurrent_writers() {
    let base = base();
    let root = root_in(&base);
    let (id, receipt, opening) = record("first");
    publish(&root, &id, &receipt, &opening).unwrap();
    let error = publish(&root, &id, b"other receipt", b"other opening").unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(
        read_record(&root, &id).unwrap().unwrap(),
        (receipt.clone(), opening.clone())
    );
    assert!(staging(&root).is_empty());

    // Whatever already holds the name, even an empty directory or a file, is left alone.
    for (name, make) in [
        (
            "cd".repeat(32),
            (|path: &Path| fs::create_dir(path)) as fn(&Path) -> std::io::Result<()>,
        ),
        ("ef".repeat(32), |path: &Path| fs::write(path, b"flat")),
    ] {
        make(&root.join(&name)).unwrap();
        assert!(publish(&root, &name, &receipt, &opening).is_err(), "{name}");
        assert!(staging(&root).is_empty(), "{name}");
    }
    assert!(fs::read_dir(root.join("cd".repeat(32)))
        .unwrap()
        .next()
        .is_none());
    assert_eq!(fs::read(root.join("ef".repeat(32))).unwrap(), b"flat");

    // Concurrent writers of one name: exactly one publishes, and its pair stays intact.
    let name = "12".repeat(32);
    let root = Arc::new(root);
    let writers: Vec<_> = (0..8)
        .map(|writer| {
            let root = Arc::clone(&root);
            let name = name.clone();
            std::thread::spawn(move || {
                let receipt = format!("receipt {writer}").into_bytes();
                let opening = format!("opening {writer}").into_bytes();
                publish(&root, &name, &receipt, &opening).map(|()| writer)
            })
        })
        .collect();
    let winners: Vec<_> = writers
        .into_iter()
        .filter_map(|writer| writer.join().unwrap().ok())
        .collect();
    assert_eq!(winners.len(), 1, "{winners:?}");
    let (stored_receipt, stored_opening) = read_record(&root, &name).unwrap().unwrap();
    assert_eq!(
        stored_receipt,
        format!("receipt {}", winners[0]).into_bytes()
    );
    assert_eq!(
        stored_opening,
        format!("opening {}", winners[0]).into_bytes()
    );
    assert!(staging(&root).is_empty());
}

#[test]
fn a_concurrent_reader_sees_no_record_or_a_complete_one() {
    let base = base();
    let root = Arc::new(root_in(&base));
    let done = Arc::new(AtomicBool::new(false));
    let records: Vec<_> = (0..120).map(|index| record(&format!("r{index}"))).collect();
    let ids: Vec<String> = records.iter().map(|(id, _, _)| id.clone()).collect();
    let reader = {
        let (root, done) = (Arc::clone(&root), Arc::clone(&done));
        std::thread::spawn(move || {
            let mut observations = 0;
            while !done.load(Ordering::SeqCst) {
                for id in published(&root).unwrap() {
                    let (receipt, opening) = read_record(&root, &id)
                        .unwrap()
                        .expect("a listed record is readable");
                    audit_pair(&id, &receipt, &opening);
                    observations += 1;
                }
            }
            observations
        })
    };
    for (id, receipt, opening) in &records {
        publish(&root, id, receipt, opening).unwrap();
    }
    done.store(true, Ordering::SeqCst);
    let observations = reader.join().unwrap();
    assert!(observations > 0);
    let mut expected = ids.clone();
    expected.sort();
    assert_eq!(published(&root).unwrap(), expected);
}

#[test]
fn readers_ignore_everything_but_published_records() {
    let base = base();
    let root = root_in(&base);
    let (id, receipt, opening) = record("flat");
    // An old flat archive pair, a partial write and a stray directory are not records.
    fs::write(root.join(format!("{id}.cose")), &receipt).unwrap();
    fs::write(root.join(format!("{id}.opening.json")), &opening).unwrap();
    fs::write(root.join(format!(".{id}.cose.partial")), b"x").unwrap();
    fs::create_dir(root.join("not-a-record")).unwrap();
    assert!(published(&root).unwrap().is_empty());
    assert_eq!(read_record(&root, &id).unwrap(), None);
    assert_eq!(read_record(&root, "../escape").unwrap(), None);
    assert!(audit::is_record_name(&id));
}

#[cfg(unix)]
#[test]
fn unix_roots_must_be_private() {
    use std::os::unix::fs::PermissionsExt;
    let base = base();
    let root = base.path().join("open");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o750)).unwrap();
    assert!(prepare_root(&root).is_err());
    assert!(audit::check_root(&root).is_err());
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    prepare_root(&root).unwrap();
}

/// Regression: on Unix only the root's mode bits were checked, so a root reached through a
/// symbolic link, or kept in a directory another account could write, was accepted.
#[cfg(unix)]
#[test]
fn unix_roots_refuse_links_and_parents_others_can_change() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let mode = |path: &Path, mode: u32| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let refused = |path: &Path, reason: &str| {
        for result in [prepare_root(path), audit::check_root(path)] {
            let error = result.expect_err(reason);
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied,
                "{error}"
            );
            assert!(error.to_string().contains(reason), "{error}");
        }
    };
    let base = base();

    // A link to a private directory, and a root below a linked directory.
    let real = base.path().join("real");
    fs::create_dir(&real).unwrap();
    mode(&real, 0o700);
    let link = base.path().join("link");
    symlink(&real, &link).unwrap();
    refused(&link, "symbolic link");
    refused(&link.join("audit"), "symbolic link");
    assert!(!real.join("audit").exists());

    // A directory group or others can write lets them rename or replace the root: a new root
    // is not created there, and an existing private one is refused.
    let shared = base.path().join("shared");
    fs::create_dir(&shared).unwrap();
    mode(&shared, 0o777);
    let root = shared.join("audit");
    refused(&root, "renamed or replaced by another account");
    assert!(!root.exists());
    fs::create_dir(&root).unwrap();
    mode(&root, 0o700);
    refused(&root, "renamed or replaced by another account");
    mode(&shared, 0o775);
    refused(&root, "renamed or replaced by another account");

    // Controls. A sticky directory, as /tmp is, lets only an entry's owner rename it, so a root
    // owned by this user passes there, and a new one is created privately.
    mode(&shared, 0o1777);
    prepare_root(&root).unwrap();
    audit::check_root(&root).unwrap();
    let fresh = shared.join("fresh");
    audit::check_root(&fresh).unwrap();
    prepare_root(&fresh).unwrap();
    assert_eq!(
        fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // `..` resolves through the real directories walked so far.
    prepare_root(&shared.join("..").join("shared").join("audit")).unwrap();
    mode(&shared, 0o700);
}

#[cfg(windows)]
mod windows {
    use super::*;
    use medverify_daemon::audit::windows::{check_descriptor, Role, Trusted};
    use std::process::Command;
    use windows_permissions::{LocalBox, SecurityDescriptor};

    fn check(sddl: &str, role: Role) -> Result<(), String> {
        let trusted = Trusted::current().unwrap();
        let sd: LocalBox<SecurityDescriptor> = sddl.parse().unwrap();
        check_descriptor(&sd, role, &trusted).map_err(|error| error.to_string())
    }

    fn me() -> String {
        windows_permissions::utilities::current_process_sid()
            .unwrap()
            .to_string()
    }

    /// This account as SDDL prints it: a well-known account SID appears as its alias (the
    /// built-in Administrator, RID 500, which runs hosted CI, prints as `LA`).
    fn me_as_printed() -> String {
        let sd: LocalBox<SecurityDescriptor> = format!("O:{}", me()).parse().unwrap();
        let sddl =
            windows_permissions::wrappers::ConvertSecurityDescriptorToStringSecurityDescriptor(
                &sd,
                windows_permissions::constants::SecurityInformation::Owner,
            )
            .unwrap();
        sddl.to_string_lossy()
            .strip_prefix("O:")
            .unwrap()
            .to_owned()
    }

    fn sddl_of(path: &Path) -> String {
        let output = Command::new("powershell")
            .args(["-NoProfile", "-Command"])
            .arg(format!("(Get-Acl -LiteralPath '{}').Sddl", path.display()))
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Whether the DACL is protected, and its ACEs.
    fn dacl_of(path: &Path) -> (bool, std::collections::BTreeSet<String>) {
        let sddl = sddl_of(path);
        let dacl = &sddl[sddl.find("D:").unwrap() + 2..];
        let start = dacl.find('(').unwrap_or(dacl.len());
        let entries = dacl[start..]
            .split_inclusive(')')
            .map(str::to_owned)
            .collect();
        (dacl[..start].contains('P'), entries)
    }

    fn aces(entries: &[&str]) -> std::collections::BTreeSet<String> {
        entries.iter().map(|entry| (*entry).to_owned()).collect()
    }

    fn icacls(path: &Path, args: &[&str]) {
        let status = Command::new("icacls")
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "{}",
            String::from_utf8_lossy(&status.stdout)
        );
    }

    /// The publisher relies on this platform behaviour when two writers race past the
    /// existence check. Rust's rename on Windows replaces an empty directory, as POSIX rename
    /// does, but never a non-empty one, and a published record always holds both files.
    #[test]
    fn a_directory_rename_never_replaces_a_published_record() {
        let base = base();
        let staged = base.path().join("staged");
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join(RECEIPT_FILE), b"new").unwrap();
        let empty = base.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let full = base.path().join("full");
        fs::create_dir(&full).unwrap();
        fs::write(full.join(RECEIPT_FILE), b"old").unwrap();
        assert!(fs::rename(&staged, &full).is_err());
        assert_eq!(fs::read(full.join(RECEIPT_FILE)).unwrap(), b"old");
        assert_eq!(fs::read(staged.join(RECEIPT_FILE)).unwrap(), b"new");
        // An empty directory can be replaced; no record is ever one.
        fs::rename(&staged, &empty).unwrap();
        assert_eq!(fs::read(empty.join(RECEIPT_FILE)).unwrap(), b"new");
    }

    #[test]
    fn the_policy_reads_owner_dacl_and_inheritance() {
        let me = me();
        let private = format!("O:{me}D:P(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)");
        assert_eq!(check(&private, Role::Root), Ok(()));
        assert_eq!(check(&private, Role::Child), Ok(()));
        // Administrators as owner, an explicit deny for others and OWNER RIGHTS are trusted.
        let admin = format!("O:BAD:P(A;OICI;FA;;;{me})(A;OICI;FA;;;BA)(D;;FA;;;WD)(A;;RC;;;OW)");
        assert_eq!(check(&admin, Role::Root), Ok(()));
        let refusals = [
            (format!("O:{me}D:NO_ACCESS_CONTROL"), "missing or null"),
            (format!("O:{me}D:PNO_ACCESS_CONTROL"), "missing or null"),
            (format!("O:{me}"), "missing or null"),
            (format!("O:BUD:P(A;OICI;FA;;;{me})"), "owner"),
            (
                format!("O:{me}D:P(A;OICI;FA;;;{me})(A;;FR;;;WD)"),
                "grants access",
            ),
            (
                format!("O:{me}D:P(A;OICI;FA;;;{me})(A;;0x80;;;AU)"),
                "grants access",
            ),
            // Inherit-only: nothing on the root itself, but every new file would get it.
            (
                format!("O:{me}D:P(A;OICI;FA;;;{me})(A;OIIO;FR;;;BU)"),
                "grants access",
            ),
            // CREATOR GROUP resolves to the creator's primary group, not a trusted identity.
            (
                format!("O:{me}D:P(A;OICI;FA;;;{me})(A;OICIIO;FA;;;CG)"),
                "grants access",
            ),
            (
                format!("O:{me}D:P(A;OICI;FA;;;{me})(A;;WD;;;S-1-5-21-1-2-3-1002)"),
                "grants access",
            ),
        ];
        for (sddl, message) in &refusals {
            let error = check(sddl, Role::Root).unwrap_err();
            assert!(error.contains(message), "{sddl}: {error}");
        }
        // SYNCHRONIZE alone grants nothing.
        assert_eq!(
            check(
                &format!("O:{me}D:P(A;OICI;FA;;;{me})(A;;0x100000;;;WD)"),
                Role::Root
            ),
            Ok(())
        );
        // A root that passes nothing on would leave new files with the creator's default DACL.
        let flat = format!("O:{me}D:P(A;;FA;;;{me})(A;;FA;;;SY)");
        assert!(check(&flat, Role::Root)
            .unwrap_err()
            .contains("pass private permissions"));
        assert_eq!(check(&flat, Role::Child), Ok(()));
        // Parents may be readable and writable, but not replaceable or re-permissionable.
        assert_eq!(
            check(
                "O:SYD:P(A;OICI;FA;;;SY)(A;;0x1200a9;;;WD)(A;;LC;;;AU)(A;OICIIO;SDGXGWGR;;;AU)",
                Role::Parent
            ),
            Ok(())
        );
        for parent in [
            "O:SYD:P(A;OICI;FA;;;SY)(A;;SD;;;WD)",
            "O:SYD:P(A;OICI;FA;;;SY)(A;;DT;;;AU)",
            "O:SYD:P(A;OICI;FA;;;SY)(A;;WD;;;BU)",
            "O:SYD:P(A;OICI;FA;;;SY)(A;OICI;0x1301bf;;;S-1-5-21-1-2-3-1002)",
            "O:BUD:P(A;OICI;FA;;;SY)",
            "O:SYD:NO_ACCESS_CONTROL",
        ] {
            assert!(check(parent, Role::Parent).is_err(), "{parent}");
        }
    }

    #[test]
    fn a_new_root_is_private_from_creation_and_unsafe_roots_are_refused_unchanged() {
        let base = base();
        let me = me_as_printed();
        let root = base.path().join("created");
        prepare_root(&root).unwrap();
        let (protected, created) = dacl_of(&root);
        assert!(protected, "{created:?}");
        assert_eq!(
            created,
            aces(&[&format!("(A;OICI;FA;;;{me})"), "(A;OICI;FA;;;SY)"])
        );
        // Every record directory and file inherits exactly the private ACEs.
        let (id, receipt, opening) = record("inherited");
        publish(&root, &id, &receipt, &opening).unwrap();
        assert_eq!(
            dacl_of(&root.join(&id)).1,
            aces(&[&format!("(A;OICIID;FA;;;{me})"), "(A;OICIID;FA;;;SY)"])
        );
        for file in [RECEIPT_FILE, OPENING_FILE] {
            assert_eq!(
                dacl_of(&root.join(&id).join(file)).1,
                aces(&[&format!("(A;ID;FA;;;{me})"), "(A;ID;FA;;;SY)"]),
                "{file}"
            );
        }

        // An existing root readable by Everyone, directly or by inheritance, is refused and kept.
        for grant in [
            "*S-1-1-0:(OI)(CI)R",
            "*S-1-5-32-545:(OI)(IO)R",
            "*S-1-1-0:(RD)",
        ] {
            let open = base.path().join(format!("open-{}", grant.len()));
            prepare_root(&open).unwrap();
            icacls(&open, &["/grant", grant]);
            let before = sddl_of(&open);
            let error = prepare_root(&open).unwrap_err().to_string();
            assert!(error.contains("grants access"), "{grant}: {error}");
            assert!(audit::check_root(&open).is_err(), "{grant}");
            assert_eq!(sddl_of(&open), before, "{grant}");
        }

        // A junction is a redirectable location, whatever it points at.
        let junction = base.path().join("junction");
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&root)
            .output()
            .unwrap();
        assert!(status.status.success());
        assert!(prepare_root(&junction)
            .unwrap_err()
            .to_string()
            .contains("link or junction"));
        assert!(prepare_root(&junction.join("inner"))
            .unwrap_err()
            .to_string()
            .contains("link or junction"));

        // A parent others can delete from refuses the root beneath it.
        let parent = base.path().join("shared-parent");
        fs::create_dir(&parent).unwrap();
        let child = parent.join("audit");
        prepare_root(&child).unwrap();
        icacls(&parent, &["/grant", "*S-1-1-0:(DC)"]);
        assert!(prepare_root(&child)
            .unwrap_err()
            .to_string()
            .contains("parent"));

        // A parent that would pass access on to a new directory: no root is created there.
        let inheriting = base.path().join("inheriting");
        fs::create_dir(&inheriting).unwrap();
        icacls(&inheriting, &["/grant", "*S-1-5-32-545:(OI)(CI)R"]);
        let error = prepare_root(&inheriting.join("audit"))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("provision a private audit directory"),
            "{error}"
        );
        assert!(!inheriting.join("audit").exists());
        assert!(audit::check_root(&inheriting.join("audit")).is_err());
        assert!(audit::check_root(&base.path().join("not-yet")).is_ok());
        assert!(!base.path().join("not-yet").exists());

        // A network path cannot be established as private.
        assert!(prepare_root(Path::new(r"\\localhost\c$\medverify-audit"))
            .unwrap_err()
            .to_string()
            .contains("local drive"));
    }
}
