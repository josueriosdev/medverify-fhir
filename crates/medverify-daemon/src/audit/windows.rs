//! Windows audit storage policy.
//!
//! Trusted identities: the daemon's own account (its token user), LocalSystem (S-1-5-18),
//! BUILTIN\Administrators (S-1-5-32-544) and TrustedInstaller. Administrators and the system can
//! take ownership of any file, so granting them takes nothing away. The trusted runner runs as
//! the daemon's account.
//!
//! The audit root, every staging directory and every staged file must:
//! - be opened without following links, and not be a reparse point (link, junction, mount point);
//! - have a trusted owner, since an owner can rewrite its DACL;
//! - have a DACL that is present and not null;
//! - give no other identity any right except SYNCHRONIZE, in any allow ACE, including
//!   inherit-only ACEs that would reach children (deny ACEs only remove access). CREATOR OWNER
//!   and OWNER RIGHTS count as trusted, because they resolve to a trusted owner. Any allow ACE
//!   whose identity cannot be read makes the permissions impossible to establish.
//!
//! The root must also pass private permissions on: an allow ACE for a trusted identity that both
//! objects and containers inherit, so each staging directory and file gets explicit private ACEs
//! rather than the creator's default DACL. Every existing parent of the root, up to the drive,
//! must be on a local drive, must not be a reparse point, must have a trusted owner and a
//! non-null DACL, and must not let another identity delete, rename or re-permission it or its
//! children (DELETE, FILE_DELETE_CHILD, WRITE_DAC, WRITE_OWNER, GENERIC_ALL or MAXIMUM_ALLOWED in an
//! ACE that applies to the parent itself).
//!
//! A missing root is created only when its parent would pass nothing but trusted access to a new
//! directory, so it is private from creation. It then receives an explicit protected DACL granting
//! this account and LocalSystem full control, inherited by objects and containers. An existing
//! root that fails any check is refused and never modified; provision it instead, for example
//! `icacls DIR /inheritance:r /grant:r "*<account SID>:(OI)(CI)F" "*S-1-5-18:(OI)(CI)F"`.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, Prefix};
use windows_permissions::constants::{AceFlags, AceType, SeObjectType, SecurityInformation};
use windows_permissions::{utilities, wrappers, Acl, LocalBox, SecurityDescriptor, Sid};

const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_DELETE_CHILD: u32 = 0x40;
const READ_CONTROL: u32 = 0x0002_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const DELETE: u32 = 0x0001_0000;
const WRITE_OWNER: u32 = 0x0008_0000;
const GENERIC_ALL: u32 = 0x1000_0000;
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
/// Rights on a parent that let another identity replace or re-permission what lies below it.
const REDIRECTING: u32 =
    DELETE | FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER | GENERIC_ALL | MAXIMUM_ALLOWED;

const SYSTEM: &str = "S-1-5-18";
const ADMINISTRATORS: &str = "S-1-5-32-544";
const TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
const CREATOR_OWNER: &str = "S-1-3-0";
const OWNER_RIGHTS: &str = "S-1-3-4";

fn refused(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

/// The identities this policy trusts, resolved once per check.
pub struct Trusted {
    user: LocalBox<Sid>,
    owners: Vec<LocalBox<Sid>>,
    placeholders: Vec<LocalBox<Sid>>,
}

impl Trusted {
    pub fn current() -> io::Result<Self> {
        let parse = |sid: &str| sid.parse::<LocalBox<Sid>>();
        Ok(Self {
            user: utilities::current_process_sid()?,
            owners: vec![
                parse(SYSTEM)?,
                parse(ADMINISTRATORS)?,
                parse(TRUSTED_INSTALLER)?,
            ],
            placeholders: vec![parse(CREATOR_OWNER)?, parse(OWNER_RIGHTS)?],
        })
    }

    fn owner(&self, sid: &Sid) -> bool {
        *self.user == *sid || self.owners.iter().any(|owner| **owner == *sid)
    }

    fn grantee(&self, sid: &Sid) -> bool {
        self.owner(sid)
            || self
                .placeholders
                .iter()
                .any(|placeholder| **placeholder == *sid)
    }

    /// SDDL of the DACL a new root receives.
    fn private_dacl(&self) -> String {
        format!("D:P(A;OICI;FA;;;{})(A;OICI;FA;;;SY)", *self.user)
    }
}

/// What an object's DACL must satisfy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    /// The audit root: private, and passing private ACEs on to children.
    Root,
    /// A staging directory or a staged file: private.
    Child,
    /// A parent of the root: not deletable, renamable or re-permissionable by others.
    Parent,
}

/// Check one security descriptor (owner and DACL) against `role`. Public for tests over SDDL.
pub fn check_descriptor(sd: &SecurityDescriptor, role: Role, trusted: &Trusted) -> io::Result<()> {
    // windows-permissions panics on a present but null DACL; read it from the SDDL form first.
    let sddl = wrappers::ConvertSecurityDescriptorToStringSecurityDescriptor(
        sd,
        SecurityInformation::Owner | SecurityInformation::Dacl,
    )?;
    let sddl = sddl.to_string_lossy();
    // A null DACL reads `D:NO_ACCESS_CONTROL`, after any control flags (`D:PNO_ACCESS_CONTROL`).
    let dacl = sddl.split_once("D:").map(|(_, dacl)| dacl);
    if dacl.is_none_or(|dacl| {
        dacl.trim_start_matches(['P', 'A', 'I', 'R'])
            .starts_with("NO_ACCESS_CONTROL")
    }) {
        return Err(refused("the audit storage DACL is missing or null"));
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        check_acl(sd, role, trusted)
    }))
    .unwrap_or(Err(refused(
        "the audit storage permissions could not be established",
    )))
}

fn check_acl(sd: &SecurityDescriptor, role: Role, trusted: &Trusted) -> io::Result<()> {
    let owner = sd
        .owner()
        .ok_or(refused("the audit storage owner could not be established"))?;
    if !trusted.owner(owner) {
        return Err(match role {
            Role::Parent => io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("a parent of the audit directory has an untrusted owner ({owner})"),
            ),
            _ => refused("the audit storage owner is not this account, SYSTEM or Administrators"),
        });
    }
    let acl: &Acl = sd
        .dacl()
        .ok_or(refused("the audit storage DACL is missing or null"))?;
    let mut passes_on = false;
    for index in 0..acl.len() {
        let ace = acl.get_ace(index).ok_or(refused(
            "the audit storage permissions could not be established",
        ))?;
        let kind = ace.ace_type();
        if matches!(
            kind,
            AceType::ACCESS_DENIED_ACE_TYPE
                | AceType::ACCESS_DENIED_CALLBACK_ACE_TYPE
                | AceType::ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE
                | AceType::ACCESS_DENIED_OBJECT_ACE_TYPE
        ) {
            continue;
        }
        let flags = ace.flags();
        let mask = ace.mask().bits();
        let sid = ace.sid().ok_or(refused(
            "the audit storage permissions could not be established",
        ))?;
        if trusted.grantee(sid) {
            passes_on |= kind == AceType::ACCESS_ALLOWED_ACE_TYPE
                && flags.contains(AceFlags::ObjectInherit | AceFlags::ContainerInherit)
                && !flags.contains(AceFlags::NoPropagateInherit);
            continue;
        }
        match role {
            Role::Root | Role::Child => {
                if mask & !SYNCHRONIZE != 0 {
                    return Err(refused(
                        "the audit storage grants access to an identity other than this account, SYSTEM and Administrators",
                    ));
                }
            }
            Role::Parent => {
                if !flags.contains(AceFlags::InheritOnly) && mask & REDIRECTING != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "a parent of the audit directory can be deleted, renamed or re-permissioned by another identity ({sid})"
                        ),
                    ));
                }
            }
        }
    }
    if role == Role::Root && !passes_on {
        return Err(refused(
            "the audit directory does not pass private permissions on to new files",
        ));
    }
    Ok(())
}

/// Whether a parent's inheritable ACEs would give a new directory only trusted access.
fn inherits_privately(sd: &SecurityDescriptor, trusted: &Trusted) -> io::Result<bool> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(acl) = sd.dacl() else {
            return false;
        };
        (0..acl.len()).all(|index| {
            let Some(ace) = acl.get_ace(index) else {
                return false;
            };
            let kind = ace.ace_type();
            matches!(
                kind,
                AceType::ACCESS_DENIED_ACE_TYPE
                    | AceType::ACCESS_DENIED_CALLBACK_ACE_TYPE
                    | AceType::ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE
                    | AceType::ACCESS_DENIED_OBJECT_ACE_TYPE
            ) || !ace.flags().contains(AceFlags::ContainerInherit)
                || ace.mask().bits() & !SYNCHRONIZE == 0
                || ace.sid().is_some_and(|sid| trusted.grantee(sid))
        })
    }))
    .map_err(|_| refused("the audit storage permissions could not be established"))
}

/// Open `path` itself, never a link target, for reading its attributes and security.
fn open_object(path: &Path, extra_access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES | extra_access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn descriptor(file: &File) -> io::Result<LocalBox<SecurityDescriptor>> {
    wrappers::GetSecurityInfo(
        file,
        SeObjectType::SE_FILE_OBJECT,
        SecurityInformation::Owner | SecurityInformation::Dacl,
    )
}

fn check_object(file: &File, directory: bool, role: Role, trusted: &Trusted) -> io::Result<()> {
    let attributes = file.metadata()?.file_attributes();
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(refused("the audit storage is a link or junction"));
    }
    if (attributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the audit storage has the wrong file type",
        ));
    }
    check_descriptor(&*descriptor(file)?, role, trusted)
}

fn absolute_local(path: &Path) -> io::Result<std::path::PathBuf> {
    let absolute = std::path::absolute(path)?;
    match absolute.components().next() {
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) =>
        {
            Ok(absolute)
        }
        _ => Err(refused("the audit directory must be on a local drive")),
    }
}

/// Check every existing parent of `path` (not `path` itself) as [`Role::Parent`].
fn check_parents(path: &Path, trusted: &Trusted) -> io::Result<()> {
    for parent in path.ancestors().skip(1) {
        if parent.as_os_str().is_empty() {
            continue;
        }
        let file = match open_object(parent, 0) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let attributes = file.metadata()?.file_attributes();
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "a parent of the audit directory is a link or junction: {}",
                    parent.display()
                ),
            ));
        }
        // Operator-facing only: the policy runs at startup, before anything is served.
        check_descriptor(&*descriptor(&file)?, Role::Parent, trusted).map_err(|error| {
            io::Error::new(error.kind(), format!("{error}: {}", parent.display()))
        })?;
    }
    Ok(())
}

fn check_creatable(path: &Path, trusted: &Trusted) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or(refused("the audit directory must have a parent"))?;
    let file = open_object(parent, 0).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => io::Error::new(
            io::ErrorKind::NotFound,
            "the audit directory's parent must exist",
        ),
        _ => error,
    })?;
    if !inherits_privately(&*descriptor(&file)?, trusted)? {
        return Err(refused(
            "a new audit directory would inherit access for another identity; provision a private audit directory",
        ));
    }
    Ok(())
}

/// The startup policy: create a missing root privately, then check the root and its parents.
pub fn prepare_root(path: &Path) -> io::Result<()> {
    let path = absolute_local(path)?;
    let trusted = Trusted::current()?;
    check_parents(&path, &trusted)?;
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            check_creatable(&path, &trusted)?;
            fs::create_dir(&path)?;
            let applied = (|| {
                let mut file = open_object(&path, WRITE_DAC)?;
                let private: LocalBox<SecurityDescriptor> = trusted.private_dacl().parse()?;
                let dacl = private
                    .dacl()
                    .ok_or(refused("the private DACL could not be built"))?;
                wrappers::SetSecurityInfo(
                    &mut file,
                    SeObjectType::SE_FILE_OBJECT,
                    SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
                    None,
                    None,
                    Some(dacl),
                    None,
                )
            })();
            if let Err(error) = applied {
                let _ = fs::remove_dir(&path);
                return Err(error);
            }
        }
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    check_object(&open_object(&path, 0)?, true, Role::Root, &trusted)
}

/// The configuration-time policy: the same checks, without creating anything.
pub fn check_root(path: &Path) -> io::Result<()> {
    let path = absolute_local(path)?;
    let trusted = Trusted::current()?;
    check_parents(&path, &trusted)?;
    match open_object(&path, 0) {
        Ok(file) => check_object(&file, true, Role::Root, &trusted),
        Err(error) if error.kind() == io::ErrorKind::NotFound => check_creatable(&path, &trusted),
        Err(error) => Err(error),
    }
}

/// A staging directory, as created.
pub fn check_private_dir(path: &Path) -> io::Result<()> {
    check_object(
        &open_object(path, 0)?,
        true,
        Role::Child,
        &Trusted::current()?,
    )
}

/// A staged file, through the handle it is written with.
pub fn check_private_file(file: &File) -> io::Result<()> {
    check_object(file, false, Role::Child, &Trusted::current()?)
}

/// FlushFileBuffers on a directory handle opened for writing.
pub fn sync_dir(path: &Path) -> io::Result<()> {
    OpenOptions::new()
        .access_mode(GENERIC_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?
        .sync_all()
}

/// Rename a staging directory to its final name. A directory never replaces an existing entry;
/// a transient sharing violation (antivirus scanning a new file) is retried briefly.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        if fs::symlink_metadata(to).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the record already exists",
            ));
        }
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) if fs::symlink_metadata(to).is_ok() => {
                let _ = error;
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "the record already exists",
                ));
            }
            Err(error) if matches!(error.raw_os_error(), Some(5 | 32)) && attempt < 5 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(error) => return Err(error),
        }
    }
}
